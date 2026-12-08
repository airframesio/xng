//! The analog video receiver: demodulate, find and track line sync, find
//! field sync, classify the system and assemble pictures.
//!
//! Stages:
//!
//! 1. **Front end.** FM discriminator (or AM envelope) at the capture rate,
//!    then decimation to a working rate of 10–20 MS/s.
//! 2. **Acquisition.** The composite signal is folded at the PAL and the
//!    NTSC line period. The line sync pulse is the one part of a line that
//!    is the same on every line, so it survives folding as a 4.7 µs notch
//!    while picture and noise average out. This also decides the sync
//!    polarity (the notch has to be the extreme level of the whole line,
//!    with the back porch next to it) and gives the first levels.
//! 3. **Line tracking.** A second-order loop follows the leading edge of
//!    every sync pulse. The edge position is measured by integrating the
//!    signal across the expected edge, which uses every sample of the
//!    transition instead of one threshold crossing. Sync tip and blanking
//!    levels are tracked per line and set black and white levels.
//! 4. **Field sync.** Each half line is classed as broad pulse or not; a
//!    run of broad pulses marks the field, and whether it starts at a line
//!    start or mid-line tells the two fields apart. A flywheel carries the
//!    field timing over missed field syncs.
//! 5. **Picture.** Each active line is low-pass filtered, resampled to
//!    square pixels and written to its row. With a color burst present the
//!    chroma is demodulated against the burst (with the PAL V switch and
//!    two-line averaging).

use crate::dsp::{self, DecimFir};
use crate::standard::Standard;
use num_complex::Complex;
use serde::Serialize;
use std::sync::Arc;

/// Folding bins per line during acquisition.
const BINS: usize = 256;
/// Lines folded per acquisition half.
const ACQ_LINES: usize = 32;
/// Lowest working rate the decoder accepts, Hz. Below this a line sync
/// pulse is only a handful of samples.
pub const MIN_SAMPLE_RATE: f64 = 2_000_000.0;
/// Target working rate after decimation, Hz.
const WORK_RATE: f64 = 10_000_000.0;
/// Line lock quality below which the signal counts as lost.
const LOST_Q: f32 = 0.25;
/// Line lock quality needed before a lock is reported.
const LOCK_Q: f32 = 0.6;
/// Lines folded to find the sync pulse again after a timing jump.
const RESEEK_LINES: usize = 16;
/// Lines in a row without a sync pulse where expected before the pulse is
/// looked for elsewhere in the line.
const RESEEK_AFTER: u32 = 6;
/// Stream time between status reports, s.
pub const STATUS_INTERVAL_S: f64 = 5.0;

/// How the video rides on the carrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Demod {
    /// Frequency modulation (analog FPV transmitters, amateur FM ATV).
    Fm,
    /// Amplitude modulation (vestigial-sideband television, AM ATV).
    Am,
}

impl Demod {
    pub fn as_str(&self) -> &'static str {
        match self {
            Demod::Fm => "fm",
            Demod::Am => "am",
        }
    }
}

/// Decoder settings.
#[derive(Debug, Clone)]
pub struct AtvConfig {
    pub demod: Demod,
    /// Decode color when a burst is present and the capture is wide enough.
    pub color: bool,
    /// Most pictures per second of stream time handed out as events.
    pub max_fps: f64,
    /// Only look for this system (default: both).
    pub standard: Option<Standard>,
}

impl Default for AtvConfig {
    fn default() -> Self {
        Self {
            demod: Demod::Fm,
            color: true,
            max_fps: 30.0,
            standard: None,
        }
    }
}

/// One decoded picture.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoFrame {
    /// Counts pictures since the decoder started.
    pub seq: u64,
    pub width: usize,
    pub height: usize,
    /// `width * height * 3` bytes, row-major RGB (gray pictures have
    /// R = G = B).
    pub rgb: Vec<u8>,
    /// Whether chroma was decoded into this picture.
    pub color: bool,
    pub standard: Standard,
    /// Stream time of the end of the picture, s.
    pub time_s: f64,
}

impl VideoFrame {
    /// Luma plane, 0..1 (BT.601 weights).
    pub fn luma(&self) -> Vec<f32> {
        self.rgb
            .chunks_exact(3)
            .map(|p| (0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32) / 255.0)
            .collect()
    }
}

/// What the receiver knows about the signal it is locked to.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct VideoReport {
    pub standard: Standard,
    pub demod: Demod,
    /// Measured line rate, Hz.
    pub line_hz: f64,
    /// Measured field rate, Hz (once two field syncs were seen).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field_hz: Option<f64>,
    /// Lines per field (312.5 / 262.5 interlaced, whole numbers otherwise).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field_lines: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interlaced: Option<bool>,
    /// Sync tip at the higher frequency (FM) or the lower amplitude (AM).
    pub inverted: bool,
    /// A color burst is present.
    pub color: bool,
    /// Share of recent lines whose sync pulse was where the loop expected it.
    pub lock: f32,
    /// Field sync is being found at a steady interval.
    pub v_lock: bool,
    /// Blanking-to-white swing over the RMS noise in the video band, dB.
    pub snr_db: f32,
    /// Sync depth over the same noise, dB.
    pub sync_snr_db: f32,
    /// Carrier swing from sync tip to peak white, Hz (FM).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deviation_hz: Option<f64>,
    /// Carrier frequency at blanking level relative to the tuned frequency, Hz (FM).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub carrier_offset_hz: Option<f64>,
    pub level_dbfs: f32,
    pub width: usize,
    pub height: usize,
    /// Pictures assembled since the lock.
    pub frames: u64,
    /// Line timing jumps recovered from since the lock (dropped samples,
    /// camera restarts).
    pub resyncs: u32,
    /// Stream time locked, s.
    pub locked_s: f64,
}

