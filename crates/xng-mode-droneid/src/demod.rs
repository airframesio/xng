//! Burst search and demodulation at the native 15.36 MS/s rate.
//!
//! Search is a matched filter for the first Zadoff-Chu symbol, run as an
//! FFT cross-correlation over every sample and normalized by the energy
//! under it, so a burst is found by its shape rather than by rising above
//! the noise. Each hit is then synchronized (cyclic-prefix and carrier
//! search for the frequency offset, channel phase slope for timing),
//! equalized from the two Zadoff-Chu symbols and turned into soft bits.

use crate::gold::{gold_sequence, DRONEID_C_INIT};
use crate::ofdm::*;
use crate::turbo::E;
use rustfft::{Fft, FftPlanner};
use std::f32::consts::PI;
use std::sync::Arc;

/// Samples the FFT window is advanced into the cyclic prefix.
const ADVANCE: isize = 16;
/// Correlation block length and how far the search moves per block.
const CORR_LEN: usize = 16384;
pub(crate) const HOP: usize = 8192;
/// Samples needed before a Zadoff-Chu hit (back to the first data symbol's
/// prefix) and after it (to the end of the last symbol), with margin.
pub(crate) const PRE: usize = 2 * SYMBOL_LEN + CP_LONG + 64;
pub(crate) const POST: usize = 5 * SYMBOL_LEN + 8 + FFT_SIZE + 64;
/// Samples a search block must hold.
pub(crate) const BLOCK: usize = PRE + HOP + POST;
/// Normalized matched-filter level (0..1) that counts as a hit. Noise
/// alone averages 1/1024.
const DETECT_THRESHOLD: f32 = 0.03;
/// Carrier offsets searched, in whole carriers either side.
const MAX_CARRIER_SHIFT: i32 = 6;

/// A demodulated burst, before channel decoding.
pub struct SoftBurst {
    /// Soft bits, descrambled; positive means 0.
    pub llr: Vec<f32>,
    /// The last symbol's soft bits read for a short final prefix.
    pub alt_last: Vec<f32>,
    /// Index of the first Zadoff-Chu symbol's body in the searched block.
    pub zc_index: usize,
    pub snr_db: f32,
    /// Carrier frequency offset of the burst, Hz.
    pub cfo_hz: f32,
    /// Mean power of the burst's samples (linear, full scale = 1).
    pub power: f32,
    /// Agreement of the two Zadoff-Chu channel estimates, 0..1.
    pub coherence: f32,
    /// Matched-filter level of the hit, 0..1.
    pub metric: f32,
}

pub struct BurstDemod {
    fft: Arc<dyn Fft<f32>>,
    corr_fwd: Arc<dyn Fft<f32>>,
    corr_inv: Arc<dyn Fft<f32>>,
    /// Conjugate spectrum of the first Zadoff-Chu symbol, for correlation.
    template: Vec<C32>,
    template_energy: f32,
    zc1: Vec<C32>,
    zc2: Vec<C32>,
    scrambler: Vec<u8>,
}

impl Default for BurstDemod {
    fn default() -> Self {
        Self::new()
    }
}

fn wrap(a: f32) -> f32 {
    (a + PI).rem_euclid(2.0 * PI) - PI
}

