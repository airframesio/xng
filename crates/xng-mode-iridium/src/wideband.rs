//! Wideband Iridium front end: FFT burst detection across the whole
//! capture (gr-iridium's architecture — facts from iridium-sniffer's
//! ARCHITECTURE.md, GPL, facts only: sliding FFT with per-bin adaptive
//! noise floor, ~40 kHz burst grouping, per-burst downmix to the 250 kHz
//! channel rate) feeding the existing single-channel demodulator.

use crate::demod::IridiumDemod;
use crate::CHANNEL_RATE;
use num_complex::Complex;
use rayon::prelude::*;
use rustfft::Fft;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use xng_dsp::Ddc;

/// Detection threshold in dB over the noise-floor mean. gr-iridium's
/// fft_burst_tagger defaults to 7 dB, but measured on the off-air capture a
/// 7 dB threshold *hurts* xng: the extra weak/noise detections each claim a
/// ±burst_width mask and starve the real bursts, and a no-gate single-shot
/// can't convert them — IDA fell 424→285 from 16→11 dB. xng's per-peak +
/// single-shot pipeline wants ~16 dB; tune with XNG_IRIDIUM_THRESHOLD_DB.
const THRESHOLD_DB: f32 = 16.0;
/// Frames averaged into the noise-floor baseline (gr-iridium history_size). A
/// true windowed mean (vs an EMA) has low frame-to-frame variance, so a 7 dB
/// threshold detects weak bursts without the noise an EMA produced at low
/// thresholds.
const HISTORY: usize = 512;
/// Blackman window equivalent noise bandwidth (gr-iridium fft_burst_tagger).
const ENBW: f32 = 1.72;
/// Burst spectral width for the detection mask (gr-iridium fft_burst_tagger
/// default). Each detected burst masks ±BURST_WIDTH_HZ/2 so neighbouring
/// duplex channels (~41.7 kHz apart) are detected separately, not merged.
const BURST_WIDTH_HZ: f32 = 40_000.0;
/// Frames to average into the noise floor before detecting. Seeding the
/// floor from a single frame (its random per-bin magnitude) leaves many
/// bins initialized near a noise null, so for the EMA's whole settling
/// time those bins read tens of dB "hot" and fire spuriously — fatal at
/// the larger FFTs of higher capture rates. A short warmup mean fixes
/// the floor before any detection. 64 frames ≈ 33 ms, well before the
/// first real burst.
const WARMUP_FRAMES: u64 = 64;
/// Maximum burst duration in seconds.
const MAX_BURST_S: f64 = 0.092;
/// Time to keep capturing after the burst leaves the detector. gr-iridium uses
/// 16 ms; xng goes to 24 ms because it also keeps the burst's *detection* alive
/// that much longer (the finish test below uses POST_S), bridging the short
/// TDMA gaps so the multi-frame demod catches adjacent frames in one window.
/// Measured: 12→24 ms lifts 300s CRC-OK IDA 463→489 (beyond 24 ms total IDA
/// still rises but CRC-OK plateaus). Tunable via XNG_IRIDIUM_POST_MS.
const POST_S: f64 = 0.024;
/// Pre-burst samples to include (preamble ramp).
const PRE_S: f64 = 0.004;
/// One-sided channel passband for the per-burst DDC. gr-iridium's input_fir is
/// a *gentle* low_pass_2 (cutoff burst_width/2 ≈ 20 kHz but a 40 kHz transition,
/// so it still passes energy out past 28 kHz); xng's DDC is a sharp Blackman-
/// Harris FIR, so the cutoff that best matches gr's *effective* channel sits
/// wider than gr's nominal 20 kHz. With the 24 ms post-roll + multi-frame decode
/// capturing more of each burst, the optimum moved out to 28 kHz: re-sweeping at
/// the current config, 24→28 kHz lifts 300s CRC-OK IDA 489→495 (60s 286→293),
/// the wider channel passing more weak-burst energy. Tunable via
/// XNG_IRIDIUM_PASSBAND_HZ.
const WIDEBAND_PASSBAND_HZ: f64 = 28_000.0;
/// Most `process` calls' worth of bursts allowed in flight on the worker
/// pool before `process` waits for them (back-pressure on the reader).
const MAX_INFLIGHT: usize = 256;

/// What the caller tags a `process` call with (sample time, signal level);
/// handed back with each burst that call finished, however late it completes.
pub type Stamp = (f64, f32);

/// Centered ("same") matched-filter convolution: output aligned to input (no
/// net group delay, symmetric taps), zero-padded at the edges.
///
/// Each output adds `x[i + k - half] * taps[k]` for the in-range `k` in
/// increasing order. Away from the edges every tap is in range, so that run
/// is computed without the per-tap bounds test (same terms, same order, so
/// the same result); only the first and last `half` outputs take the
/// checked path.
fn matched_filter(x: &[Complex<f32>], taps: &[f32]) -> Vec<Complex<f32>> {
    let n = taps.len();
    let half = n / 2;
    let checked = |i: usize| {
        let mut acc = Complex::new(0.0f32, 0.0);
        for (k, &tap) in taps.iter().enumerate() {
            let idx = i as isize + k as isize - half as isize;
            if idx >= 0 && (idx as usize) < x.len() {
                acc += x[idx as usize] * tap;
            }
        }
        acc
    };
    let mut out = Vec::with_capacity(x.len());
    // Outputs whose whole window [i - half, i - half + n) lies inside x.
    let lo = half.min(x.len());
    let hi = (x.len() + half).saturating_sub(n).max(lo).min(x.len());
    out.extend((0..lo).map(checked));
    for i in lo..hi {
        let win = &x[i - half..i - half + n];
        let mut acc = Complex::new(0.0f32, 0.0);
        for (s, &tap) in win.iter().zip(taps) {
            acc += *s * tap;
        }
        out.push(acc);
    }
    out.extend((hi..x.len()).map(checked));
    out
}

