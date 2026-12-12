//! Whole-capture burst extractor.
//!
//! Turns capture IQ into a list of bursts, each described by protocol-level
//! measurements only: when it started, how long it lasted, where it sat in
//! the capture, how wide it was, how strong, how flat its spectrum was and
//! whether it carries an OFDM cyclic prefix (and at which symbol length).
//! Nothing here looks at payload bits.
//!
//! Method: a Hann STFT with frames of about 50 µs (bins of about 20 kHz) and
//! 50 % overlap. Each frame is smoothed over four hops and three bins. A
//! pixel is occupied when the smoothed power is `threshold_db` above the
//! noise floor, or when a block of about 640 kHz is `coarse_threshold_db`
//! above it (which finds wide, weak OFDM that no single bin shows). Occupied
//! runs are linked across frames into bursts. The noise floor is the lower
//! quartile of the frame, followed down quickly and up slowly, so a burst
//! that fills the whole capture does not lift it.
//!
//! The first two milliseconds of every burst at least 1 MHz wide are also
//! correlated against themselves at the useful-symbol lengths OFDM systems
//! use (66.7 µs for the LTE-like 15 kHz spacing, 3.2 µs for 802.11, ...): the
//! cyclic prefix repeats the end of each symbol, so an OFDM signal
//! correlates at exactly that lag and nothing else does.
//!
//! [`BurstFeatures`] is the shared burst description: the RF fingerprinting
//! mode uses the same six leading fields with the same names and units.

use num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use serde::Serialize;
use std::sync::Arc;

/// Useful-symbol lengths tried for the cyclic-prefix test, seconds.
/// 15 / 30 / 60 kHz spacing (LTE-like, used by DJI OcuSync), 802.11a/g/n/ac
/// (312.5 kHz), 802.11ax (78.125 kHz) and 802.11 half-clocked (156.25 kHz).
pub const CP_SYMBOL_LENGTHS_S: [f64; 6] = [
    1.0 / 15_000.0,
    1.0 / 30_000.0,
    1.0 / 60_000.0,
    1.0 / 312_500.0,
    1.0 / 78_125.0,
    1.0 / 156_250.0,
];

/// One burst. Times are stream time (seconds since the first sample).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct BurstFeatures {
    /// Start of the burst, s.
    pub t_start_s: f64,
    /// Length of the burst, s.
    pub duration_s: f64,
    /// Centre of the occupied band relative to the capture centre, Hz.
    pub center_offset_hz: f64,
    /// Occupied bandwidth, Hz.
    pub bandwidth_hz: f64,
    /// Mean in-band power above the noise, dBFS.
    pub power_db: f32,
    /// In-band signal to noise ratio, dB.
    pub snr_db: f32,
    /// Spectral flatness of the occupied band (0..1; noise-like = near 1).
    pub flatness: f32,
    /// Share of the occupied band a single frame fills, subtracted from 1:
    /// near 0 for a signal that fills its band all the time, larger for one
    /// that sweeps through it (a LoRa chirp with long symbols).
    pub sweep: f32,
    /// Largest cyclic-prefix correlation over [`CP_SYMBOL_LENGTHS_S`]
    /// (0 when the burst was too narrow or too short to test).
    pub cp_corr: f32,
    /// The useful-symbol length that gave `cp_corr`, s (0 when untested).
    pub cp_lag_s: f64,
    /// The same correlation at a lag no OFDM system uses: what `cp_corr`
    /// reads on a signal without a cyclic prefix.
    pub cp_ref: f32,
    /// The burst touches the lower / upper edge of the capture, so its real
    /// bandwidth may be larger.
    pub clipped_low: bool,
    pub clipped_high: bool,
    /// The burst was cut at the maximum length and goes on.
    pub continues: bool,
}

/// Extractor settings.
#[derive(Debug, Clone, Copy)]
pub struct ExtractorConfig {
    /// Per-pixel threshold over the noise floor, dB.
    pub threshold_db: f32,
    /// Threshold for a block of about 640 kHz, dB.
    pub coarse_threshold_db: f32,
    /// Bursts shorter than this are dropped, s.
    pub min_duration_s: f64,
    /// Bursts narrower than this are dropped, Hz.
    pub min_bandwidth_hz: f64,
    /// A burst longer than this is cut and reported with `continues`, s.
    pub max_duration_s: f64,
    /// How much of a burst the cyclic-prefix test reads, s.
    pub cp_window_s: f64,
}