/// Receiver output.
#[derive(Debug, Clone, PartialEq)]
pub enum AtvEvent {
    /// Line sync was found and held.
    Lock(VideoReport),
    /// Periodic report while locked.
    Status(VideoReport),
    /// The signal went away (the last report before it did).
    Lost(VideoReport),
    /// A picture.
    Frame(Arc<VideoFrame>),
}

struct Acquired {
    standard: Standard,
    pol: f32,
    /// Leading edge of a sync pulse, samples after the block start.
    edge: f64,
    period: f64,
    tip: f32,
    blank: f32,
    score: f32,
}

struct Track {
    standard: Standard,
    pol: f32,
    /// Expected leading edge of the next line's sync, absolute working samples.
    edge: f64,
    period: f64,
    nominal: f64,
    tip: f32,
    blank: f32,
    /// Noise variance in the video band (measured on sync tips).
    noise_var: f32,
    q: f32,
    /// Lines in a row whose sync pulse was not where expected.
    bad_run: u32,
    /// Timing jumps recovered from.
    reseeks: u32,
    /// Lines since the lock.
    line: i64,
    start_sample: f64,
    announced: bool,
    last_status: f64,
    // Field sync.
    run_len: u32,
    run_start: i64,
    last_broad: Option<i64>,
    field_halves: Option<i64>,
    steady_fields: u32,
    /// Line number of the line holding the first broad pulse, and whether
    /// the pulse starts mid-line.
    origin: Option<(i64, bool)>,
    fields_since_frame: u32,
    // Picture.
    width: usize,
    height: usize,
    rgb: Vec<u8>,
    frames: u64,
    last_frame_time: f64,
    luma: Vec<f32>,
    // Color.
    burst_amp: f32,
    burst_ref: Complex<f32>,
    burst_prev: Complex<f32>,
    burst_rot: Complex<f32>,
    sw_acc: f32,
    color_on: bool,
    prev_u: Vec<f32>,
    prev_v: Vec<f32>,
    prev_chroma_line: i64,
}

/// Analog video receiver for one carrier.
pub struct AtvDecoder {
    cfg: AtvConfig,
    /// Working sample rate after decimation, Hz.
    fw: f64,
    decim: usize,
    prev: Complex<f32>,
    front: Option<DecimFir>,
    scratch: Vec<f32>,
    /// Demodulated signal at the working rate.
    comp: Vec<f32>,
    /// Absolute working-sample index of `comp[0]`.
    base: u64,
    track: Option<Track>,
    level_dbfs: f32,
    power_acc: f64,
    power_n: u64,
    frame_seq: u64,
    // Per-line scratch.
    seg: Vec<f32>,
    y: Vec<f32>,
    /// Subcarrier phasors `e^{-jθ}` of the line's samples.
    osc: Vec<Complex<f32>>,
    /// Running sums for the chroma box filters.
    sum1: Vec<Complex<f32>>,
    box1: Vec<Complex<f32>>,
    box2: Vec<Complex<f32>>,
    sum2: Vec<Complex<f32>>,
    /// Chroma at baseband for every sample of the line.
    chroma: Vec<Complex<f32>>,
}

impl AtvDecoder {
    pub fn new(sample_rate: f64) -> Result<Self, String> {
        Self::with_config(sample_rate, AtvConfig::default())
    }

    pub fn with_config(sample_rate: f64, cfg: AtvConfig) -> Result<Self, String> {
        if sample_rate.is_nan() || sample_rate < MIN_SAMPLE_RATE {
            return Err(format!(
                "analog video needs at least {} MS/s (got {:.3} MS/s); 8 MS/s or more gives a full picture",
                MIN_SAMPLE_RATE / 1e6,
                sample_rate / 1e6
            ));
        }
        let decim = ((sample_rate / WORK_RATE).floor() as usize).max(1);
        let front = (decim > 1).then(|| {
            let taps = dsp::lowpass(0.46 / decim as f64, dsp::taps_for_transition(0.2 / decim as f64));
            DecimFir::new(taps, decim)
        });
        Ok(Self {
            cfg,
            fw: sample_rate / decim as f64,
            decim,
            prev: Complex::new(0.0, 0.0),
            front,
            scratch: Vec::new(),
            comp: Vec::new(),
            base: 0,
            track: None,
            level_dbfs: f32::NEG_INFINITY,
            power_acc: 0.0,
            power_n: 0,
            frame_seq: 0,
            seg: Vec::new(),
            y: Vec::new(),
            osc: Vec::new(),
            sum1: Vec::new(),
            box1: Vec::new(),
            box2: Vec::new(),
            sum2: Vec::new(),
            chroma: Vec::new(),
        })
    }