struct ActiveBurst {
    /// Center bin of the detection.
    bin: usize,
    /// First detection frame index.
    start_frame: u64,
    /// Last frame the burst was seen in.
    last_frame: u64,
}

pub struct IridiumWideband {
    input_rate: f64,
    fft: Arc<dyn Fft<f32>>,
    nfft: usize,
    window: Vec<f32>,
    /// Per-bin noise-floor baseline (gr-iridium): a rolling mean over the last
    /// HISTORY frames, kept frame-major like gr's — one contiguous nfft row per
    /// frame (`base_hist`, row `base_row`), `base_sum[k]` the running sum of
    /// bin k's column, `base_n` the rows filled. A bin under an active burst
    /// writes its own current mean instead of its magnitude (per-bin freeze),
    /// so a sustained burst never lifts its own floor while the rest of the
    /// band still tracks slow noise drift.
    base_sum: Vec<f32>,
    base_hist: Vec<f32>,
    base_n: u32,
    base_row: usize,
    /// Ring buffer of raw samples (absolute indexing).
    buf: Vec<Complex<f32>>,
    start_abs: u64,
    /// Next FFT frame index to process.
    next_frame: u64,
    /// Frames folded into the floor so far (for the warmup mean).
    floor_frames: u64,
    active: Vec<ActiveBurst>,
    /// Emit per-burst detection diagnostics (XNG_IRIDIUM_DEBUG set).
    debug: bool,
    /// Detection threshold over the per-bin noise floor (XNG_IRIDIUM_THRESHOLD).
    det_threshold: f32,
    /// Burst-mask half-width in bins (±this is masked around each detected
    /// burst so neighbours stay separate). From XNG_IRIDIUM_BURST_WIDTH_HZ.
    half_width_bins: usize,
    /// Minimum FFT-frame span (`last_frame - start_frame`) for a burst to be
    /// extracted. gr-iridium tags every burst hot in even a single FFT frame; xng
    /// originally required ≥2 (span≥3 frames) to drop single-frame noise blips, but
    /// that also dropped weak bursts whose energy only clears threshold briefly.
    /// XNG_IRIDIUM_MIN_BURST_SPAN.
    min_burst_span: u64,
    /// Recent decoded-bit hashes, to drop duplicate re-detections of one burst
    /// (a strong burst's skirt re-detected off center decodes to the same bits).
    recent_bits: std::collections::VecDeque<u64>,
    /// Per-burst extraction settings, shared with the worker jobs.
    cfg: Arc<ExtractCfg>,
    /// Finished jobs come back on this channel as (group, index, bursts).
    tx: mpsc::Sender<(u64, usize, Vec<WidebandBurst>)>,
    rx: mpsc::Receiver<(u64, usize, Vec<WidebandBurst>)>,
    /// Groups submitted but not yet released, by submission order.
    pending: BTreeMap<u64, Group>,
    next_group: u64,
    /// Live decoding: lighten the per-burst work while decoding takes most
    /// of the input's own duration (`set_shed_load`).
    shed_load: bool,
    /// Smoothed decode time / input duration.
    load: f64,
}

/// Lighten the per-burst work above this share of real time, and go back to
/// full work below `LOAD_LIGHT_OFF`.
const LOAD_LIGHT_ON: f64 = 0.85;
const LOAD_LIGHT_OFF: f64 = 0.6;

/// A demodulated burst: bit stream plus its frequency offset from the capture
/// center. `bits` is the unfiltered demod; `alt_bits` is the matched-filter
/// alternate (present only when it differs). The frame/CRC layer decodes
/// `bits` first and uses `alt_bits` only if the primary yields no valid frame —
/// so clean strong bursts stay bit-exact while weak bursts get the matched
/// filter's rescue.
pub struct WidebandBurst {
    pub offset_hz: f64,
    pub bits: Vec<u8>,
    pub alt_bits: Option<Vec<u8>>,
    /// Per-bit reliabilities for `bits`, present only on the IRID-5 max-effort
    /// soft-decode path (`XNG_IRIDIUM_MAX_EFFORT`); parallel to `bits`.
    pub soft: Option<Vec<f32>>,
}

