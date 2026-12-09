//! Analog FPV video transmitter detection.
//!
//! An analog FPV drone carries a video transmitter (VTX) that sends its
//! camera's PAL or NTSC picture as wideband FM, continuously, on one of the
//! published channels at 5.8 GHz (or 1.2/1.3 GHz for long range). It has no
//! identifier and no telemetry: detecting it means finding the carrier and
//! showing that it is video.
//!
//! [`FpvDetector`] takes the whole capture (no channelizer). Per dwell it
//!
//! 1. averages a power spectrum and finds the wide regions over the noise
//!    floor ([`spectrum`]), with each one's width, power, flatness and duty
//!    cycle;
//! 2. FM-discriminates each region and measures its line-rate correlation
//!    ([`video`]): only composite video repeats every 64 µs (PAL) or
//!    63.556 µs (NTSC), so Wi-Fi, digital video links and hoppers fail it;
//! 3. names the channel ([`channels`]) and tracks the transmitter across
//!    dwells, emitting `detect`, periodic `status` and `lost` events.
//!
//! With a hop list ([`scan`]) the detector asks its host to retune after
//! each dwell and covers a whole band from one radio.
//!
//! It detects; it does not demodulate a picture (`xng-mode-atv` does).

pub mod channels;
pub mod modulate;
pub mod scan;
pub mod spectrum;
pub mod video;

use num_complex::Complex;
use serde::Serialize;
use spectrum::{Psd, Region};
use std::collections::BTreeMap;
use video::{Standard, VideoCheck, CONFIRM_CORR};
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// `protocol` of the [`MessageBody::Drone`] messages this mode emits.
pub const PROTOCOL: &str = "analog_fpv";

/// Lowest capture rate the detector accepts. Under [`WIDE_RATE`] a capture
/// holds only a slice of a transmitter, and detection rests on the
/// line-rate check alone.
pub const MIN_RATE: f64 = 1.0e6;
/// From this rate up a capture shows a transmitter's whole width.
pub const WIDE_RATE: f64 = 6.0e6;

#[derive(Debug, Clone)]
pub struct Config {
    /// A region must stand this far over the noise floor, dB.
    pub threshold_db: f32,
    /// Samples analysed per decision, seconds.
    pub dwell_s: f64,
    /// Dwells a transmitter must be seen in before it is reported.
    pub confirm_hits: u32,
    /// Visits without it before a reported transmitter is called lost.
    pub lost_misses: u32,
    /// Seconds between `status` reports of a transmitter still on the air.
    pub status_interval_s: f64,
    /// Report only carriers with confirmed line sync. Off, a continuous
    /// constant-envelope wideband carrier without it is also reported, at
    /// low confidence.
    pub video_required: bool,
    /// Samples dropped after a retune, seconds.
    pub settle_s: f64,
    /// Length of the stretch the line-rate check reads, seconds.
    pub video_window_s: f64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            threshold_db: 5.0,
            dwell_s: 0.040,
            confirm_hits: 2,
            lost_misses: 3,
            status_interval_s: 5.0,
            video_required: false,
            settle_s: 0.015,
            video_window_s: 0.012,
        }
    }
}

/// What a carrier looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalClass {
    /// Line sync confirmed: analog video.
    AnalogVideo,
    /// Continuous, constant-envelope and wide, but no line sync found.
    FmUnconfirmed,
    /// Anything else (bursty, noise-like, too wide or too narrow).
    Other,
}

/// One carrier seen in one dwell.
#[derive(Debug, Clone)]
pub struct Observation {
    pub freq_hz: f64,
    pub bandwidth_hz: f64,
    /// Power per sample, linear (1.0 = full scale).
    pub power: f64,
    pub snr_db: f32,
    pub duty: f32,
    pub flatness: f32,
    pub video: VideoCheck,
    pub class: SignalClass,
    /// The capture cut the carrier off on at least one side.
    pub clipped: bool,
    /// No hump was found: the capture holds a slice of the carrier, and its
    /// frequency is only known to be near the capture centre.
    pub slice: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EventKind {
    Detect,
    Status,
    Lost,
}

impl EventKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            EventKind::Detect => "detect",
            EventKind::Status => "status",
            EventKind::Lost => "lost",
        }
    }
}