    /// Mean input power of the last chunks, dBFS.
    pub fn level_dbfs(&self) -> f32 {
        self.level_dbfs
    }

    /// Whether line sync is currently held.
    pub fn locked(&self) -> bool {
        self.track.as_ref().is_some_and(|t| t.announced)
    }

    /// Working sample rate, Hz.
    pub fn work_rate(&self) -> f64 {
        self.fw
    }

    /// The current signal report, while locked.
    pub fn report(&self) -> Option<VideoReport> {
        self.track.as_ref().filter(|t| t.announced).map(|t| self.make_report(t))
    }

    /// Feed capture IQ; returns what happened.
    pub fn process(&mut self, iq: &[Complex<f32>]) -> Vec<AtvEvent> {
        let mut events = Vec::new();
        if iq.is_empty() {
            return events;
        }
        // Front end.
        self.scratch.clear();
        self.scratch.reserve(iq.len());
        let mut p = 0.0f64;
        match self.cfg.demod {
            Demod::Fm => {
                for s in iq {
                    let d = s * self.prev.conj();
                    let v = dsp::fast_atan2(d.im, d.re);
                    self.prev = *s;
                    p += s.norm_sqr() as f64;
                    self.scratch.push(v);
                }
            }
            Demod::Am => {
                for s in iq {
                    let n = s.norm_sqr();
                    p += n as f64;
                    self.scratch.push(n.sqrt());
                }
            }
        }
        self.power_acc += p;
        self.power_n += iq.len() as u64;
        if self.power_n as f64 >= self.fw * self.decim as f64 * 0.02 {
            self.level_dbfs = (10.0 * (self.power_acc / self.power_n as f64).max(1e-20).log10()) as f32;
            self.power_acc = 0.0;
            self.power_n = 0;
        }
        match &mut self.front {
            Some(fir) => fir.process(&self.scratch, &mut self.comp),
            None => self.comp.extend_from_slice(&self.scratch),
        }

        loop {
            if self.track.is_none() {
                match self.acquire() {
                    Some(true) => {}
                    Some(false) => continue,
                    None => break,
                }
            }
            if !self.process_line(&mut events) {
                break;
            }
            let lost = self.track.as_ref().is_some_and(|t| t.q < LOST_Q);
            if lost {
                let t = self.track.take().unwrap();
                if t.announced {
                    events.push(AtvEvent::Lost(self.make_report(&t)));
                }
                // Resume the search just after the last tracked line.
                let keep_from = (t.edge - self.base as f64).max(0.0) as usize;
                self.discard(keep_from.min(self.comp.len()));
            }
        }
        // Bound the buffer.
        if let Some(t) = &self.track {
            // Keep the last lines for `reseek`.
            let margin = (t.period * (RESEEK_LINES + 2) as f64) as usize;
            let used = (t.edge - self.base as f64) as isize - margin as isize;
            if used > 1 << 16 {
                self.discard(used as usize);
            }
        }
        events
    }

    /// The picture as it stands (for the end of a recording, or a capture
    /// too short to hold a whole frame). `None` before the first field sync.
    pub fn snapshot(&mut self) -> Option<Arc<VideoFrame>> {
        let fw = self.fw;
        let color_possible = self.cfg.color;
        let t = self.track.as_mut()?;
        t.origin?;
        self.frame_seq += 1;
        t.frames += 1;
        Some(Arc::new(VideoFrame {
            seq: self.frame_seq,
            width: t.width,
            height: t.height,
            rgb: t.rgb.clone(),
            color: t.color_on && color_possible,
            standard: t.standard,
            time_s: t.edge / fw,
        }))
    }

    fn discard(&mut self, n: usize) {
        let n = n.min(self.comp.len());
        self.comp.drain(..n);
        self.base += n as u64;
    }

    /// Fold `lines` line periods of `data` starting at `start` into bins.
    fn fold(data: &[f32], start: usize, period: f64, lines: usize, out: &mut [f32; BINS]) {
        let mut cnt = [0u32; BINS];
        out.fill(0.0);
        let n = (period * lines as f64) as usize;
        let scale = BINS as f64 / period;
        for (i, v) in data[start..start + n].iter().enumerate() {
            let ph = i as f64 - (i as f64 / period).floor() * period;
            let b = ((ph * scale) as usize).min(BINS - 1);
            out[b] += *v;
            cnt[b] += 1;
        }
        for (o, c) in out.iter_mut().zip(cnt) {
            if c > 0 {
                *o /= c as f32;
            }
        }
    }