impl IridiumWideband {
    /// `input_rate` must be an integer multiple of the 250 kHz channel
    /// rate (2.0/2.5/5/10 MHz captures qualify).
    pub fn new(input_rate: f64) -> Result<Self, String> {
        let decim = (input_rate / CHANNEL_RATE).round() as usize;
        if (input_rate - decim as f64 * CHANNEL_RATE).abs() > 1e-6 || decim == 0 {
            return Err(format!(
                "input rate {input_rate} is not an integer multiple of {CHANNEL_RATE}"
            ));
        }
        // FFT sized for ~1 kHz bins (gr-iridium: 2^round(log2(fs/1000))).
        let nfft = (input_rate / 1000.0).round() as usize;
        let nfft = 1usize << (usize::BITS - 1 - nfft.leading_zeros());
        let window: Vec<f32> = (0..nfft)
            .map(|n| {
                // Blackman.
                let x = std::f32::consts::TAU * n as f32 / (nfft - 1) as f32;
                0.42 - 0.5 * x.cos() + 0.08 * (2.0 * x).cos()
            })
            .collect();
        let (tx, rx) = mpsc::channel();
        Ok(Self {
            input_rate,
            fft: rustfft::FftPlanner::new().plan_fft_forward(nfft),
            nfft,
            window,
            // Filled from the first frame, then a slow symmetric EMA
            // (gr-iridium averages a 512-frame history; an asymmetric
            // min-tracker would sit far below the mean of
            // exponentially-distributed noise bins and fire constantly).
            base_sum: Vec::new(),
            base_hist: Vec::new(),
            base_n: 0,
            base_row: 0,
            buf: Vec::new(),
            start_abs: 0,
            next_frame: 0,
            floor_frames: 0,
            active: Vec::new(),
            debug: std::env::var("XNG_IRIDIUM_DEBUG").is_ok(),
            // Relative-magnitude threshold vs the noise-floor mean:
            // 10^(dB/10)/ENBW (gr-iridium). 7 dB → ≈2.9× the mean bin power.
            det_threshold: {
                let db = crate::demod::env_f32("XNG_IRIDIUM_THRESHOLD_DB", THRESHOLD_DB);
                10f32.powf(db / 10.0) / ENBW
            },
            min_burst_span: crate::demod::env_f32("XNG_IRIDIUM_MIN_BURST_SPAN", 2.0) as u64,
            half_width_bins: {
                // ±20 kHz mask around each burst (gr-iridium burst_width 40 kHz).
                // Duplex channels are ~41.7 kHz apart, so neighbours are not
                // masked into one another.
                let bw = crate::demod::env_f32("XNG_IRIDIUM_BURST_WIDTH_HZ", BURST_WIDTH_HZ) as f64;
                let bin_width = input_rate / nfft as f64;
                ((bw / bin_width / 2.0).round() as usize).max(1)
            },
            recent_bits: std::collections::VecDeque::new(),
            // Root-raised-cosine matched filter (matched to Iridium's RRC
            // transmit pulse; gr-iridium uses RRC alpha 0.4, 51 taps). The
            // received TX-RRC pulse convolved with this RX-RRC is a full raised
            // cosine — Nyquist, so the symbol centers carry no inter-symbol
            // interference, which the unfiltered primary path does suffer.
            // Applied as the alternate after the unfiltered demod (see
            // `extract`); on by default, XNG_IRIDIUM_RC_ALPHA=0 disables it.
            tx,
            rx,
            pending: BTreeMap::new(),
            next_group: 0,
            cfg: Arc::new(ExtractCfg {
            input_rate,
            xlat: if std::env::var("XNG_IRIDIUM_DDC").is_ok() {
                None
            } else {
                let pb = crate::demod::env_f32("XNG_IRIDIUM_PASSBAND_HZ", WIDEBAND_PASSBAND_HZ as f32) as f64;
                Ddc::new(input_rate, CHANNEL_RATE, 0.0, pb).ok().and_then(|d| d.single_stage_equivalent())
            },
            post_s: crate::demod::env_f32("XNG_IRIDIUM_POST_MS", (POST_S * 1000.0) as f32) as f64 / 1000.0,
            passband_hz: crate::demod::env_f32("XNG_IRIDIUM_PASSBAND_HZ", WIDEBAND_PASSBAND_HZ as f32) as f64,
            mf_taps: {
                let alpha = crate::demod::env_f32("XNG_IRIDIUM_RC_ALPHA", 0.4) as f64;
                if alpha > 0.0 {
                    crate::modulate::rrc_taps(CHANNEL_RATE / crate::demod::SYMBOL_RATE, 51, alpha)
                } else {
                    Vec::new()
                }
            },
            lightened: AtomicBool::new(false),
            }),
            shed_load: false,
            load: 0.0,
        })
    }

    /// Live decoding: when decoding takes more than 85% of the input's real
    /// time, drop the residual-CFO search grid (about a third of the work)
    /// until it is back under 60%. A decoder that can't keep up makes the
    /// radio drop whole USB transfers, which loses every burst in them; this
    /// loses only the few frames the grid would have rescued. The runtime turns
    /// it on for demod effort Live (live sessions, and the TUI, which plays
    /// files in real time); `xng decode` uses Max and never sheds, so its
    /// results don't depend on the machine's speed.
    pub fn set_shed_load(&mut self, on: bool) {
        self.shed_load = on;
        if !on {
            self.cfg.lightened.store(false, Ordering::Relaxed);
        }
    }

    /// True while the per-burst work is lightened to keep up.
    pub fn lightened(&self) -> bool {
        self.cfg.lightened.load(Ordering::Relaxed)
    }