impl Default for ExtractorConfig {
    fn default() -> Self {
        Self {
            threshold_db: 6.0,
            coarse_threshold_db: 2.5,
            min_duration_s: 120e-6,
            min_bandwidth_hz: 50_000.0,
            max_duration_s: 0.1,
            cp_window_s: 2e-3,
        }
    }
}

/// Narrowest burst the cyclic-prefix test reads, Hz. Hopping LoRa control
/// links (812.5 kHz and below) stay under it; the narrowest OFDM control
/// channels (1.4 MHz) are above.
pub const CP_MIN_BANDWIDTH_HZ: f64 = 1_000_000.0;
/// Lower-quartile to mean ratio of the four-hop smoothed noise power.
const QUARTILE_TO_MEAN: f32 = 0.63;
/// Hops in the time smoother.
const SMOOTH_HOPS: usize = 4;
/// Hops without an occupied run before a burst is closed.
const GAP_HOPS: u64 = 3;
/// Bins this far under the strongest bin of a frame are a skirt unless they
/// stand out locally.
const SKIRT_DB: f32 = 25.0;
/// Width of the window on each side that the surroundings of a bin are read from.
const SKIRT_WINDOW_HZ: f64 = 1.5e6;
/// Gap between a bin and the windows its surroundings are read from.
const SKIRT_GUARD_HZ: f64 = 1.0e6;
/// A bin on a skirt counts when it is this far over the level beside it.
const SKIRT_CONTRAST_DB: f32 = 8.0;
/// Bursts across the capture centre weaker and narrower than this are dropped.
const DC_MIN_SNR_DB: f64 = 8.0;
const DC_MAX_BANDWIDTH_HZ: f64 = 1.0e6;
/// How fast the noise floor may rise, dB per second.
const FLOOR_RISE_DB_PER_S: f64 = 2.0;
/// Whole band occupied this long: the floor is re-read (a gain change).
const FLOOR_SNAP_S: f64 = 1.0;

struct Active {
    first_frame: u64,
    last_frame: u64,
    /// Envelope of every run, bins (inclusive).
    lo: usize,
    hi: usize,
    /// Sum of each frame's occupied width, bins.
    sum_width: f64,
    frames: u64,
    /// Smoothed power summed per bin over the burst's frames.
    psd: Vec<f32>,
    /// Sum of the noise floor over the burst's frames.
    floor_sum: f64,
    cp: Option<(f32, f64, f32)>,
    /// Absolute sample the burst (roughly) starts at.
    start_sample: u64,
}

/// Streaming burst extractor over a whole capture.
pub struct BurstExtractor {
    rate: f64,
    cfg: ExtractorConfig,
    n: usize,
    hop: usize,
    window: Vec<f32>,
    win_power: f32,
    fft: Arc<dyn Fft<f32>>,
    scratch: Vec<Complex<f32>>,
    /// Samples not yet consumed by a frame.
    pending: Vec<Complex<f32>>,
    /// Absolute index of `pending[0]`.
    pending_start: u64,
    frame: u64,
    /// Power of the last `SMOOTH_HOPS` frames and their running sum.
    history: Vec<Vec<f32>>,
    sum: Vec<f32>,
    smooth: Vec<f32>,
    mask: Vec<bool>,
    quant: Vec<f32>,
    coarse_bins: usize,
    floor: f32,
    /// Scratch: lowest level near each bin.
    env: Vec<f32>,
    cum: Vec<f64>,
    full_band_hops: u64,
    active: Vec<Active>,
    /// Ring of recent IQ for the cyclic-prefix test.
    ring: Vec<Complex<f32>>,
    ring_end: u64,
    out: Vec<BurstFeatures>,
    level_acc: f64,
    level_n: u64,
    level_dbfs: f32,
}

impl BurstExtractor {
    pub fn new(rate: f64) -> Result<Self, String> {
        Self::with_config(rate, ExtractorConfig::default())
    }