    /// Look for the sync notch of one system in the folded line.
    fn find_sync(&self, standard: Standard) -> Option<Acquired> {
        let period = self.fw * standard.line_s();
        let half_block = (period * ACQ_LINES as f64) as usize;
        let mut a = [0f32; BINS];
        let mut b = [0f32; BINS];
        Self::fold(&self.comp, 0, period, ACQ_LINES, &mut a);
        // The second half starts a whole number of lines later only to the
        // nearest sample; correct for the fraction below.
        let second = (period * ACQ_LINES as f64).round() as usize;
        debug_assert!(second + half_block <= self.comp.len());
        Self::fold(&self.comp, second, period, ACQ_LINES, &mut b);
        let bin_s = standard.line_s() / BINS as f64;
        let tip_bins = (standard.hsync_s() / bin_s).round() as usize;
        let guard = (0.8e-6 / bin_s).round() as usize;
        let porch_bins = (2.8e-6 / bin_s).round() as usize;

        // Per-bin noise from the difference of the halves.
        let var_d: f32 = a.iter().zip(&b).map(|(x, y)| (x - y) * (x - y)).sum::<f32>() / BINS as f32;
        let sigma_bin = (var_d / 4.0).sqrt();
        let sigma_win = sigma_bin / (tip_bins as f32).sqrt();

        let mut best: Option<Acquired> = None;
        for pol in [1.0f32, -1.0] {
            let prof: Vec<f32> = a.iter().zip(&b).map(|(x, y)| pol * 0.5 * (x + y)).collect();
            let window = |p: &[f32], start: usize, len: usize| -> f32 {
                (0..len).map(|k| p[(start + k) % BINS]).sum::<f32>() / len as f32
            };
            let (mut i_min, mut t_min) = (0usize, f32::INFINITY);
            for i in 0..BINS {
                let m = window(&prof, i, tip_bins);
                if m < t_min {
                    t_min = m;
                    i_min = i;
                }
            }
            let blank = window(&prof, i_min + tip_bins + guard, porch_bins);
            let depth = blank - t_min;
            if depth.is_nan() || depth <= 0.0 {
                continue;
            }
            // Nothing else on the line may sit well below blanking.
            let lo = blank - 0.35 * depth;
            let below = (0..BINS)
                .filter(|k| {
                    let rel = (k + BINS - i_min) % BINS;
                    rel >= tip_bins + guard && rel < BINS - guard && prof[*k] < lo
                })
                .count();
            if below > BINS / 25 {
                continue;
            }
            // Both halves must show the notch at the same place.
            let ha: Vec<f32> = a.iter().map(|x| pol * x).collect();
            let hb: Vec<f32> = b.iter().map(|x| pol * x).collect();
            let da = blank - window(&ha, i_min, tip_bins);
            let db = blank - window(&hb, i_min, tip_bins);
            if da < 0.5 * depth || db < 0.5 * depth {
                continue;
            }
            let score = depth / sigma_win.max(1e-9);
            if score < 10.0 {
                continue;
            }
            if best.as_ref().is_none_or(|x| score > x.score) {
                best = Some(Acquired {
                    standard,
                    pol,
                    edge: i_min as f64 * period / BINS as f64,
                    period,
                    tip: t_min,
                    blank,
                    score,
                });
            }
        }
        best
    }

    /// The sync pulse is not where the loop expects it (dropped samples, a
    /// transmitter or camera restart): fold the last lines, find the pulse
    /// and move the loop there. Levels, field timing and the picture carry
    /// on; the next field sync puts the rows right again.
    fn reseek(&mut self) {
        let Some(t) = self.track.as_mut() else { return };
        let span = t.period * RESEEK_LINES as f64;
        let start_abs = t.edge - span - 4.0;
        if start_abs < self.base as f64 {
            return;
        }
        let start = (start_abs - self.base as f64) as usize;
        if start + span as usize + 2 > self.comp.len() {
            return;
        }
        let mut prof = [0f32; BINS];
        Self::fold(&self.comp, start, t.period, RESEEK_LINES, &mut prof);
        let bin = t.period / BINS as f64;
        let tip_bins = ((t.standard.hsync_s() * self.fw) / bin).round() as usize;
        let window = |i: usize, len: usize| -> f32 {
            (0..len).map(|k| t.pol * prof[(i + k) % BINS]).sum::<f32>() / len as f32
        };
        let (mut i_min, mut t_min) = (0usize, f32::INFINITY);
        for i in 0..BINS {
            let m = window(i, tip_bins);
            if m < t_min {
                t_min = m;
                i_min = i;
            }
        }
        let guard = (0.8e-6 * self.fw / bin).round() as usize;
        let porch = window(i_min + tip_bins + guard, (2.8e-6 * self.fw / bin).round() as usize);
        let depth = t.blank - t.tip;
        // The pulse has to look like the one that was being tracked.
        if (porch - t_min) < 0.6 * depth || (t_min - t.tip).abs() > 0.35 * depth {
            return;
        }
        let found = self.base as f64 + start as f64 + i_min as f64 * bin;
        let lines = ((t.edge - found) / t.period).round();
        let moved = found + lines * t.period - t.edge;
        if moved.abs() > 0.3e-6 * self.fw {
            t.edge += moved;
            t.reseeks += 1;
            t.bad_run = 0;
        }
    }