    /// Feed wideband IQ and wait for every burst it finishes; returns the
    /// demodulated bursts (bit streams with their frequency offsets).
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<WidebandBurst> {
        let mut out: Vec<WidebandBurst> = self.process_stamped(input, (0.0, 0.0)).into_iter().map(|(_, b)| b).collect();
        out.extend(self.finish().into_iter().map(|(_, b)| b));
        out
    }

    /// Feed wideband IQ without waiting: bursts it finishes are demodulated
    /// on the rayon pool, and each call returns those that have completed
    /// since, in detection order, tagged with the `stamp` of the call that
    /// finished them. `finish` returns the rest at end of stream.
    pub fn process_stamped(&mut self, input: &[Complex<f32>], stamp: Stamp) -> Vec<(Stamp, WidebandBurst)> {
        let started = self.shed_load.then(std::time::Instant::now);
        let out = self.process_inner(input, stamp);
        if let Some(t) = started {
            if !input.is_empty() {
                // Reader-thread time per input duration: it includes waiting
                // on the burst workers when too many groups are in flight.
                let ratio = t.elapsed().as_secs_f64() / (input.len() as f64 / self.cfg.input_rate);
                // Time constant under a second at typical 13-26 ms reads.
                self.load += 0.02 * (ratio - self.load);
                if self.load > LOAD_LIGHT_ON {
                    self.cfg.lightened.store(true, Ordering::Relaxed);
                } else if self.load < LOAD_LIGHT_OFF {
                    self.cfg.lightened.store(false, Ordering::Relaxed);
                }
            }
        }
        out
    }