/// A report on one transmitter: the `details` of the drone message.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// Track key: the channel frequency in MHz ("5800").
    pub id: String,
    pub transport: &'static str,
    pub description: String,
    /// `active` or `lost`.
    pub status: &'static str,
    /// 0..1.
    pub confidence: f64,
    /// Line sync was confirmed.
    pub video: bool,
    pub signal: SignalClass,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standard: Option<Standard>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_hz: Option<f64>,
    pub line_corr: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub band: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub band_name: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_label: Option<String>,
    /// Every plan name of this frequency ("R7", "F8").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<String>,
    /// Nominal channel frequency (the measured one when off every plan).
    pub channel_hz: u64,
    /// Measured centre of the carrier.
    pub center_hz: u64,
    pub bandwidth_hz: u64,
    pub power_dbfs: f64,
    pub snr_db: f64,
    pub peak_snr_db: f64,
    pub duty: f64,
    pub envelope_cv2: f64,
    pub clipped: bool,
    /// Dwells it was seen in.
    pub hits: u32,
    /// Seconds since it was first seen (stream time).
    pub age_s: f64,
}

#[derive(Debug, Clone)]
pub struct FpvEvent {
    pub kind: EventKind,
    pub report: Report,
}

/// One plan channel's level, for a band-scanner view.
#[derive(Debug, Clone, Serialize)]
pub struct ChannelLevel {
    pub label: String,
    pub freq_hz: u64,
    /// Power within ±3 MHz over the noise in the same width, dB.
    pub level_db: f32,
    /// Stream time of the measurement, seconds.
    pub t_s: f64,
}

/// Detector state for the dashboard.
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub center_hz: u64,
    pub sample_rate: f64,
    pub scanning: bool,
    pub hops: usize,
    pub sweeps: u64,
    /// Seconds the last full sweep took (stream time).
    pub sweep_s: f64,
    pub noise_dbfs: f32,
    pub active: Vec<Report>,
    pub levels: Vec<ChannelLevel>,
}

struct Track {
    freq_hz: f64,
    /// Sticky naming, set when first reported.
    named_hz: Option<u64>,
    hits: u32,
    video_hits: u32,
    misses: u32,
    first_t: f64,
    last_report_t: f64,
    reported: bool,
    reported_video: bool,
    whole: bool,
    obs: Observation,
    peak_snr_db: f32,
    votes: (u32, u32),
    best_corr: f32,
}

/// A carrier that failed the line-rate check.
struct Reject {
    freq_hz: f64,
    fails: u32,
    next_dwell: u64,
    last: VideoCheck,
}

pub struct FpvDetector {
    cfg: Config,
    sample_rate: f64,
    center_hz: u64,
    psd: Psd,
    /// First stretch of the dwell, kept for the line-rate check.
    keep: Vec<Complex<f32>>,
    keep_len: usize,
    dwell_len: usize,
    in_dwell: usize,
    dwells: u64,
    skip: usize,
    samples: u64,
    tracks: Vec<Track>,
    rejects: Vec<Reject>,
    events: Vec<FpvEvent>,
    /// Lowest per-bin floor seen lately; rises slowly.
    floor: Option<f64>,
    last_total: f64,
    levels: BTreeMap<u64, ChannelLevel>,
    hops: Vec<u64>,
    hop: usize,
    linger: u32,
    retune: Option<u64>,
    sweeps: u64,
    sweep_start_t: f64,
    sweep_s: f64,
}

impl FpvDetector {
    pub fn new(sample_rate: f64, center_hz: u64, cfg: Config) -> Result<Self, String> {
        if sample_rate < MIN_RATE {
            return Err(format!("FPV detection needs at least {} S/s (got {sample_rate})", MIN_RATE as u64));
        }
        let dwell_len = ((cfg.dwell_s * sample_rate) as usize).max(8192);
        let keep_len = ((cfg.video_window_s * sample_rate) as usize).clamp(4096, dwell_len);
        Ok(Self {
            psd: Psd::new(sample_rate),
            keep: Vec::with_capacity(keep_len),
            keep_len,
            dwell_len,
            in_dwell: 0,
            dwells: 0,
            skip: 0,
            samples: 0,
            tracks: Vec::new(),
            rejects: Vec::new(),
            events: Vec::new(),
            floor: None,
            last_total: 0.0,
            levels: BTreeMap::new(),
            hops: Vec::new(),
            hop: 0,
            linger: 0,
            retune: None,
            sweeps: 0,
            sweep_start_t: 0.0,
            sweep_s: 0.0,
            cfg,
            sample_rate,
            center_hz,
        })
    }