    /// Try to lock. `Some(true)`: locked; `Some(false)`: nothing here,
    /// samples were dropped, try again; `None`: need more samples.
    fn acquire(&mut self) -> Option<bool> {
        let longest = self.fw * Standard::Pal.line_s();
        let need = (longest * (2 * ACQ_LINES + 2) as f64) as usize + 64;
        if self.comp.len() < need {
            return None;
        }
        let mut best: Option<Acquired> = None;
        for std in Standard::ALL {
            if self.cfg.standard.is_some_and(|s| s != std) {
                continue;
            }
            if let Some(a) = self.find_sync(std) {
                if best.as_ref().is_none_or(|b| a.score > b.score) {
                    best = Some(a);
                }
            }
        }
        let Some(a) = best else {
            self.discard((longest * ACQ_LINES as f64) as usize);
            return Some(false);
        };
        let std = a.standard;
        let (width, height) = std.picture_size();
        // First edge with room for the filters before it.
        let pre = self.fw * 8e-6 + 256.0;
        let mut edge = a.edge;
        while edge < pre {
            edge += a.period;
        }
        let fsc = std.subcarrier_hz();
        let _ = fsc;
        let wide_cut = (5.0e6f64).min(0.46 * self.fw);
        let ntaps = dsp::taps_for_transition(1.2e6 / self.fw);
        let depth = a.blank - a.tip;
        self.track = Some(Track {
            standard: std,
            pol: a.pol,
            edge: self.base as f64 + edge,
            period: a.period,
            nominal: a.period,
            tip: a.tip,
            blank: a.blank,
            noise_var: (depth * 0.1) * (depth * 0.1),
            q: 0.5,
            bad_run: 0,
            reseeks: 0,
            line: 0,
            start_sample: self.base as f64 + edge,
            announced: false,
            last_status: 0.0,
            run_len: 0,
            run_start: 0,
            last_broad: None,
            field_halves: None,
            steady_fields: 0,
            origin: None,
            fields_since_frame: 0,
            width,
            height,
            rgb: vec![0; width * height * 3],
            frames: 0,
            last_frame_time: f64::NEG_INFINITY,
            luma: dsp::lowpass(wide_cut / self.fw, ntaps),
            burst_amp: 0.0,
            burst_ref: Complex::new(0.0, 0.0),
            burst_prev: Complex::new(0.0, 0.0),
            burst_rot: Complex::new(0.0, 0.0),
            sw_acc: 0.0,
            color_on: false,
            prev_u: vec![0.0; width],
            prev_v: vec![0.0; width],
            prev_chroma_line: i64::MIN,
        });
        Some(true)
    }

    fn make_report(&self, t: &Track) -> VideoReport {
        let std = t.standard;
        let line_hz = self.fw / t.period;
        let depth = (t.blank - t.tip).max(1e-9);
        let white = depth / std.sync_depth() as f32;
        let sigma = t.noise_var.max(1e-12).sqrt();
        let fm = self.cfg.demod == Demod::Fm;
        // The discriminator runs at the capture rate, so `freq_mean` and
        // the levels are radians per capture sample.
        let rad_to_hz = self.fw * self.decim as f64 / (2.0 * std::f64::consts::PI);
        VideoReport {
            standard: std,
            demod: self.cfg.demod,
            line_hz,
            field_hz: t.field_halves.map(|h| line_hz * 2.0 / h as f64),
            field_lines: t.field_halves.map(|h| h as f64 / 2.0),
            interlaced: t.field_halves.map(|h| h % 2 != 0),
            inverted: t.pol < 0.0,
            color: t.color_on,
            lock: t.q,
            v_lock: t.steady_fields >= 2,
            snr_db: 20.0 * (white / sigma).log10(),
            sync_snr_db: 20.0 * (depth / sigma).log10(),
            deviation_hz: fm.then_some((depth + white) as f64 * rad_to_hz),
            carrier_offset_hz: fm.then_some((t.pol * t.blank) as f64 * rad_to_hz),
            level_dbfs: self.level_dbfs,
            width: t.width,
            height: t.height,
            frames: t.frames,
            resyncs: t.reseeks,
            locked_s: (t.edge - t.start_sample) / self.fw,
        }
    }
}

/// Prefix sums of `x` (`out[k]` = sum of the first `k` values).
fn prefix(x: impl Iterator<Item = Complex<f32>>, out: &mut Vec<Complex<f32>>) {
    out.clear();
    let mut run = Complex::new(0.0f32, 0.0);
    out.push(run);
    for v in x {
        run += v;
        out.push(run);
    }
}

/// Box filter from prefix sums: for each `j` in `from..to`, the sum of the
/// samples within `h` of `j + 0.5`, times `scale`. The window ends fall
/// between samples at the same fraction for every `j`, so the two
/// interpolation weights are constants.
fn boxcar(sum: &[Complex<f32>], from: usize, to: usize, h: f64, scale: f32, out: &mut Vec<Complex<f32>>) {
    out.clear();
    let hi = from as f64 + 0.5 + h;
    let lo = from as f64 + 0.5 - h;
    let (ih, fh) = (hi.floor() as usize, (hi - hi.floor()) as f32);
    let (il, fl) = (lo.floor() as usize, (lo - lo.floor()) as f32);
    let n = to - from;
    debug_assert!(ih + n < sum.len());
    let (h0, h1) = (&sum[ih..ih + n], &sum[ih + 1..ih + 1 + n]);
    let (l0, l1) = (&sum[il..il + n], &sum[il + 1..il + 1 + n]);
    out.extend((0..n).map(|k| ((h0[k] - l0[k]) + (h1[k] - h0[k]) * fh - (l1[k] - l0[k]) * fl) * scale));
}