    fn process_inner(&mut self, input: &[Complex<f32>], stamp: Stamp) -> Vec<(Stamp, WidebandBurst)> {
        self.buf.extend_from_slice(input);
        // Bursts that finish this call; demodulated in parallel below. The
        // detection loop stays sequential (the noise-floor EMA is stateful),
        // but per-burst extract is independent and the heavy part (DDC +
        // demod over a whole burst at the input rate), so it parallelizes.
        let mut to_extract: Vec<ActiveBurst> = Vec::new();
        let frame_len = self.nfft as u64;

        // Each frame's windowed FFT magnitude spectrum is an independent
        // computation, and the FFTs dominate the per-frame cost at high
        // capture rates. Compute them all in parallel up front; the stateful
        // noise-floor + burst detection below then runs sequentially over
        // them in frame order, so the result is identical to the previous
        // inline single-threaded version.
        let buf_end = self.start_abs + self.buf.len() as u64;
        let frame_rels: Vec<usize> = {
            let mut rels = Vec::new();
            let mut nf = self.next_frame;
            while nf * frame_len + frame_len <= buf_end {
                rels.push((nf * frame_len - self.start_abs) as usize);
                nf += 1;
            }
            rels
        };
        let (fft, samples, window, nfft) = (&self.fft, &self.buf, &self.window, self.nfft);
        let mags: Vec<Vec<f32>> = frame_rels
            .par_iter()
            .map(|&rel| {
                let mut spec: Vec<Complex<f32>> = samples[rel..rel + nfft]
                    .iter()
                    .zip(window)
                    .map(|(s, &w)| s * w)
                    .collect();
                fft.process(&mut spec);
                spec.iter().map(|c| c.norm_sqr()).collect()
            })
            .collect();

        let post_s = crate::demod::env_f32("XNG_IRIDIUM_POST_MS", (POST_S * 1000.0) as f32) as f64 / 1000.0;
        let post_frames = (post_s * self.input_rate / frame_len as f64).ceil() as u64;
        let max_frames = (MAX_BURST_S * self.input_rate / frame_len as f64).ceil() as u64;
        let hw = self.half_width_bins as i64;
        for mag in &mags {
            if self.base_sum.is_empty() {
                self.base_sum = vec![0.0; self.nfft];
                self.base_hist = vec![0.0; self.nfft * HISTORY];
            }
            self.floor_frames += 1;
            // Warm up the rolling-mean baseline before detecting (detecting on a
            // half-filled mean produces band-wide false bursts).
            let detecting = self.floor_frames > WARMUP_FRAMES;

            // Per-peak burst detection over the gr-iridium rolling-mean baseline:
            // relative magnitude = mag / mean; hot when it clears the dB/ENBW
            // threshold. The fixed-width burst mask lets the duplex IDA band's
            // many bursts (~42 kHz apart) each claim their own ±half_width.
            let mut hot = vec![false; self.nfft];
            // One reciprocal per frame: every bin's mean is over the same rows.
            let inv_n = if self.base_n > 0 { 1.0 / self.base_n as f32 } else { 0.0 };
            if detecting && self.base_n > 0 {
                let n = self.nfft;
                let (sum, m) = (&self.base_sum[..n], &mag[..n]);
                let thr = self.det_threshold * inv_n;
                for (k, h) in hot[..n].iter_mut().enumerate() {
                    *h = (sum[k] > 0.0) & (m[k] > sum[k] * thr);
                }
            }

            // Extend active bursts whose center still carries energy.
            for a in &mut self.active {
                let c = a.bin as i64;
                if (-1..=1).any(|d| {
                    let b = c + d;
                    b >= 0 && (b as usize) < self.nfft && hot[b as usize]
                }) {
                    a.last_frame = self.next_frame;
                }
            }

            // Mask the ±half_width region of every active burst (true = bin
            // available), so an in-progress burst spawns no duplicate and its
            // bins are frozen out of the baseline below.
            let mut mask = vec![true; self.nfft];
            for a in &self.active {
                let lo = (a.bin as i64 - hw).max(0) as usize;
                let hi = (a.bin as i64 + hw).min(self.nfft as i64 - 1) as usize;
                mask[lo..=hi].fill(false);
            }

            if detecting {
                // Every available hot bin is a candidate peak; claim them
                // strongest first (by relative magnitude over the mean).
                let mut peaks: Vec<(usize, f32)> = Vec::new();
                for k in hw as usize..self.nfft - hw as usize {
                    if mask[k] && hot[k] {
                        let mean = self.base_sum[k] * inv_n;
                        peaks.push((k, if mean > 0.0 { mag[k] / mean } else { 0.0 }));
                    }
                }
                peaks.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
                for (peak_bin, _) in peaks {
                    if !mask[peak_bin] {
                        continue;
                    }
                    // Center the burst on the peak bin (gr-iridium uses the
                    // integer peak bin). Unlike an energy centroid over the
                    // contiguous hot run, this stays on the true channel center
                    // even at low thresholds where the hot run widens — the wide
                    // run's centroid drifts off-center and the per-burst DDC then
                    // clips the burst.
                    let center = peak_bin;
                    self.active.push(ActiveBurst {
                        bin: center,
                        start_frame: self.next_frame,
                        last_frame: self.next_frame,
                    });
                    let lo = (center as i64 - hw).max(0) as usize;
                    let hi = (center as i64 + hw).min(self.nfft as i64 - 1) as usize;
                    mask[lo..=hi].fill(false);
                }
            }

            // gr-iridium burst squelch: if more than ~80% of the channels are
            // "bursting" at once, the band is noise/overloaded this frame — a
            // flood of bogus detections would mask the real bursts (and explode
            // the active list). Send any already-running real bursts downstream
            // and clear the rest so the next frame starts clean.
            let max_bursts = ((self.input_rate / BURST_WIDTH_HZ as f64) * 0.8) as usize;
            if self.active.len() > max_bursts {
                for a in &self.active {
                    if a.start_frame < self.next_frame
                        && a.last_frame - a.start_frame >= self.min_burst_span
                    {
                        to_extract.push(ActiveBurst {
                            bin: a.bin,
                            start_frame: a.start_frame,
                            last_frame: a.last_frame,
                        });
                    }
                }
                self.active.clear();
            }

            // Update the rolling-mean baseline: one contiguous row per frame.
            // Bins under a burst (per-bin freeze) write their current mean,
            // so a sustained burst never lifts its own floor, while the rest
            // of the band still tracks slow noise drift.
            {
                let n = self.nfft;
                let row = &mut self.base_hist[self.base_row * n..(self.base_row + 1) * n];
                let sum = &mut self.base_sum[..n];
                let (m, keep) = (&mag[..n], &mask[..n]);
                for k in 0..n {
                    let held = if self.base_n > 0 { sum[k] * inv_n } else { m[k] };
                    let v = if keep[k] { m[k] } else { held };
                    sum[k] += v - row[k];
                    row[k] = v;
                }
                self.base_row = (self.base_row + 1) % HISTORY;
                self.base_n = (self.base_n + 1).min(HISTORY as u32);
            }

            // Finish bursts that have gone quiet (or run too long). The mask
            // already prevents split duplicates, so no frequency dedup here.
            let cur = self.next_frame;
            self.active.retain_mut(|a| {
                if cur >= a.last_frame + post_frames
                    || a.last_frame - a.start_frame > max_frames
                {
                    // gr-iridium tags even single-frame bursts; min_burst_span
                    // (default 2) controls how short a burst xng still extracts.
                    if a.last_frame - a.start_frame >= self.min_burst_span {
                        to_extract.push(ActiveBurst {
                            bin: a.bin,
                            start_frame: a.start_frame,
                            last_frame: a.last_frame,
                        });
                    }
                    false
                } else {
                    true
                }
            });

            self.next_frame += 1;
        }

        // Hand the finished bursts to the worker pool, each with its own copy
        // of its samples (done before the buffer is drained below), then take
        // back whatever groups have completed, in submission order.
        self.submit(&to_extract, stamp);
        let out = self.collect(false);

        // Drop samples no longer needed: everything before the earliest
        // active burst (minus pre-roll) or the current frame.
        let earliest = self
            .active
            .iter()
            .map(|a| a.start_frame)
            .min()
            .unwrap_or(self.next_frame)
            * frame_len;
        let pre = (PRE_S * self.input_rate) as u64;
        let keep_from = earliest.saturating_sub(pre).max(self.start_abs);
        let drop = (keep_from - self.start_abs) as usize;
        if drop > 0 && drop <= self.buf.len() {
            self.buf.drain(..drop);
            self.start_abs = keep_from;
        }
        out
    }