    /// Scan these capture centres in turn (see [`scan::plan`]). The host
    /// must call [`Self::take_retune`] after every `process` and answer with
    /// [`Self::retuned`] or [`Self::scan_failed`]. The first hop is asked
    /// for at once.
    pub fn set_scan(&mut self, hops: Vec<u64>) {
        self.hop = 0;
        self.retune = hops.first().copied().filter(|h| *h != self.center_hz);
        self.hops = hops;
    }

    /// The centre the detector wants next, if it is done with this one.
    pub fn take_retune(&mut self) -> Option<u64> {
        self.retune.take()
    }

    /// The radio now sits at `center_hz`.
    pub fn retuned(&mut self, center_hz: u64) {
        self.center_hz = center_hz;
        self.skip = (self.cfg.settle_s * self.sample_rate) as usize;
        self.reset_dwell();
    }

    /// The source cannot retune: stay where it is.
    pub fn scan_failed(&mut self) {
        self.hops.clear();
        self.retune = None;
    }

    pub fn is_scanning(&self) -> bool {
        self.hops.len() > 1
    }

    pub fn center_hz(&self) -> u64 {
        self.center_hz
    }

    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    /// Total power of the last dwell, dBFS.
    pub fn level_dbfs(&self) -> f32 {
        if self.last_total > 0.0 { (10.0 * self.last_total.log10()) as f32 } else { f32::NEG_INFINITY }
    }

    fn now(&self) -> f64 {
        self.samples as f64 / self.sample_rate
    }

    fn reset_dwell(&mut self) {
        self.psd.reset();
        self.keep.clear();
        self.in_dwell = 0;
    }

    /// Feed capture samples; returns the events of every dwell completed.
    pub fn process(&mut self, iq: &[Complex<f32>]) -> Vec<FpvEvent> {
        let mut rest = iq;
        while !rest.is_empty() {
            // Waiting for the host to retune: these samples are from the
            // old frequency.
            if self.retune.is_some() {
                self.samples += rest.len() as u64;
                break;
            }
            if self.skip > 0 {
                let n = self.skip.min(rest.len());
                self.skip -= n;
                self.samples += n as u64;
                rest = &rest[n..];
                continue;
            }
            let n = (self.dwell_len - self.in_dwell).min(rest.len());
            let (now, later) = rest.split_at(n);
            self.psd.push(now);
            if self.keep.len() < self.keep_len {
                let k = (self.keep_len - self.keep.len()).min(n);
                self.keep.extend_from_slice(&now[..k]);
            }
            self.in_dwell += n;
            self.samples += n as u64;
            rest = later;
            if self.in_dwell >= self.dwell_len {
                self.end_dwell();
            }
        }
        std::mem::take(&mut self.events)
    }

    /// End of stream: analyse what is left of the last dwell and report
    /// transmitters whose video was confirmed but not yet seen twice (a
    /// short recording holds one dwell).
    pub fn finish(&mut self) -> Vec<FpvEvent> {
        if self.in_dwell as f64 >= 0.005 * self.sample_rate && self.psd.frames() >= 4 {
            self.end_dwell();
        }
        let now = self.now();
        let mut out = std::mem::take(&mut self.events);
        let center = self.center_hz;
        for t in self.tracks.iter_mut().filter(|t| !t.reported && t.video_hits >= 1) {
            t.reported = true;
            t.reported_video = true;
            t.last_report_t = now;
            out.push(FpvEvent { kind: EventKind::Detect, report: report(t, now, center, false) });
        }
        out
    }

    fn end_dwell(&mut self) {
        let obs = self.observe();
        self.update_tracks(obs);
        self.reset_dwell();
        if self.is_scanning() {
            // Stay one more dwell on a carrier not yet confirmed, so a
            // detection does not wait for the next sweep.
            let pending = self.tracks.iter().any(|t| !t.reported && t.misses == 0 && t.hits > 0 && self.in_span(t.freq_hz));
            if pending && self.linger < 3 {
                self.linger += 1;
                return;
            }
            self.linger = 0;
            self.hop = (self.hop + 1) % self.hops.len();
            if self.hop == 0 {
                self.sweeps += 1;
                self.sweep_s = self.now() - self.sweep_start_t;
                self.sweep_start_t = self.now();
            }
            self.retune = Some(self.hops[self.hop]);
        }
    }