    pub fn with_config(rate: f64, cfg: ExtractorConfig) -> Result<Self, String> {
        if !(rate >= 250_000.0) {
            return Err(format!("drone link detection needs at least 250 kS/s, got {rate}"));
        }
        // Frames of about 50 µs: bins of about 20 kHz at any capture rate.
        let n = ((rate * 50e-6).round() as usize).next_power_of_two().clamp(16, 8192);
        let n = if (n as f64) / rate > 75e-6 { n / 2 } else { n };
        let hop = n / 2;
        let window: Vec<f32> = (0..n)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos())
            .collect();
        let win_power: f32 = window.iter().map(|w| w * w).sum();
        let fft = FftPlanner::new().plan_fft_forward(n);
        let bin_hz = rate / n as f64;
        let coarse_bins = ((640_000.0 / bin_hz).round() as usize).clamp(8, (n / 4).max(8));
        let ring_len = (rate * (cfg.cp_window_s + 2e-3)) as usize + 4 * n;
        Ok(Self {
            rate,
            cfg,
            n,
            hop,
            window,
            win_power,
            fft,
            scratch: vec![Complex::new(0.0, 0.0); n],
            pending: Vec::new(),
            pending_start: 0,
            frame: 0,
            history: vec![vec![0.0; n]; SMOOTH_HOPS],
            sum: vec![0.0; n],
            smooth: vec![0.0; n],
            mask: vec![false; n],
            quant: Vec::with_capacity(n),
            coarse_bins,
            floor: 0.0,
            env: Vec::new(),
            cum: Vec::new(),
            full_band_hops: 0,
            active: Vec::new(),
            ring: vec![Complex::new(0.0, 0.0); ring_len],
            ring_end: 0,
            out: Vec::new(),
            level_acc: 0.0,
            level_n: 0,
            level_dbfs: f32::NEG_INFINITY,
        })
    }

    /// Capture sample rate, Hz.
    pub fn rate(&self) -> f64 {
        self.rate
    }
    /// STFT bin width, Hz.
    pub fn bin_hz(&self) -> f64 {
        self.rate / self.n as f64
    }
    /// Time between frames, s.
    pub fn hop_s(&self) -> f64 {
        self.hop as f64 / self.rate
    }
    /// Stream time consumed so far, s.
    pub fn now_s(&self) -> f64 {
        (self.frame * self.hop as u64) as f64 / self.rate
    }
    /// Noise floor per bin, dBFS in one bin width.
    pub fn noise_floor_db(&self) -> f32 {
        10.0 * (self.floor / self.n as f32).max(1e-20).log10()
    }
    /// Mean capture power over the last second or so, dBFS.
    pub fn level_dbfs(&self) -> f32 {
        self.level_dbfs
    }

    /// Feed capture IQ; returns the bursts that ended in it.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<BurstFeatures> {
        self.pending.extend_from_slice(input);
        let mut at = 0;
        while self.pending.len() - at >= self.n {
            self.push_ring(at, self.hop);
            self.frame_at(at);
            at += self.hop;
        }
        self.pending.drain(..at);
        self.pending_start += at as u64;
        std::mem::take(&mut self.out)
    }

    /// Close every open burst at end of stream.
    pub fn finish(&mut self) -> Vec<BurstFeatures> {
        let open = std::mem::take(&mut self.active);
        for a in open {
            self.close(a, false);
        }
        std::mem::take(&mut self.out)
    }

    fn push_ring(&mut self, at: usize, len: usize) {
        let r = self.ring.len();
        let src = &self.pending[at..at + len];
        let idx = ((self.pending_start + at as u64) % r as u64) as usize;
        let head = len.min(r - idx);
        self.ring[idx..idx + head].copy_from_slice(&src[..head]);
        self.ring[..len - head].copy_from_slice(&src[head..]);
        self.ring_end = self.pending_start + (at + len) as u64;
    }

    fn frame_at(&mut self, at: usize) {
        let n = self.n;
        let half = n / 2;
        let mut pw = 0.0f64;
        for i in 0..n {
            let s = self.pending[at + i];
            self.scratch[i] = s * self.window[i];
            if i < self.hop {
                pw += (s.re * s.re + s.im * s.im) as f64;
            }
        }
        self.level_acc += pw;
        self.level_n += self.hop as u64;
        if self.level_n as f64 >= self.rate {
            self.level_dbfs = (10.0 * (self.level_acc / self.level_n as f64).max(1e-20).log10()) as f32;
            self.level_acc = 0.0;
            self.level_n = 0;
        } else if !self.level_dbfs.is_finite() && self.level_n as f64 >= self.rate * 0.05 {
            self.level_dbfs = (10.0 * (self.level_acc / self.level_n as f64).max(1e-20).log10()) as f32;
        }
        self.fft.process(&mut self.scratch);
        // Frequency order (negative to positive), running four-hop sum.
        let slot = (self.frame as usize) % SMOOTH_HOPS;
        let inv = 1.0 / self.win_power;
        for k in 0..n {
            let c = self.scratch[(k + half) % n];
            let p = (c.re * c.re + c.im * c.im) * inv;
            self.sum[k] += p - self.history[slot][k];
            self.history[slot][k] = p;
        }
        let filled = ((self.frame + 1) as usize).min(SMOOTH_HOPS) as f32;
        // Time-smoothed frame, with the DC bins bridged by their
        // neighbours (receiver LO leakage).
        let dc = half;
        let inv_filled = 1.0 / filled;
        self.quant.clear();
        self.quant.extend(self.sum.iter().map(|s| s.max(0.0) * inv_filled));
        let bridge = 0.5 * (self.quant[dc - 2] + self.quant[dc + 2]);
        self.quant[dc - 1..=dc + 1].iter_mut().for_each(|v| *v = bridge);
        self.smooth[0] = 0.5 * (self.quant[0] + self.quant[1]);
        self.smooth[n - 1] = 0.5 * (self.quant[n - 2] + self.quant[n - 1]);
        for k in 1..n - 1 {
            self.smooth[k] = (self.quant[k - 1] + self.quant[k] + self.quant[k + 1]) * (1.0 / 3.0);
        }
        // Noise floor: lower quartile of the time-smoothed frame, read
        // every fourth hop (once per independent smoothing window).
        if self.frame % SMOOTH_HOPS as u64 == SMOOTH_HOPS as u64 - 1 || self.floor <= 0.0 {
            let q = n / 4;
            self.quant.select_nth_unstable_by(q, |a, b| a.total_cmp(b));
            let est = self.quant[q] / QUARTILE_TO_MEAN;
            let step_s = SMOOTH_HOPS as f64 * self.hop as f64 / self.rate;
            if self.frame < 2 * SMOOTH_HOPS as u64 || self.floor <= 0.0 {
                self.floor = est;
            } else if est < self.floor {
                self.floor += 0.3 * (est - self.floor);
            } else {
                self.floor *= 10f64.powf(FLOOR_RISE_DB_PER_S * step_s / 10.0) as f32;
                self.floor = self.floor.min(est);
            }
        }
        if self.frame >= SMOOTH_HOPS as u64 - 1 {
            self.detect();
        }
        self.frame += 1;
    }

    fn detect(&mut self) {
        let n = self.n;
        let fine = self.floor * 10f32.powf(self.cfg.threshold_db / 10.0);
        let coarse = self.floor * 10f32.powf(self.cfg.coarse_threshold_db / 10.0);
        let mut occupied = 0usize;
        for k in 0..n {
            self.mask[k] = self.smooth[k] > fine;
        }
        let c = self.coarse_bins;
        let mut k = 0;
        while k + c <= n {
            let m: f32 = self.smooth[k..k + c].iter().sum::<f32>() / c as f32;
            if m > coarse {
                self.mask[k..k + c].iter_mut().for_each(|b| *b = true);
            }
            k += c;
        }
        // A strong transmitter lifts its own skirts (spectral regrowth, the
        // window's sidelobes) far over the noise floor. Bins more than
        // `SKIRT_DB` under the frame's strongest bin count only where they
        // stand out of their surroundings, so a skirt is not read as part
        // of the signal while a hop that lands on it still is.
        let peak = self.smooth.iter().copied().fold(0.0f32, f32::max);
        let skirt = peak * 10f32.powf(-SKIRT_DB / 10.0);
        if skirt > fine {
            let w = ((SKIRT_WINDOW_HZ / self.bin_hz()) as usize).max(4);
            let stand_out = 10f32.powf(SKIRT_CONTRAST_DB / 10.0);
            self.env.clear();
            self.env.resize(n, 0.0);
            // Mean level of a window on each side, a guard away; the lower
            // of the two is what the skirt is at this bin.
            let g = ((SKIRT_GUARD_HZ / self.bin_hz()) as usize).max(2);
            self.cum.clear();
            self.cum.push(0.0f64);
            for k in 0..n {
                let last = self.cum[k];
                self.cum.push(last + self.smooth[k] as f64);
            }
            for k in 0..n {
                let left = if k >= g + w { Some((self.cum[k - g] - self.cum[k - g - w]) / w as f64) } else { None };
                let right = if k + g + w < n { Some((self.cum[k + g + w + 1] - self.cum[k + g + 1]) / w as f64) } else { None };
                self.env[k] = match (left, right) {
                    (Some(l), Some(r)) => l.min(r),
                    (Some(v), None) | (None, Some(v)) => v,
                    (None, None) => 0.0,
                } as f32;
            }
            for k in 0..n {
                if self.mask[k] && self.smooth[k] < skirt && self.smooth[k] < self.env[k].max(self.floor) * stand_out {
                    self.mask[k] = false;
                }
            }
        }
        // Runs of occupied bins, bridging gaps of up to two bins.
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut k = 0;
        while k < n {
            if !self.mask[k] {
                k += 1;
                continue;
            }
            let lo = k;
            let mut hi = k;
            let mut j = k + 1;
            while j < n && j <= hi + 3 {
                if self.mask[j] {
                    hi = j;
                }
                j += 1;
            }
            occupied += hi - lo + 1;
            if hi > lo {
                runs.push((lo, hi));
            }
            k = hi + 1;
        }
        // A whole band that stays occupied is a gain change, not a burst.
        if occupied * 10 >= n * 9 {
            self.full_band_hops += 1;
            if self.full_band_hops as f64 * self.hop_s() > FLOOR_SNAP_S {
                self.quant.clear();
                self.quant.extend(self.sum.iter().map(|s| s.max(0.0) / SMOOTH_HOPS as f32));
                let q = n / 4;
                self.quant.select_nth_unstable_by(q, |a, b| a.total_cmp(b));
                self.floor = self.quant[q] / QUARTILE_TO_MEAN;
                self.full_band_hops = 0;
            }
        } else {
            self.full_band_hops = 0;
        }

        let slack = ((60_000.0 / self.bin_hz()).ceil() as usize).max(2);
        let frame = self.frame;
        for (lo, hi) in runs {
            // Every open burst this run touches; several are merged.
            let mut hit: Option<usize> = None;
            let mut i = 0;
            while i < self.active.len() {
                let a = &self.active[i];
                let touches = lo <= a.hi + slack && hi + slack >= a.lo;
                if touches {
                    match hit {
                        None => {
                            hit = Some(i);
                            i += 1;
                        }
                        Some(h) => {
                            let other = self.active.remove(i);
                            let a = &mut self.active[h];
                            if other.first_frame < a.first_frame {
                                a.first_frame = other.first_frame;
                                a.start_sample = other.start_sample;
                            }
                            a.lo = a.lo.min(other.lo);
                            a.hi = a.hi.max(other.hi);
                            for (p, q) in a.psd.iter_mut().zip(&other.psd) {
                                *p += q;
                            }
                            if a.cp.is_none() {
                                a.cp = other.cp;
                            }
                            if other.frames > a.frames {
                                a.frames = other.frames;
                                a.floor_sum = other.floor_sum;
                            }
                            a.sum_width += other.sum_width;
                        }
                    }
                } else {
                    i += 1;
                }
            }
            let idx = match hit {
                Some(h) => h,
                None => {
                    // A strong burst trips the detector on the first frame
                    // that reaches it, a weak one a hop or two later.
                    let start = frame * self.hop as u64 + (self.hop / 2) as u64;
                    self.active.push(Active {
                        first_frame: frame,
                        last_frame: frame,
                        lo,
                        hi,
                        sum_width: 0.0,
                        frames: 0,
                        psd: vec![0.0; n],
                        floor_sum: 0.0,
                        cp: None,
                        start_sample: start,
                    });
                    self.active.len() - 1
                }
            };
            let floor = self.floor;
            let a = &mut self.active[idx];
            a.sum_width += (hi - lo + 1) as f64;
            if a.last_frame != frame || a.frames == 0 {
                a.frames += 1;
                a.floor_sum += floor as f64;
            }
            a.last_frame = frame;
            a.lo = a.lo.min(lo);
            a.hi = a.hi.max(hi);
            for k in lo..=hi {
                a.psd[k] += self.smooth[k];
            }
        }
        // Close what went quiet, cut what runs too long, test what is ripe.
        let max_frames = (self.cfg.max_duration_s / self.hop_s()) as u64;
        let cp_frames = (self.cfg.cp_window_s / self.hop_s()) as u64 + SMOOTH_HOPS as u64;
        let mut i = 0;
        while i < self.active.len() {
            let a = &self.active[i];
            if frame - a.last_frame > GAP_HOPS {
                let a = self.active.remove(i);
                self.close(a, false);
            } else if frame - a.first_frame >= max_frames {
                let a = self.active.remove(i);
                self.close(a, true);
            } else {
                if a.cp.is_none() && frame - a.first_frame >= cp_frames {
                    let cp = self.cyclic_prefix(a, self.cfg.cp_window_s);
                    self.active[i].cp = Some(cp);
                }
                i += 1;
            }
        }
    }

    fn close(&mut self, mut a: Active, continues: bool) {
        let hop_s = self.hop_s();
        // The four-hop smoother and the frame length stretch a burst by
        // about four hops.
        let span = (a.last_frame - a.first_frame + 1) as f64;
        let duration = (span - 4.0).max(0.5) * hop_s;
        if a.frames == 0 || duration < self.cfg.min_duration_s {
            return;
        }
        let bin = self.bin_hz();
        let n = self.n;
        // Band edges: the outermost bins whose mean power over the burst
        // is within 5 dB of the burst's own mean level, so the width read
        // does not grow with the signal's strength.
        let frames = a.frames as f32;
        let floor = (a.floor_sum / a.frames as f64) as f32;
        let level: f32 = a.psd[a.lo..=a.hi].iter().map(|p| p / frames - floor).sum::<f32>()
            / (a.hi - a.lo + 1) as f32;
        let edge = floor + 0.3 * level.max(0.0);
        let mut lo = a.lo;
        let mut hi = a.hi;
        while lo < hi && a.psd[lo] / frames < edge {
            lo += 1;
        }
        while hi > lo && a.psd[hi] / frames < edge {
            hi -= 1;
        }
        // The three-bin smoother widens each edge by about one bin.
        let width_bins = ((hi - lo + 1) as f64 - 1.0).max(1.0);
        let bandwidth = width_bins * bin;
        if bandwidth < self.cfg.min_bandwidth_hz {
            return;
        }
        let center = ((lo + hi) as f64 / 2.0 - (n / 2) as f64) * bin;
        let mut sig = 0.0f64;
        let mut geo = 0.0f64;
        let mut ari = 0.0f64;
        let mut cnt = 0usize;
        let inner = (hi - lo + 1) / 10;
        for k in lo..=hi {
            let p = (a.psd[k] / frames - floor).max(floor * 0.01);
            sig += p as f64;
            if k >= lo + inner && k + inner <= hi {
                geo += (p as f64).ln();
                ari += p as f64;
                cnt += 1;
            }
        }
        let bins = (hi - lo + 1) as f64;
        let noise = floor as f64 * bins;
        let snr = 10.0 * (sig / noise).max(1e-6).log10();
        let power = 10.0 * (sig / n as f64).max(1e-20).log10();
        // A weak, narrow burst that sits on the centre of the capture is the
        // receiver's own DC offset and LO leakage.
        let dc = n / 2;
        if lo <= dc + 2 && hi + 2 >= dc && snr < DC_MIN_SNR_DB && bandwidth < DC_MAX_BANDWIDTH_HZ {
            return;
        }
        let flatness = if cnt > 0 && ari > 0.0 {
            ((geo / cnt as f64).exp() / (ari / cnt as f64)) as f32
        } else {
            0.0
        };
        let sweep = (1.0 - (a.sum_width / a.frames as f64) / (a.hi - a.lo + 1) as f64).clamp(0.0, 1.0) as f32;
        a.lo = lo;
        a.hi = hi;
        let cp = match a.cp {
            Some(cp) => cp,
            None => self.cyclic_prefix(&a, duration.min(self.cfg.cp_window_s)),
        };
        let edge_bins = (n / 64).max(2);
        self.out.push(BurstFeatures {
            t_start_s: a.start_sample as f64 / self.rate,
            duration_s: duration,
            center_offset_hz: center,
            bandwidth_hz: bandwidth,
            power_db: power as f32,
            snr_db: snr as f32,
            flatness,
            sweep,
            cp_corr: cp.0,
            cp_lag_s: cp.1,
            cp_ref: cp.2,
            clipped_low: lo <= edge_bins,
            clipped_high: hi + edge_bins >= n - 1,
            continues,
        });
    }

    /// Cyclic-prefix correlation of the first `window_s` of a burst:
    /// (largest correlation, its useful-symbol length, reference lag).
    fn cyclic_prefix(&self, a: &Active, window_s: f64) -> (f32, f64, f32) {
        let bin = self.bin_hz();
        let bw = ((a.hi - a.lo + 1) as f64 * bin).min(self.rate);
        if bw < CP_MIN_BANDWIDTH_HZ {
            return (0.0, 0.0, 0.0);
        }
        let r = self.ring.len() as u64;
        let start = a.start_sample + (self.n as u64) / 2;
        let mut len = (window_s * self.rate) as u64;
        if start + len > self.ring_end {
            len = self.ring_end.saturating_sub(start);
        }
        if self.ring_end.saturating_sub(start) > r || len < 64 {
            return (0.0, 0.0, 0.0);
        }
        // Mix the burst to zero, average over about one inverse bandwidth
        // (a crude filter that keeps most of the noise out) and keep two
        // samples of each average.
        let fc = ((a.lo + a.hi) as f64 / 2.0 - (self.n / 2) as f64) * bin;
        let w = ((self.rate / (1.3 * bw)).floor() as usize).max(1);
        let dec = (w / 2).max(1);
        let rate = self.rate / dec as f64;
        let step = -2.0 * std::f64::consts::PI * fc / self.rate;
        let rot = Complex::new(step.cos() as f32, step.sin() as f32);
        let mut ph = Complex::new(1.0f32, 0.0);
        let mut x: Vec<Complex<f32>> = Vec::with_capacity(len as usize / dec + 1);
        let mut acc = Complex::new(0.0f32, 0.0);
        let mut hold: Vec<Complex<f32>> = Vec::with_capacity(w);
        let mut idx = (start % r) as usize;
        for i in 0..len as usize {
            let m = self.ring[idx] * ph;
            idx += 1;
            if idx == r as usize {
                idx = 0;
            }
            ph *= rot;
            if i % 1024 == 1023 {
                ph /= ph.norm();
            }
            if w == 1 {
                x.push(m);
                continue;
            }
            acc += m;
            if hold.len() == w {
                let j = i % w;
                acc -= hold[j];
                hold[j] = m;
            } else {
                hold.push(m);
            }
            if i % dec == dec - 1 {
                x.push(acc);
            }
        }
        let corr = |lag_s: f64| -> f32 {
            let l = (lag_s * rate).round() as usize;
            if l < 5 || l * 3 > x.len() {
                return 0.0;
            }
            let mut c = Complex::new(0.0f64, 0.0);
            let mut p0 = 0.0f64;
            let mut p1 = 0.0f64;
            for (u, v) in x.iter().zip(&x[l..]) {
                c += Complex::new((u.re * v.re + u.im * v.im) as f64, (u.im * v.re - u.re * v.im) as f64);
                p0 += (u.re * u.re + u.im * u.im) as f64;
                p1 += (v.re * v.re + v.im * v.im) as f64;
            }
            let d = (p0 * p1).sqrt();
            if d > 0.0 {
                (c.norm() / d) as f32
            } else {
                0.0
            }
        };
        let mut best = (0.0f32, 0.0f64);
        for &t in CP_SYMBOL_LENGTHS_S.iter() {
            // The lag must be many inverse bandwidths, or any band-limited
            // signal correlates with itself.
            if bw * t < 16.0 {
                continue;
            }
            let c = corr(t);
            if c > best.0 {
                best = (c, t);
            }
        }
        if best.1 == 0.0 {
            return (0.0, 0.0, 0.0);
        }
        let reference = corr(best.1 * 0.61).max(corr(best.1 * 1.37));
        (best.0, best.1, reference)
    }
}