    /// Queue one group of finished bursts (everything one `process` call
    /// finished) on the rayon pool. Each job owns a copy of its burst's
    /// samples, so the detector keeps running while bursts demodulate.
    fn submit(&mut self, bursts: &[ActiveBurst], stamp: Stamp) {
        let frame_len = self.nfft as u64;
        let pre = (PRE_S * self.input_rate) as u64;
        let post = (self.cfg.post_s * self.input_rate) as u64;
        let mut jobs = Vec::new();
        for b in bursts {
            let s0 = (b.start_frame * frame_len).saturating_sub(pre).max(self.start_abs);
            let s1 = ((b.last_frame + 1) * frame_len + post)
                .min(self.start_abs + self.buf.len() as u64);
            if s1 <= s0 {
                continue;
            }
            // Bin → signed frequency offset.
            let bin = b.bin;
            let f_off = if bin <= self.nfft / 2 {
                bin as f64 * self.input_rate / self.nfft as f64
            } else {
                (bin as f64 - self.nfft as f64) * self.input_rate / self.nfft as f64
            };
            if self.debug {
                eprintln!(
                    "burst: bin {bin}, offset {f_off:+.0} Hz, frames {}..{} (t={:.4}s, {} frames)",
                    b.start_frame,
                    b.last_frame,
                    (b.start_frame * frame_len) as f64 / self.input_rate,
                    b.last_frame - b.start_frame + 1,
                );
            }
            let rel0 = (s0 - self.start_abs) as usize;
            let rel1 = (s1 - self.start_abs) as usize;
            jobs.push((self.buf[rel0..rel1].to_vec(), f_off));
        }
        if jobs.is_empty() {
            return;
        }
        let g = self.next_group;
        self.next_group += 1;
        self.pending.insert(g, Group { stamp, parts: (0..jobs.len()).map(|_| None).collect(), remaining: jobs.len() });
        for (i, (samples, f_off)) in jobs.into_iter().enumerate() {
            let cfg = Arc::clone(&self.cfg);
            let tx = self.tx.clone();
            rayon::spawn(move || {
                let r = extract(&cfg, &samples, f_off);
                let _ = tx.send((g, i, r));
            });
        }
    }

    /// Take finished jobs off the channel and release every completed group
    /// at the head of the queue, in submission order, through the duplicate
    /// filter. Blocks while more than MAX_INFLIGHT groups are outstanding
    /// (back-pressure on the reader), or until none are when `all` is set.
    fn collect(&mut self, all: bool) -> Vec<(Stamp, WidebandBurst)> {
        let mut out = Vec::new();
        loop {
            while let Ok((g, i, r)) = self.rx.try_recv() {
                Self::store(&mut self.pending, g, i, r);
            }
            while let Some(e) = self.pending.first_entry() {
                if e.get().remaining > 0 {
                    break;
                }
                let group = e.remove();
                for b in group.parts.into_iter().flatten().flatten() {
                    if self.fresh(&b) {
                        out.push((group.stamp, b));
                    }
                }
            }
            let wait = if all { !self.pending.is_empty() } else { self.pending.len() > MAX_INFLIGHT };
            if !wait {
                return out;
            }
            match self.rx.recv() {
                Ok((g, i, r)) => Self::store(&mut self.pending, g, i, r),
                Err(_) => return out,
            }
        }
    }

    fn store(pending: &mut BTreeMap<u64, Group>, g: u64, i: usize, r: Vec<WidebandBurst>) {
        if let Some(group) = pending.get_mut(&g) {
            group.parts[i] = Some(r);
            group.remaining -= 1;
        }
    }

    /// Drop duplicate decodes. A strong burst's spectral skirt can light
    /// bins past its ±half_width mask and be re-detected off center; the
    /// wide per-burst DDC then re-recovers the same burst from a nearby bin,
    /// so two detections at ~the same frequency yield identical bit streams.
    /// Key on the bits AND a coarse frequency bucket: a genuinely distinct
    /// channel (or a zero-order-hold image hundreds of kHz away) lands in a
    /// different bucket and is kept, while a same-frequency re-recovery is
    /// dropped.
    fn fresh(&mut self, b: &WidebandBurst) -> bool {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&b.bits, &mut h);
        let bucket = (b.offset_hz / 60_000.0).round() as i64;
        let key = std::hash::Hasher::finish(&h) ^ (bucket as u64).wrapping_mul(0x9e3779b97f4a7c15);
        if self.recent_bits.contains(&key) {
            return false;
        }
        self.recent_bits.push_back(key);
        if self.recent_bits.len() > 256 {
            self.recent_bits.pop_front();
        }
        true
    }

    /// End of stream: wait for every outstanding burst and return the rest.
    pub fn finish(&mut self) -> Vec<(Stamp, WidebandBurst)> {
        self.collect(true)
    }
}

/// Settings a burst job needs, shared read-only with the worker pool.
struct ExtractCfg {
    input_rate: f64,
    post_s: f64,
    passband_hz: f64,
    /// Raised-cosine matched-filter taps applied per burst (empty = disabled).
    mf_taps: Vec<f32>,
    /// The channel DDC's FIR cascade as one filter at the input rate, and its
    /// total decimation (see `Ddc::single_stage_equivalent`); `None` falls
    /// back to running the DDC itself.
    xlat: Option<(Vec<f32>, usize)>,
    /// Live load shedding: the legacy demod drops its residual-CFO grid
    /// while set (`set_shed_load`).
    lightened: AtomicBool,
}

/// One `process` call's finished bursts, released together once all are done.
struct Group {
    stamp: Stamp,
    parts: Vec<Option<Vec<WidebandBurst>>>,
    remaining: usize,
}