    fn in_span(&self, freq_hz: f64) -> bool {
        (freq_hz - self.center_hz as f64).abs() < self.sample_rate * 0.40
    }

    /// Turn the dwell's spectrum into observations.
    fn observe(&mut self) -> Vec<Observation> {
        let wide = self.sample_rate >= WIDE_RATE;
        let min_width = if wide { 1.5e6 } else { self.sample_rate * 0.5 };
        let a = self.psd.analyze(self.cfg.threshold_db, min_width, self.floor);
        self.last_total = a.total_power;
        // Could one carrier be filling this capture edge to edge? Yes until
        // the band's floor is known, and whenever this dwell's own floor
        // reads well above it.
        let filled = match self.floor {
            Some(f) => a.local_floor > 1.6 * f,
            None => true,
        } || self.dwells < 3;
        self.dwells += 1;
        // Floor tracker: follow a lower floor at once, a higher one slowly
        // (0.5 dB per dwell), so one busy dwell does not raise it.
        self.floor = Some(match self.floor {
            Some(f) if a.local_floor > f => f * 1.12_f64.min(a.local_floor / f),
            _ => a.local_floor,
        });
        let bins = self.psd.bins() as f64;
        let center = self.center_hz as f64;
        let now = self.now();

        // Plan channels inside this capture: level over the floor.
        let usable = self.sample_rate * 0.44;
        let lo = (center - usable).max(0.0) as u64;
        let hi = (center + usable) as u64;
        for b in channels::BANDS {
            for (i, m) in b.mhz.iter().enumerate() {
                let f = *m as u64 * 1_000_000;
                if f < lo || f > hi {
                    continue;
                }
                // ±3 MHz, less for a channel near the edge of the capture.
                let half = 3.0e6_f64.min(usable - (f as f64 - center).abs());
                if half < 0.5e6 {
                    continue;
                }
                if let Some(p) = self.psd.band_power(f as f64 - center, half) {
                    let noise = a.floor * (2.0 * half / self.sample_rate * bins);
                    let name = channels::ChannelName { band: b.id, channel: i as u8 + 1, freq_hz: f };
                    let level_db = ((100.0 * (p / noise).max(1e-3).log10()).round() / 10.0) as f32;
                    // A frequency shared by two bands keeps the first name.
                    let e = self.levels.entry(f).or_insert_with(|| ChannelLevel {
                        label: name.label(),
                        freq_hz: f,
                        level_db,
                        t_s: now,
                    });
                    e.level_db = level_db;
                    e.t_s = now;
                }
            }
        }

        let mut out = Vec::new();
        let mut regions: Vec<&Region> = a.regions.iter().collect();
        regions.sort_by(|x, y| y.power.total_cmp(&x.power));
        for r in regions.into_iter().take(4) {
            let bw = r.bandwidth_hz();
            let v = self.check_region(center + r.centroid_hz, r.centroid_hz, bw);
            let clipped = r.clipped_lo || r.clipped_hi;
            // Carrier-to-noise in the check's channel filter, for the
            // constant-envelope test.
            let gamma = 10f64.powf(r.snr_db as f64 / 10.0);
            let cv2_const = (1.0 + 2.0 * gamma) / (1.0 + gamma).powi(2);
            let constancy = ((1.0 - v.envelope_cv2 as f64) / (1.0 - cv2_const).max(1e-3)).clamp(0.0, 1.0);
            let class = if v.line_corr >= CONFIRM_CORR {
                SignalClass::AnalogVideo
            } else if wide
                && !clipped
                && (2.5e6..=26.0e6).contains(&bw)
                && r.duty >= 0.95
                && r.peak_fraction < 0.5
                && r.snr_db >= 8.0
                && constancy >= 0.7
            {
                SignalClass::FmUnconfirmed
            } else {
                SignalClass::Other
            };
            out.push(Observation {
                freq_hz: center + r.centroid_hz,
                bandwidth_hz: bw,
                power: r.power,
                snr_db: r.snr_db,
                duty: r.duty,
                flatness: r.flatness,
                video: v,
                class,
                clipped,
                slice: false,
            });
        }
        // Nothing stands out: either the band is empty or one carrier fills
        // the capture edge to edge (always so on a narrow radio). The
        // line-rate check tells which.
        if out.iter().all(|o| o.class != SignalClass::AnalogVideo) && ((a.regions.is_empty() && filled) || !wide) {
            let off = if wide { a.centroid_hz } else { 0.0 };
            let v = video::check(&self.keep, self.sample_rate, off, self.sample_rate * 0.8);
            if v.line_corr >= CONFIRM_CORR {
                let noise = self.floor.unwrap_or(a.floor) * bins;
                let power = (a.total_power - noise).max(a.total_power * 0.01);
                out.push(Observation {
                    freq_hz: center + off,
                    bandwidth_hz: self.sample_rate * 0.88,
                    power,
                    snr_db: (10.0 * (power / noise).log10()) as f32,
                    duty: 1.0,
                    flatness: 0.0,
                    video: v,
                    class: SignalClass::AnalogVideo,
                    clipped: true,
                    slice: true,
                });
            }
        }
        out
    }