impl AtvDecoder {
    /// Track one line. Returns false when more samples are needed.
    fn process_line(&mut self, events: &mut Vec<AtvEvent>) -> bool {
        let fw = self.fw;
        let us = fw * 1e-6;
        let Some(t) = self.track.as_mut() else {
            return false;
        };
        let std = t.standard;
        let half = t.luma.len() / 2;
        let pre = (2.0 * us).ceil() as usize;
        let seg_len = (t.period + 5.0 * us).ceil() as usize;
        // y[j] is the filtered value at absolute sample i0 + j, and
        // seg[j + half] the unfiltered one.
        let i0 = t.edge.floor() as i64 - pre as i64;
        let first = i0 - half as i64 - self.base as i64;
        if first < 0 {
            // Not enough history (only right after a lock): skip a line.
            t.edge += t.period;
            t.line += 1;
            return true;
        }
        let first = first as usize;
        let seg_n = seg_len + 2 * half;
        if self.comp.len() < first + seg_n + 1 {
            return false;
        }
        let depth = (t.blank - t.tip).max(1e-9);
        let white = t.blank + depth / std.sync_depth() as f32;
        // Clip discriminator clicks to just outside the legal range.
        let (lo, hi) = (t.tip - 0.5 * depth, white + 0.5 * depth);
        let pol = t.pol;
        self.seg.clear();
        self.seg.extend(self.comp[first..first + seg_n].iter().map(|v| (pol * v).clamp(lo, hi)));
        // Index in `y` of the expected edge.
        let e = t.edge - i0 as f64;

        // Subcarrier: mix the line down and, when color is on, take the
        // chroma out of the luma.
        let ratio = std.subcarrier_hz() / fw;
        let color_possible = self.cfg.color && ratio < 0.47;
        let n = t.line;
        if color_possible {
            let two_pi = 2.0 * std::f64::consts::PI;
            let start = two_pi * (ratio * (i0 - half as i64) as f64).fract();
            let step = two_pi * ratio;
            let rot = Complex::new(step.cos() as f32, -(step.sin() as f32));
            let mut ph = Complex::new(start.cos() as f32, -(start.sin() as f32));
            self.osc.clear();
            for _ in 0..seg_n {
                self.osc.push(ph);
                ph *= rot;
            }
            prefix(self.seg.iter().zip(&self.osc).map(|(v, o)| o * *v), &mut self.sum1);
        }
        let mut have_chroma = false;
        if color_possible && t.color_on {
            // Two box filters of three subcarrier cycles each (a triangle of
            // six): nulls at ±1/3 of the subcarrier, so luma detail around
            // 3 MHz is not mistaken for color.
            let len = 3.0 / ratio;
            let h = len / 2.0;
            let m = h.ceil() as usize + 1;
            let a = ((e + std.active_start_s() * fw - us).floor() as usize + half).max(2 * m);
            let b = ((e + (std.active_start_s() + std.active_len_s()) * fw + us).ceil() as usize + half).min(seg_n - 2 * m - 1);
            if b > a {
                // box1 covers [a - m, b + m).
                let inv = 1.0 / len as f32;
                boxcar(&self.sum1, a - m, b + m, h, inv, &mut self.box1);
                prefix(self.box1.iter().copied(), &mut self.sum2);
                boxcar(&self.sum2, m, m + (b - a), h, 2.0 * inv, &mut self.box2);
                self.chroma.clear();
                self.chroma.resize(seg_n, Complex::new(0.0, 0.0));
                self.chroma[a..b].copy_from_slice(&self.box2);
                for ((v, z), o) in self.seg[a..b].iter_mut().zip(&self.box2).zip(&self.osc[a..b]) {
                    *v -= z.re * o.re + z.im * o.im;
                }
                have_chroma = true;
            }
        }
        dsp::convolve_valid(&self.seg, &t.luma, &mut self.y);
        let y = &self.y;

        // Levels.
        let tip_l = dsp::mean(y, e + 0.7 * us, e + 2.1 * us);
        let porch_a = e + (std.hsync_s() * 1e6 + 0.9) * us;
        let porch_b = e + (std.active_start_s() * 1e6 - 0.4) * us;
        let blank_l = dsp::mean(y, porch_a, porch_b);
        let pre_l = dsp::mean(y, e - 1.3 * us, e - 0.4 * us);
        // Edge position: the share of the window around the expected edge
        // that sits at sync level.
        let d = 1.3 * us;
        const STEPS: usize = 32;
        let mut acc = 0.0f32;
        for k in 0..STEPS {
            let x = e - d + (k as f64 + 0.5) * (2.0 * d / STEPS as f64);
            acc += ((t.blank - dsp::lerp(y, x)) / depth).clamp(-0.25, 1.25);
        }
        let tau = d - (acc / STEPS as f32) as f64 * 2.0 * d;
        let valid = tau.abs() < 0.8 * d && (tip_l - t.tip).abs() < 0.35 * depth && (pre_l - t.blank).abs() < 0.35 * depth;
        // Broad pulses: the middle of each half line sits at sync level.
        let half_line = t.period / 2.0;
        let m1 = dsp::mean(y, e + 8.0 * us, e + 26.0 * us);
        let m2 = dsp::mean(y, e + half_line + 8.0 * us, e + half_line + 26.0 * us);
        let thr = t.tip + 0.4 * depth;
        let (broad1, broad2) = (m1 < thr, m2 < thr);

        // Track levels on lines that look like lines.
        if valid {
            t.tip += (tip_l - t.tip) / 16.0;
            if !broad1 && (blank_l - t.blank).abs() < 0.35 * depth {
                t.blank += (blank_l - t.blank) / 16.0;
            }
            // Noise on the sync tip, in the video band.
            let a = (e + 0.9 * us).ceil() as usize;
            let b = ((e + 2.0 * us).floor() as usize).min(y.len());
            if b > a + 2 {
                let mean = y[a..b].iter().sum::<f32>() / (b - a) as f32;
                let var = y[a..b].iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / (b - a - 1) as f32;
                t.noise_var += (var - t.noise_var) / 64.0;
            }
        }
        t.q += ((valid as u8) as f32 - t.q) / 64.0;
        t.bad_run = if valid { 0 } else { t.bad_run + 1 };

        // Loop: phase and period.
        let (alpha, beta) = (0.08, 0.0015);
        let corr = if valid { tau } else { 0.0 };
        let e_used = e + alpha * corr;
        t.period = (t.period + beta * corr).clamp(t.nominal * (1.0 - 5e-4), t.nominal * (1.0 + 5e-4));
        t.edge += alpha * corr + t.period;
        t.line += 1;
        let want_reseek = t.bad_run >= RESEEK_AFTER && t.bad_run % RESEEK_AFTER == 0;

        // Field sync.
        let mut field_sync: Option<i64> = None;
        for (idx, broad) in [(2 * n, broad1), (2 * n + 1, broad2)] {
            if broad {
                if t.run_len == 0 {
                    t.run_start = idx;
                }
                t.run_len += 1;
            } else {
                if (4..=8).contains(&t.run_len) {
                    field_sync = Some(t.run_start);
                }
                t.run_len = 0;
            }
        }
        if field_sync.is_none() {
            // Flywheel over a missed field sync.
            if let (Some(last), Some(len)) = (t.last_broad, t.field_halves) {
                if t.steady_fields >= 2 && 2 * n - last > len + 16 {
                    field_sync = Some(last + len);
                }
            }
        }
        let mut frame_due = false;
        if let Some(hb) = field_sync {
            let mid = hb.rem_euclid(2) == 1;
            if let Some(last) = t.last_broad {
                let len = hb - last;
                if (len - std.frame_lines() as i64).abs() <= 3 {
                    if t.field_halves == Some(len) {
                        t.steady_fields = t.steady_fields.saturating_add(1);
                    } else {
                        t.steady_fields = 0;
                    }
                    t.field_halves = Some(len);
                } else {
                    t.steady_fields = 0;
                }
            }
            if t.origin.is_some() {
                t.fields_since_frame += 1;
                let progressive = t.field_halves.is_some_and(|h| h % 2 == 0);
                let was_mid = t.origin.is_some_and(|o| o.1);
                frame_due = progressive || was_mid || t.fields_since_frame >= 3;
            }
            t.last_broad = Some(hb);
            t.origin = Some(((hb - mid as i64) / 2, mid));
        }

        // Color burst.
        let mut sw = 1.0f32;
        if color_possible && valid && !broad1 && !broad2 {
            let a = (e + (std.burst_start_s() * 1e6 + 0.25) * us).ceil() as usize + half;
            let b = (e + ((std.burst_start_s() + std.burst_len_s()) * 1e6 - 0.25) * us).floor() as usize + half;
            let mut burst = Complex::new(0.0f32, 0.0);
            if b > a && b < self.sum1.len() {
                burst = (self.sum1[b] - self.sum1[a]) * (2.0 / (b - a) as f32);
            }
            // PAL: the two swinging bursts add up along the -U axis.
            let axis = match std {
                Standard::Ntsc => burst,
                Standard::Pal => burst + t.burst_prev,
            };
            if std == Standard::Pal {
                let s = (burst * t.burst_ref.conj()).im;
                let alt = if n.rem_euclid(2) == 0 { 1.0 } else { -1.0 };
                t.sw_acc = 0.95 * t.sw_acc + alt * if s < 0.0 { 1.0 } else { -1.0 };
                sw = alt * if t.sw_acc >= 0.0 { 1.0 } else { -1.0 };
            }
            t.burst_prev = burst;
            t.burst_amp += (burst.norm() - t.burst_amp) / 32.0;
            // Reference: follow the burst with the line-to-line rotation
            // (subcarrier and sample clock error) fed forward.
            let an = axis.norm();
            if an > 1e-9 && t.burst_ref.norm() > 0.0 {
                let unit = axis / an;
                let step = unit * t.burst_ref.conj();
                // Only small steps are rotation; large ones are noise.
                if step.re > 0.5 {
                    t.burst_rot += (step - t.burst_rot) / 64.0;
                }
                let rn = t.burst_rot.norm();
                let rot = if rn > 0.5 { t.burst_rot / rn } else { Complex::new(1.0, 0.0) };
                let mixed = t.burst_ref * rot * 0.75 + unit * 0.25;
                let mn = mixed.norm();
                t.burst_ref = if mn > 1e-6 { mixed / mn } else { unit };
            } else if an > 1e-9 {
                t.burst_ref = axis / an;
            }
            let nominal = 0.5 * depth;
            t.color_on = if t.color_on {
                t.burst_amp > 0.15 * nominal
            } else {
                t.burst_amp > 0.3 * nominal && n > 64
            };
        }

        // Picture row.
        if let Some((origin, mid)) = t.origin {
            let k = n - origin - std.picture_offset_lines(mid);
            if k >= 0 && (k as usize) < t.height / 2 {
                let progressive = t.field_halves.is_some_and(|h| h % 2 == 0);
                let row = 2 * k as usize + if progressive { 0 } else { mid as usize };
                let w = t.width;
                let a0 = e_used + std.active_start_s() * fw;
                let step = std.active_len_s() * fw / w as f64;
                let scale = 1.0 / (white - t.blank);
                let decode_color = have_chroma && t.burst_ref.norm() > 0.0;
                // Chroma in luma units, with the burst setting the gain (the
                // burst and the chroma lose the same share to the capture's
                // bandwidth).
                let gain = std.burst_amplitude() as f32 / t.burst_amp.max(0.1 * depth);
                let reference = t.burst_ref.conj() * gain;
                let average = std == Standard::Pal && t.prev_chroma_line == n - 1;
                let out = &mut t.rgb[row * w * 3..(row + 1) * w * 3];
                // Every pixel reads samples `i` and `i + 1`; check the range
                // once for the line.
                let last = (a0 + w as f64 * step) as usize + 2;
                let in_range = a0 >= 0.0 && last < y.len() && (!decode_color || last + half < self.chroma.len());
                let chroma = &self.chroma;
                let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                for (x, px) in out.chunks_exact_mut(3).enumerate() {
                    if !in_range {
                        break;
                    }
                    let pos = a0 + (x as f64 + 0.5) * step;
                    let i = pos as usize;
                    let f = (pos - i as f64) as f32;
                    let luma = ((y[i] + (y[i + 1] - y[i]) * f - t.blank) * scale).clamp(0.0, 1.0);
                    if decode_color {
                        let (c0, c1) = (chroma[i + half], chroma[i + half + 1]);
                        let zr = (c0 + (c1 - c0) * f) * reference;
                        let (mut u, mut v) = (-zr.re, -zr.im * sw);
                        if std == Standard::Pal {
                            let (pu, pv) = (t.prev_u[x], t.prev_v[x]);
                            t.prev_u[x] = u;
                            t.prev_v[x] = v;
                            if average {
                                u = 0.5 * (u + pu);
                                v = 0.5 * (v + pv);
                            }
                        }
                        px[0] = q(luma + 1.140 * v);
                        px[1] = q(luma - 0.395 * u - 0.581 * v);
                        px[2] = q(luma + 2.032 * u);
                    } else {
                        let g = q(luma);
                        px.fill(g);
                    }
                }
                if decode_color {
                    t.prev_chroma_line = n;
                }
                if progressive && row + 1 < t.height {
                    let (a, b) = t.rgb.split_at_mut((row + 1) * w * 3);
                    b[..w * 3].copy_from_slice(&a[row * w * 3..]);
                }
            }
        }

        // Events.
        let now = t.edge / fw;
        if !t.announced && t.q > LOCK_Q && (t.steady_fields >= 1 || t.line > 1200) {
            t.announced = true;
            t.last_status = now;
            let t = self.track.as_ref().unwrap();
            events.push(AtvEvent::Lock(self.make_report(t)));
        }
        let t = self.track.as_mut().unwrap();
        if frame_due && t.announced && now - t.last_frame_time >= 0.9 / self.cfg.max_fps.max(0.1) {
            t.fields_since_frame = 0;
            t.frames += 1;
            t.last_frame_time = now;
            self.frame_seq += 1;
            events.push(AtvEvent::Frame(Arc::new(VideoFrame {
                seq: self.frame_seq,
                width: t.width,
                height: t.height,
                rgb: t.rgb.clone(),
                color: t.color_on && color_possible,
                standard: std,
                time_s: now,
            })));
        }
        if t.announced && now - t.last_status >= STATUS_INTERVAL_S {
            t.last_status = now;
            let t = self.track.as_ref().unwrap();
            events.push(AtvEvent::Status(self.make_report(t)));
        }
        if want_reseek {
            self.reseek();
        }
        true
    }
}