/// Frequency-translating decimating FIR (GNU Radio's freq_xlating_fir): the
/// same output as mixing `x` down by `f_off` and running the DDC's cascade,
/// computed only at the output instants. With n = (j + 1)·decim - 1,
///   y[j] = Σ_k h[k] x[n-k] e^{-iω(n-k)} = e^{-iωn} Σ_k (h[k] e^{iωk}) x[n-k],
/// so the mix moves into the taps (rotated once per burst) and one phase
/// correction per output; no pass over the burst at the input rate.
fn xlat_decimate(x: &[Complex<f32>], taps: &[f32], decim: usize, f_off: f64, fs: f64) -> Vec<Complex<f32>> {
    const W: usize = 8;
    let p = taps.len();
    let w = std::f64::consts::TAU * f_off / fs;
    // Rotated taps, reversed so tap i pairs with x[n - p + 1 + i], split
    // re/im and padded to a multiple of W (leading zeros).
    let padded = p.div_ceil(W) * W;
    let pad = padded - p;
    let mut hr = vec![0.0f32; padded];
    let mut hi = vec![0.0f32; padded];
    for k in 0..p {
        let (s, c) = (w * k as f64).sin_cos();
        let i = pad + (p - 1 - k);
        hr[i] = (taps[k] as f64 * c) as f32;
        hi[i] = (taps[k] as f64 * s) as f32;
    }
    let count = x.len() / decim;
    let mut out = Vec::with_capacity(count);
    // Output phase e^{-iωn} by recurrence (one complex multiply per output),
    // re-derived exactly every RESYNC outputs to bound the drift.
    const RESYNC: usize = 1024;
    let cis = |a: f64| {
        let (s, c) = (-a).rem_euclid(std::f64::consts::TAU).sin_cos();
        Complex::new(c, s)
    };
    let step = cis(w * decim as f64);
    let mut rot = Complex::new(1.0f64, 0.0);
    for j in 0..count {
        let n = (j + 1) * decim - 1;
        if j % RESYNC == 0 {
            rot = cis(w * n as f64);
        }
        let (mut ar, mut ai) = ([0.0f32; W], [0.0f32; W]);
        if n + 1 >= padded {
            let win = &x[n + 1 - padded..=n];
            for ((xs, rs), is) in win.chunks_exact(W).zip(hr.chunks_exact(W)).zip(hi.chunks_exact(W)) {
                for l in 0..W {
                    ar[l] += xs[l].re * rs[l] - xs[l].im * is[l];
                    ai[l] += xs[l].re * is[l] + xs[l].im * rs[l];
                }
            }
        } else {
            // Start of the burst: samples before x[0] are zero (as the
            // cascade's zeroed history).
            for i in 0..padded {
                let m = n as isize + 1 - padded as isize + i as isize;
                if m >= 0 {
                    let s = x[m as usize];
                    ar[i % W] += s.re * hr[i] - s.im * hi[i];
                    ai[i % W] += s.re * hi[i] + s.im * hr[i];
                }
            }
        }
        let acc = Complex::new(ar.iter().sum::<f32>(), ai.iter().sum::<f32>());
        out.push(acc * Complex::new(rot.re as f32, rot.im as f32));
        rot *= step;
    }
    out
}

/// Downmix one finished burst to the channel rate and demodulate.
/// Live load shedding is on: the legacy demod skips its residual-CFO grid.
fn coarse(cfg: &ExtractCfg) -> bool {
    cfg.lightened.load(Ordering::Relaxed)
}