    /// The line-rate check, rationed: a transmitter already confirmed is
    /// re-checked every fifth dwell, and a carrier that keeps failing (a
    /// Wi-Fi access point that is always there) at a falling rate, down to
    /// every eighth. Anything new is checked at once.
    fn check_region(&mut self, freq_hz: f64, offset_hz: f64, bandwidth_hz: f64) -> VideoCheck {
        let dwell = self.dwells;
        if let Some(t) = self
            .tracks
            .iter()
            .find(|t| t.reported && t.video_hits >= self.cfg.confirm_hits && (t.freq_hz - freq_hz).abs() < 4.0e6)
        {
            if dwell % 5 != 0 {
                return t.obs.video;
            }
        }
        if let Some(r) = self.rejects.iter().find(|r| (r.freq_hz - freq_hz).abs() < 2.0e6) {
            if dwell < r.next_dwell {
                return r.last;
            }
        }
        let v = video::check(&self.keep, self.sample_rate, offset_hz, bandwidth_hz);
        self.rejects.retain(|r| dwell < r.next_dwell + 64);
        let known = self.rejects.iter().position(|r| (r.freq_hz - freq_hz).abs() < 2.0e6);
        if v.line_corr >= CONFIRM_CORR {
            if let Some(i) = known {
                self.rejects.swap_remove(i);
            }
        } else {
            // A confirmed transmitter that now fails stops being taken on
            // trust: its cached result is this failure until it passes again.
            for t in self.tracks.iter_mut().filter(|t| (t.freq_hz - freq_hz).abs() < 4.0e6) {
                t.obs.video = v;
            }
            match known {
                Some(i) => {
                    let r = &mut self.rejects[i];
                    r.fails += 1;
                    r.last = v;
                    r.next_dwell = dwell + (1u64 << r.fails.saturating_sub(2).min(3));
                }
                None => self.rejects.push(Reject { freq_hz, fails: 1, next_dwell: dwell + 1, last: v }),
            }
        }
        v
    }