impl BurstDemod {
    pub fn new() -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_SIZE);
        let corr_fwd = planner.plan_fft_forward(CORR_LEN);
        let corr_inv = planner.plan_fft_inverse(CORR_LEN);
        let zc1 = zc_carriers(ZC1_ROOT);
        let zc2 = zc_carriers(ZC2_ROOT);
        // Time-domain first Zadoff-Chu symbol.
        let mut t = vec![C32::new(0.0, 0.0); FFT_SIZE];
        for (i, v) in zc1.iter().enumerate() {
            t[carrier_bin(i, 0)] = *v;
        }
        planner.plan_fft_inverse(FFT_SIZE).process(&mut t);
        let template_energy: f32 = t.iter().map(|v| v.norm_sqr()).sum();
        let mut template = vec![C32::new(0.0, 0.0); CORR_LEN];
        template[..FFT_SIZE].copy_from_slice(&t);
        corr_fwd.process(&mut template);
        for v in template.iter_mut() {
            *v = v.conj();
        }
        Self {
            fft,
            corr_fwd,
            corr_inv,
            template,
            template_energy,
            zc1,
            zc2,
            scrambler: gold_sequence(DRONEID_C_INIT, E),
        }
    }

    /// Search `block` (at least [`BLOCK`] samples) for bursts whose first
    /// Zadoff-Chu symbol starts in `[PRE, PRE + HOP)`, and demodulate each.
    pub fn search(&self, block: &[C32]) -> Vec<SoftBurst> {
        assert!(block.len() >= BLOCK);
        let mut work: Vec<C32> = block[..CORR_LEN].to_vec();
        self.corr_fwd.process(&mut work);
        for (w, t) in work.iter_mut().zip(&self.template) {
            *w *= *t;
        }
        self.corr_inv.process(&mut work);
        // Energy under the template at each lag, from a running sum.
        let mut energy: f64 = block[PRE..PRE + FFT_SIZE]
            .iter()
            .map(|v| v.norm_sqr() as f64)
            .sum();
        let norm = 1.0 / (CORR_LEN as f32 * CORR_LEN as f32 * self.template_energy);
        let mut metric = vec![0f32; HOP];
        for (j, m) in metric.iter_mut().enumerate() {
            let lag = PRE + j;
            if energy > 1e-20 {
                *m = work[lag].norm_sqr() * norm / energy as f32;
            }
            energy += block[lag + FFT_SIZE].norm_sqr() as f64 - block[lag].norm_sqr() as f64;
            if energy < 0.0 {
                energy = 0.0;
            }
        }
        let mut out = Vec::new();
        // Strongest hits first; each claims its own burst length.
        for _ in 0..4 {
            let (best, &level) = metric
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .expect("metric is not empty");
            if level < DETECT_THRESHOLD {
                break;
            }
            let lo = best.saturating_sub(2 * SYMBOL_LEN);
            let hi = (best + 2 * SYMBOL_LEN).min(HOP);
            metric[lo..hi].fill(0.0);
            if let Some(mut b) = self.demod(block, PRE + best) {
                b.metric = level;
                out.push(b);
            }
        }
        out.sort_by_key(|b| b.zc_index);
        out
    }

    /// Occupied carriers of the symbol whose FFT window starts at `start`,
    /// after removing a frequency offset of `cfo` cycles per sample (phase
    /// referenced to `origin`) and `shift` whole carriers.
    fn symbol(
        &self,
        block: &[C32],
        start: isize,
        origin: isize,
        cfo: f64,
        shift: i32,
    ) -> Option<Vec<C32>> {
        if start < 0 || start as usize + FFT_SIZE > block.len() {
            return None;
        }
        let s = start as usize;
        let step = -2.0 * std::f64::consts::PI * cfo;
        let mut buf: Vec<C32> = block[s..s + FFT_SIZE]
            .iter()
            .enumerate()
            .map(|(n, v)| {
                let ph = step * (start - origin + n as isize) as f64;
                v * C32::new(ph.cos() as f32, ph.sin() as f32)
            })
            .collect();
        self.fft.process(&mut buf);
        Some((0..CARRIERS).map(|i| buf[carrier_bin(i, shift)]).collect())
    }

    /// Demodulate the burst whose first Zadoff-Chu body starts at `zc`.
    pub fn demod(&self, block: &[C32], zc: usize) -> Option<SoftBurst> {
        let mut zc = zc as isize;
        if zc < PRE as isize - 64 || zc as usize + POST - 64 > block.len() {
            return None;
        }
        // Fractional carrier offset from the cyclic prefixes of the seven
        // short-prefix symbols.
        let mut acc = num_complex::Complex::<f64>::new(0.0, 0.0);
        for s in 1..8 {
            let body = (zc + body_offset(s)) as usize;
            for n in (body - CP_SHORT + 8)..(body - 4) {
                let p = block[n].conj() * block[n + FFT_SIZE];
                acc += num_complex::Complex::new(p.re as f64, p.im as f64);
            }
        }
        let frac = acc.arg() / (2.0 * std::f64::consts::PI * FFT_SIZE as f64);

        // Whole-carrier offset. A shifted Zadoff-Chu sequence looks like the
        // same sequence delayed, so one sync symbol cannot tell an offset
        // from a timing error; the two symbols have different roots, and
        // only at the true offset do their channel estimates agree.
        let mut shift = 0;
        let mut best = -1.0f32;
        let y = |sh: i32, zc: isize| self.symbol(block, zc - ADVANCE, zc, frac, sh);
        let zc2_at = body_offset(ZC2_SYMBOL) - ADVANCE;
        for sh in -MAX_CARRIER_SHIFT..=MAX_CARRIER_SHIFT {
            let a = y(sh, zc)?;
            let b = self.symbol(block, zc + zc2_at, zc, frac, sh)?;
            let m: C32 = (0..CARRIERS)
                .map(|i| (b[i] * self.zc2[i].conj()) * (a[i] * self.zc1[i].conj()).conj())
                .sum();
            if m.norm() > best {
                best = m.norm();
                shift = sh;
            }
        }
        // Timing from the phase slope of the channel; re-center if the
        // matched filter landed off (a frequency offset skews its peak).
        for _ in 0..2 {
            let h: Vec<C32> = y(shift, zc)?
                .iter()
                .zip(&self.zc1)
                .map(|(a, z)| a * z.conj())
                .collect();
            let slope = phase_slope(&h);
            let early = -slope * FFT_SIZE as f32 / (2.0 * PI);
            let err = (early - ADVANCE as f32).round() as isize;
            if err == 0 {
                break;
            }
            zc += err.clamp(-48, 48);
            if zc < PRE as isize - 64 || zc as usize + POST - 64 > block.len() {
                return None;
            }
        }
        // From here the whole offset is taken out in the time domain, so
        // the phase between symbols is right for any carrier shift.
        let cfo = frac + shift as f64 / FFT_SIZE as f64;
        let sym = |s: usize, extra: isize| {
            self.symbol(block, zc + body_offset(s) - ADVANCE + extra, zc, cfo, 0)
        };

        let h1: Vec<C32> = sym(ZC1_SYMBOL, 0)?
            .iter()
            .zip(&self.zc1)
            .map(|(a, z)| a * z.conj())
            .collect();
        let h2: Vec<C32> = sym(ZC2_SYMBOL, 0)?
            .iter()
            .zip(&self.zc2)
            .map(|(a, z)| a * z.conj())
            .collect();
        let (s1, n1) = smooth(&h1);
        let (s2, n2) = smooth(&h2);
        let cross: C32 = s2.iter().zip(&s1).map(|(b, a)| b * a.conj()).sum();
        let p1: f32 = s1.iter().map(|v| v.norm_sqr()).sum();
        let p2: f32 = s2.iter().map(|v| v.norm_sqr()).sum();
        if p1 <= 0.0 || p2 <= 0.0 {
            return None;
        }
        let coherence = cross.norm() / (p1 * p2).sqrt();
        if coherence < 0.3 {
            return None;
        }
        // Phase advance per symbol, and the channel midway between the two.
        let step = cross.arg() / 2.0;
        let back = C32::from_polar(1.0, step);
        let fwd = back.conj();
        let mid: Vec<C32> = s1
            .iter()
            .zip(&s2)
            .map(|(a, b)| (a * back + b * fwd) * 0.5)
            .collect();
        let noise = (0.5 * (n1 + n2)).max(1e-12);
        let signal: f32 = mid.iter().map(|v| v.norm_sqr()).sum::<f32>() / CARRIERS as f32;
        let snr_db = 10.0 * (signal / noise).max(1e-6).log10();

        let mut llr = Vec::with_capacity(E);
        let mut alt_last: Vec<f32> = Vec::new();
        let gain = 2.0 * std::f32::consts::SQRT_2 / noise;
        for &s in DATA_SYMBOLS.iter() {
            let rot = C32::from_polar(1.0, step * (s as f32 - 4.0));
            let equalize = |extra: isize, slope_samples: f32| -> Option<(Vec<C32>, f32)> {
                let y = sym(s, extra)?;
                let mut z: Vec<C32> = Vec::with_capacity(CARRIERS);
                let mut fourth = C32::new(0.0, 0.0);
                let mut mag = 0f32;
                for (i, v) in y.iter().enumerate() {
                    // A window moved by `slope_samples` tilts the phase.
                    let tilt =
                        2.0 * PI * slope_samples * carrier_number(i) as f32 / FFT_SIZE as f32;
                    let e = v * (mid[i] * rot).conj() * C32::from_polar(1.0, tilt);
                    let sq = e * e;
                    fourth += sq * sq;
                    mag += e.norm_sqr() * e.norm_sqr();
                    z.push(e);
                }
                // Residual common phase from the fourth power (QPSK points
                // sit at odd multiples of 45°), applied only when clear:
                // in noise the estimate would do more harm than good.
                let quality = if mag > 0.0 { fourth.norm() / mag } else { 0.0 };
                if quality > 0.3 {
                    let theta = wrap(fourth.arg() - PI) / 4.0;
                    let c = C32::from_polar(1.0, -theta);
                    for v in z.iter_mut() {
                        *v *= c;
                    }
                }
                Some((z, quality))
            };
            let (z, _) = equalize(0, 0.0)?;
            let push = |z: &[C32], out: &mut Vec<f32>| {
                for v in z {
                    out.push((v.re * gain).clamp(-60.0, 60.0));
                    out.push((v.im * gain).clamp(-60.0, 60.0));
                }
            };
            push(&z, &mut llr);
            if s == SYMBOLS - 1 {
                // The last prefix is long on some airframes and short on
                // others: also demodulate the body 8 samples earlier, for
                // the decoder to try if the first reading fails.
                let d = (CP_LONG - CP_SHORT) as isize;
                if let Some((z2, _)) = equalize(-d, -(d as f32)) {
                    push(&z2, &mut alt_last);
                }
            }
        }
        let descramble = |l: &mut [f32], scr: &[u8]| {
            for (l, &s) in l.iter_mut().zip(scr) {
                if s == 1 {
                    *l = -*l;
                }
            }
        };
        descramble(&mut llr, &self.scrambler);
        let tail = E - alt_last.len();
        descramble(&mut alt_last, &self.scrambler[tail..]);
        let a = (zc - PRE as isize + 64).max(0) as usize;
        let b = (zc as usize + POST - 64).min(block.len());
        let power = block[a..b].iter().map(|v| v.norm_sqr()).sum::<f32>() / (b - a) as f32;
        Some(SoftBurst {
            llr,
            alt_last,
            zc_index: zc as usize,
            snr_db,
            cfo_hz: (cfo * SAMPLE_RATE) as f32,
            power,
            coherence,
            metric: 0.0,
        })
    }
}