fn extract(cfg: &ExtractCfg, samples: &[Complex<f32>], f_off: f64) -> Vec<WidebandBurst> {
        // Mix to baseband and decimate with a proper windowed-sinc DDC.
        // A boxcar-of-decim averager is a poor anti-alias filter: its sinc
        // sidelobes fold ~8 dB of wideband noise into the 250 kHz channel
        // (measured peak/mean 8.5 dB vs 16.6 dB through a real anti-alias
        // FIR on the same burst) — enough to push a marginal burst below
        // the demod's acquisition gate. The DDC's two-stage Blackman-Harris
        // FIR rejects the out-of-channel noise the same way the
        // single-channel decoder does.
        let chan = match &cfg.xlat {
            Some((taps, decim)) => xlat_decimate(samples, taps, *decim, f_off, cfg.input_rate),
            None => {
                let Ok(mut ddc) = Ddc::new(cfg.input_rate, CHANNEL_RATE, f_off, cfg.passband_hz) else {
                    return Vec::new();
                };
                let mut chan: Vec<Complex<f32>> = Vec::new();
                ddc.process(samples, &mut chan);
                chan
            }
        };
        // Two candidate demods, one per filter: the RRC matched filter rescues
        // weak bursts, the unfiltered path keeps clean strong ones the matched
        // filter would corrupt, and only the frame decode (BCH/CRC) can tell
        // which is right. The matched filter recovers most frames, so it runs
        // first over the whole burst; the unfiltered demod then retries only
        // the slots whose matched-filter frame failed validation (a narrow
        // search around each), or the whole burst if the matched filter found
        // no valid frame. One frame per slot is emitted, in time order.
        if cfg.mf_taps.is_empty() {
            return demod_channel(chan, f_off, None, coarse(cfg)).into_iter().map(|(_, b)| b).collect();
        }
        let mf = demod_channel(matched_filter(&chan, &cfg.mf_taps), f_off, None, coarse(cfg));
        let mf_valid: Vec<bool> = mf.iter().map(|(_, b)| crate::bits_valid(&b.bits)).collect();
        let failed: Vec<f64> = mf.iter().zip(&mf_valid).filter(|(_, &v)| !v).map(|((p, _), _)| *p).collect();
        if !mf.is_empty() && failed.is_empty() {
            return mf.into_iter().map(|(_, b)| b).collect();
        }
        // No valid matched-filter frame at all: its slots may be false locks,
        // so scan the whole burst unfiltered rather than only those slots.
        let plain = if failed.len() == mf.len() {
            demod_channel(chan, f_off, None, coarse(cfg))
        } else {
            demod_channel(chan, f_off, Some(&failed), coarse(cfg))
        };
        // Same frame from both filters: unique words within a few symbols.
        let same_slot = |a: f64, b: f64| (a - b).abs() < 4.0 * CHANNEL_RATE / crate::demod::SYMBOL_RATE;
        let mut keep: Vec<(f64, bool, WidebandBurst)> = Vec::new();
        for ((pos, b), ok) in mf.into_iter().zip(mf_valid) {
            keep.push((pos, ok, b));
        }
        for (pos, b) in plain {
            let ok = crate::bits_valid(&b.bits);
            match keep.iter().position(|(p, ..)| same_slot(*p, pos)) {
                // The matched filter's frame for this slot failed; take this one if it decodes.
                Some(i) if !keep[i].1 && ok => keep[i] = (pos, true, b),
                Some(_) => {}
                // A slot only the unfiltered demod found.
                None => keep.push((pos, ok, b)),
            }
        }
        keep.sort_by(|a, b| a.0.total_cmp(&b.0));
        keep.into_iter().map(|(_, _, b)| b).collect()
}

    /// Seed the per-burst noise floor and run the single-channel demodulator on
    /// one (optionally matched-filtered) channel segment; returns the first
    /// burst it recovers, offset back to the capture center.
fn demod_channel(mut chan: Vec<Complex<f32>>, f_off: f64, targets: Option<&[f64]>, coarse: bool) -> Vec<(f64, WidebandBurst)> {
        // Robust noise-floor estimate (20th percentile of channel power): the
        // segment is pre-roll + burst + post, so a low order statistic lands in
        // the noise regardless of burst length. Seeds the demod, whose own EMA
        // floor would not converge within this short isolated segment.
        let noise_floor = if chan.is_empty() {
            1.0
        } else {
            let mut powers: Vec<f32> = chan.iter().map(|s| s.norm_sqr()).collect();
            let k = powers.len() / 5;
            powers.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
            powers[k]
        };
        // Quiet tail so the demod's burst-end detection and lookahead complete.
        chan.extend(std::iter::repeat(Complex::new(0.0f32, 0.0)).take((CHANNEL_RATE * 0.15) as usize));
        let mut demod = IridiumDemod::new(CHANNEL_RATE);
        demod.seed_noise(noise_floor);
        if coarse {
            demod.set_coarse_cfo();
        }
        // gr-iridium-style: decode every frame in the already-detected burst
        // window (handle_multiple_frames_per_burst), no gate. `burst_start` is
        // the pre-roll length in channel samples. XNG_IRIDIUM_STREAMING=1 falls
        // back to the gated streaming demod.
        let bursts = if let Some(ts) = targets {
            demod.acquire_at(&chan, PRE_S * CHANNEL_RATE, ts)
        } else if std::env::var("XNG_IRIDIUM_STREAMING").is_ok() {
            demod.process(&chan)
        } else {
            demod.acquire_multi(&chan, PRE_S * CHANNEL_RATE)
        };
        bursts
            .into_iter()
            .map(|b| {
                (b.uw_pos, WidebandBurst { offset_hz: f_off + b.cfo_hz, bits: b.bits, alt_bits: None, soft: b.soft })
            })
            .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The direct form `matched_filter` replaced: every tap bounds-checked.
    fn naive(x: &[Complex<f32>], taps: &[f32]) -> Vec<Complex<f32>> {
        let half = (taps.len() / 2) as isize;
        (0..x.len() as isize)
            .map(|i| {
                let mut acc = Complex::new(0.0f32, 0.0);
                for (k, &tap) in taps.iter().enumerate() {
                    let idx = i + k as isize - half;
                    if idx >= 0 && (idx as usize) < x.len() {
                        acc += x[idx as usize] * tap;
                    }
                }
                acc
            })
            .collect()
    }

    #[test]
    fn matched_filter_matches_naive() {
        let taps = crate::modulate::rrc_taps(10.0, 51, 0.4);
        for len in [0usize, 1, 7, 25, 50, 51, 52, 77, 300] {
            let x: Vec<Complex<f32>> =
                (0..len).map(|i| Complex::new((i as f32 * 0.37).sin(), (i as f32 * 0.11).cos())).collect();
            let a: Vec<(u32, u32)> = matched_filter(&x, &taps).iter().map(|c| (c.re.to_bits(), c.im.to_bits())).collect();
            let b: Vec<(u32, u32)> = naive(&x, &taps).iter().map(|c| (c.re.to_bits(), c.im.to_bits())).collect();
            assert_eq!(a, b, "len {len}");
        }
    }
}