    fn update_tracks(&mut self, obs: Vec<Observation>) {
        let now = self.now();
        let scanning = self.is_scanning();
        let wide = self.sample_rate >= WIDE_RATE;
        let mut matched = vec![false; self.tracks.len()];
        for o in obs.into_iter().filter(|o| o.class != SignalClass::Other) {
            if o.class == SignalClass::FmUnconfirmed && self.cfg.video_required {
                continue;
            }
            let tol = if o.clipped { 9.0e6 } else { 4.0e6 };
            let hit = self
                .tracks
                .iter()
                .enumerate()
                .filter(|(_, t)| (t.freq_hz - o.freq_hz).abs() < tol)
                .min_by(|a, b| (a.1.freq_hz - o.freq_hz).abs().total_cmp(&(b.1.freq_hz - o.freq_hz).abs()))
                .map(|(i, _)| i);
            let is_video = o.class == SignalClass::AnalogVideo;
            match hit {
                Some(i) => {
                    let t = &mut self.tracks[i];
                    if matched.get(i).copied().unwrap_or(false) {
                        continue; // two regions of one carrier
                    }
                    if i < matched.len() {
                        matched[i] = true;
                    }
                    // A whole view of the carrier fixes its frequency; a
                    // clipped one never moves it.
                    if !o.clipped {
                        t.freq_hz = if t.whole { 0.7 * t.freq_hz + 0.3 * o.freq_hz } else { o.freq_hz };
                        t.whole = true;
                    }
                    t.hits += 1;
                    t.misses = 0;
                    t.peak_snr_db = t.peak_snr_db.max(o.snr_db);
                    if is_video {
                        t.video_hits += 1;
                        t.best_corr = t.best_corr.max(o.video.line_corr);
                        match o.video.standard {
                            Some(Standard::Pal) => t.votes.0 += 1,
                            Some(Standard::Ntsc) => t.votes.1 += 1,
                            None => {}
                        }
                    }
                    // Keep the clearer view when this one is clipped.
                    if !o.clipped || !t.whole {
                        t.obs = o;
                    } else {
                        t.obs.video = o.video;
                    }
                }
                None => {
                    // While scanning on a wide radio a clipped carrier is
                    // left for the hop that sees it whole, so its skirt
                    // does not become a ghost on the next channel.
                    if o.clipped && scanning && wide {
                        continue;
                    }
                    let votes = match o.video.standard {
                        Some(Standard::Pal) => (1, 0),
                        Some(Standard::Ntsc) => (0, 1),
                        None => (0, 0),
                    };
                    self.tracks.push(Track {
                        freq_hz: o.freq_hz,
                        named_hz: None,
                        hits: 1,
                        video_hits: is_video as u32,
                        misses: 0,
                        first_t: now,
                        last_report_t: now,
                        reported: false,
                        reported_video: false,
                        whole: !o.clipped,
                        peak_snr_db: o.snr_db,
                        best_corr: o.video.line_corr,
                        votes,
                        obs: o,
                    });
                }
            }
        }
        // Tracks this capture covers but did not see.
        let center = self.center_hz;
        let span = self.sample_rate * 0.40;
        for (i, t) in self.tracks.iter_mut().enumerate() {
            let covered = (t.freq_hz - center as f64).abs() < span;
            if i < matched.len() && !matched[i] && covered {
                t.misses += 1;
            }
        }
        let cfg = &self.cfg;
        let mut events = Vec::new();
        self.tracks.retain_mut(|t| {
            if t.reported && t.misses >= cfg.lost_misses {
                events.push(FpvEvent { kind: EventKind::Lost, report: report(t, now, center, true) });
                return false;
            }
            if !t.reported && t.misses >= 2 {
                return false;
            }
            if t.misses > 0 {
                return true;
            }
            let ready = if t.video_hits > 0 {
                t.video_hits >= cfg.confirm_hits
            } else {
                // Without line sync, ask for three times the evidence.
                t.hits >= cfg.confirm_hits * 3
            };
            if !t.reported && ready {
                t.reported = true;
                t.reported_video = t.video_hits > 0;
                t.last_report_t = now;
                events.push(FpvEvent { kind: EventKind::Detect, report: report(t, now, center, false) });
            } else if t.reported
                && (now - t.last_report_t >= cfg.status_interval_s
                    || (!t.reported_video && t.video_hits >= cfg.confirm_hits))
            {
                t.reported_video = t.video_hits > 0;
                t.last_report_t = now;
                events.push(FpvEvent { kind: EventKind::Status, report: report(t, now, center, false) });
            }
            true
        });
        self.events.extend(events);
    }

    pub fn status(&self) -> Status {
        let now = self.now();
        let bins = self.psd.bins() as f64;
        Status {
            center_hz: self.center_hz,
            sample_rate: self.sample_rate,
            scanning: self.is_scanning(),
            hops: self.hops.len(),
            sweeps: self.sweeps,
            sweep_s: self.sweep_s,
            noise_dbfs: self.floor.map(|f| ((100.0 * (f * bins).log10()).round() / 10.0) as f32).unwrap_or(-200.0),
            active: self
                .tracks
                .iter()
                .filter(|t| t.reported)
                .map(|t| report_peek(t, now, self.center_hz))
                .collect(),
            levels: self.levels.values().cloned().collect(),
        }
    }
}

/// Name a track's channel; sticky once set so a megahertz of drift does not
/// rename a transmitter between two neighbouring plans.
fn name_of(t: &mut Track, capture_center: u64) -> u64 {
    if let Some(n) = t.named_hz {
        if (n as f64 - t.freq_hz).abs() < 3.0e6 || t.obs.slice {
            return n;
        }
    }
    // A carrier seen only as a slice is named for the nearest channel to
    // the capture centre (the hop was aimed at it).
    let slice = t.obs.slice && !t.whole;
    let f = if slice { capture_center as f64 } else { t.freq_hz };
    let tol = if t.whole { 4_000_000 } else { 6_000_000 };
    let n = channels::nearest(f.round() as u64, tol)
        .map(|c| c.freq_hz)
        .unwrap_or_else(|| (t.freq_hz / 1e6).round() as u64 * 1_000_000);
    t.named_hz = Some(n);
    n
}