/// Carrier spacing used to measure the phase slope: wide enough to
/// average the noise down, narrow enough for ±64 samples of timing.
const SLOPE_LAG: usize = 8;

/// Sum of products of carriers `lag` apart: its angle is `lag` times the
/// phase slope per carrier. (The carrier numbering skips DC, so pairs that
/// straddle it are one carrier further apart; they are left out.)
fn diff_sum_lag(h: &[C32], lag: usize) -> C32 {
    let half = CARRIERS / 2;
    (0..CARRIERS - lag)
        .filter(|&i| i + lag < half || i >= half)
        .map(|i| h[i + lag] * h[i].conj())
        .sum()
}

/// Phase slope per carrier, radians.
fn phase_slope(h: &[C32]) -> f32 {
    diff_sum_lag(h, SLOPE_LAG).arg() / SLOPE_LAG as f32
}

/// Smooth a raw channel estimate across carriers (after taking out its
/// linear phase) and estimate the noise from what the smoothing removed.
fn smooth(h: &[C32]) -> (Vec<C32>, f32) {
    const HALF_WIN: usize = 4;
    let slope = phase_slope(h);
    let flat: Vec<C32> = h
        .iter()
        .enumerate()
        .map(|(i, v)| v * C32::from_polar(1.0, -slope * carrier_number(i) as f32))
        .collect();
    let mut out = Vec::with_capacity(CARRIERS);
    let mut noise = 0f32;
    for i in 0..CARRIERS {
        let lo = i.saturating_sub(HALF_WIN);
        let hi = (i + HALF_WIN + 1).min(CARRIERS);
        let n = (hi - lo) as f32;
        let mean: C32 = flat[lo..hi].iter().sum::<C32>() / n;
        // The mean includes the sample itself, which hides 1/n of its noise.
        noise += (flat[i] - mean).norm_sqr() * n / (n - 1.0);
        out.push(mean * C32::from_polar(1.0, slope * carrier_number(i) as f32));
    }
    (out, noise / CARRIERS as f32)
}