fn report(t: &mut Track, now: f64, capture_center: u64, lost: bool) -> Report {
    let named = name_of(t, capture_center);
    build(t, named, now, lost)
}

fn report_peek(t: &Track, now: f64, _capture_center: u64) -> Report {
    let named = t.named_hz.unwrap_or_else(|| (t.freq_hz / 1e6).round() as u64 * 1_000_000);
    build(t, named, now, false)
}

fn round(v: f64, places: i32) -> f64 {
    let k = 10f64.powi(places);
    (v * k).round() / k
}

fn build(t: &Track, named: u64, now: f64, lost: bool) -> Report {
    let names = channels::aliases(named, 500_000);
    let first = names.first().copied();
    let video = t.video_hits > 0;
    let standard = match t.votes {
        (p, n) if p > n => Some(Standard::Pal),
        (p, n) if n > p => Some(Standard::Ntsc),
        _ => None,
    };
    let o = &t.obs;
    let confidence = if video {
        // 0.6 for a bare pass, 0.99 for a clean picture seen repeatedly.
        let c = ((t.best_corr - CONFIRM_CORR) / 0.4).clamp(0.0, 1.0);
        let seen = if t.video_hits >= 2 { 1.0 } else { 0.85 };
        (0.6 + 0.39 * c) * seen
    } else {
        0.35 + 0.15 * (1.0 - o.video.envelope_cv2).clamp(0.0, 1.0)
    };
    let mhz = named as f64 / 1e6;
    let what = if video {
        match standard {
            Some(s) => format!("Analog FPV video ({})", s.as_str().to_uppercase()),
            None => "Analog FPV video".to_string(),
        }
    } else {
        "Wideband FM carrier, no line sync".to_string()
    };
    let description = match first {
        Some(c) => format!("{what} on {} ({mhz:.0} MHz)", c.label()),
        None => format!("{what} at {mhz:.0} MHz"),
    };
    Report {
        id: format!("{mhz:.0}"),
        transport: "analog_fm",
        description,
        status: if lost { "lost" } else { "active" },
        confidence: round(confidence as f64, 2),
        video,
        signal: if video { SignalClass::AnalogVideo } else { SignalClass::FmUnconfirmed },
        standard,
        line_hz: standard.map(|s| (s.line_hz() * 10.0).round() / 10.0),
        line_corr: round(t.best_corr as f64, 3),
        band: first.map(|c| c.band),
        band_name: first.map(|c| c.band_name()),
        channel: first.map(|c| c.channel),
        channel_label: first.map(|c| c.label()),
        channels: names.iter().map(|c| c.label()).collect(),
        channel_hz: named,
        center_hz: t.freq_hz.round().max(0.0) as u64,
        bandwidth_hz: o.bandwidth_hz.round() as u64,
        power_dbfs: round(10.0 * o.power.max(1e-30).log10(), 1),
        snr_db: round(o.snr_db as f64, 1),
        peak_snr_db: round(t.peak_snr_db as f64, 1),
        duty: round(o.duty as f64, 2),
        envelope_cv2: round(o.video.envelope_cv2 as f64, 3),
        clipped: !t.whole,
        hits: t.hits,
        age_s: ((now - t.first_t) * 100.0).round() / 100.0,
    }
}

/// Normalize an event into an xng drone message.
pub fn to_message(ev: &FpvEvent, source: Provenance) -> Message {
    let r = &ev.report;
    Message {
        mode: Mode::Fpv,
        timestamp: chrono::Utc::now(),
        frequency_hz: r.channel_hz,
        signal: SignalQuality {
            rssi_db: Some(r.power_dbfs as f32),
            snr_db: Some(r.snr_db as f32),
            ..Default::default()
        },
        // A detection is not a checked frame; `crc_ok` marks it as a result
        // the detector stands behind (position-less drone entities need it).
        decode: DecodeQuality { crc_ok: true, fec_corrected: None, errors: None },
        body: MessageBody::Drone {
            protocol: PROTOCOL.to_string(),
            kind: ev.kind.as_str().to_string(),
            details: serde_json::to_value(r).unwrap_or(serde_json::Value::Null),
        },
        raw: None,
        source,
    }
}
