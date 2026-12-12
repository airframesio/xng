//! UAT 2-ary CPFSK demodulator (soft-decision, differential domain).
//!
//! UAT (DO-282B §2.2.1) is binary continuous-phase FSK at 1.041667 Mbit/s
//! with modulation index h ≥ 0.6 (deviation ≈ ±312.5 kHz): a transmitted
//! `1` is the upper tone, a `0` the lower tone. A burst is a 36-bit sync
//! word followed by the FEC-coded message block (no further line coding —
//! the recovered bits are the RS codeword octets, MSB-first). There is no
//! preamble: the sync word is the first thing on the air.
//!
//! Chain, at [`crate::CHANNEL_RATE`] (2 samples/bit):
//!
//! 1. **Differential products** `d[n] = x[n]·conj(x[n-1])`, kept complex and
//!    unnormalized. The angle of `d` is the phase step of one sample
//!    (`θ ± πh/2`, θ the carrier offset); its magnitude is the signal power,
//!    so a sample in a fade or under noise weighs less than a strong one. (A
//!    plain discriminator, `arg(d)`, throws that weight away.)
//! 2. **Bit cells**: the sum of the two products inside one bit, on a
//!    half-sample timing grid (`cell0` at whole samples, `cell1` halfway).
//! 3. **Sync hunt** at every sample and both grid phases. The two sync words
//!    are bit complements, so one pass over the 36 cells gives the sums over
//!    the `1` cells and the `0` cells for both; their bisector is the
//!    per-burst carrier offset, with no tracker to settle and no lead-in
//!    needed. A hit is ≤ [`SYNC_MAX_ERRORS`] wrong cells after that
//!    correction.
//! 4. **Soft bits**: `Im(cell · e^{-jθ})` for every message bit, with θ
//!    re-estimated once from all the sliced bits. They go to the caller,
//!    which runs the RS gate with erasures on the least reliable octets
//!    ([`crate::fec`]) and says whether the burst decoded; only a decoded
//!    burst is skipped, so a false sync in noise cannot hide a real frame.

use crate::fec::{DOWNLINK_LONG_BLOCK, DOWNLINK_SHORT_BLOCK, UPLINK_FRAME_BYTES};
use crate::CHANNEL_RATE;
use num_complex::Complex;

/// UAT bit rate (DO-282B): 1.041667 Mbit/s nominal.
pub const BIT_RATE: f64 = 1_041_667.0;

/// 36-bit synchronization words (DO-282B §2.2.3 / dump978 `SYNC_BITS`).
/// The uplink word is the bitwise complement of the downlink word.
pub const SYNC_DOWNLINK: u64 = 0xE_ACDD_A4E2;
pub const SYNC_UPLINK: u64 = 0x1_5322_5B1D;
/// Sync word length in bits.
pub const SYNC_LEN: usize = 36;

/// Max sync-word bit errors tolerated for a hit.
const SYNC_MAX_ERRORS: u32 = 5;
/// Hard-bit errors allowed by the scan's pre-gate (no carrier correction),
/// looser than the real test that follows it.
const PREGATE_ERRORS: u32 = 12;
/// Channel low-pass: taps and one-sided cutoff.
const FIR_TAPS: usize = 11;
const CHANNEL_CUTOFF_HZ: f64 = 650_000.0;
/// Bits of each tone needed before a burst's own data sets the tone spacing.
const MIN_TONE_BITS: usize = 48;
/// Samples per bit at the channel rate (exactly 2 by construction).
const SPB: usize = 2;

const DOWNLINK_LONG_BITS: usize = DOWNLINK_LONG_BLOCK * 8; // 384
const UPLINK_BITS: usize = UPLINK_FRAME_BYTES * 8; //        4416

/// Channel power smoothing for the level estimate.
const LEVEL_ALPHA: f32 = 0.005;

/// A sliced burst: one soft value per message bit after a detected sync
/// word (positive ⇒ `1`, magnitude ⇒ confidence), which link the sync
/// identified, and the burst power.
#[derive(Debug, Clone)]
pub struct Burst {
    /// Soft message bits, MSB-first per octet: 384 for a downlink (the long
    /// block; a short block is its first 240), 4416 for an uplink.
    pub soft: Vec<f32>,
    /// True for a downlink (aircraft) sync, false for an uplink (ground) sync.
    pub downlink: bool,
    /// Burst power, dBFS.
    pub level_dbfs: f32,
}

impl Burst {
    /// Hard-decision octets of the first `nbytes` of the block.
    pub fn bytes(&self, nbytes: usize) -> Vec<u8> {
        self.soft[..nbytes * 8]
            .chunks_exact(8)
            .map(|c| c.iter().fold(0u8, |b, &v| (b << 1) | (v > 0.0) as u8))
            .collect()
    }

    /// Per-octet confidence for the first `nbytes`: the weakest soft bit of
    /// each octet (an octet is only as good as its worst bit).
    pub fn reliability(&self, nbytes: usize) -> Vec<f32> {
        self.soft[..nbytes * 8]
            .chunks_exact(8)
            .map(|c| c.iter().fold(f32::INFINITY, |m, &v| m.min(v.abs())))
            .collect()
    }
}

/// A sync-word match: quality, link, and the burst's carrier estimate.
#[derive(Debug, Clone, Copy)]
struct SyncHit {
    metric: f32,
    downlink: bool,
    /// `e^{-jθ}`, θ the per-sample carrier rotation.
    rot: Complex<f32>,
    /// `e^{j·sep}`, sep half the angle between the two tones.
    sep: Complex<f32>,
}

pub struct FskDemod {
    prev_sample: Complex<f32>,
    fir: [f32; FIR_TAPS],
    fir_hist: [Complex<f32>; FIR_TAPS],
    /// Smoothed channel power.
    level: f32,
    /// Differential products carried between calls so a burst that straddles
    /// a chunk boundary is still recovered.
    diff: Vec<Complex<f32>>,
    /// Number of leading `diff` samples already scanned for sync.
    scanned: usize,
    /// Positions (ascending) where an uplink sync matched before a whole
    /// uplink had arrived; retried when it has. The scan goes on past them,
    /// so a false uplink sync in noise does not hold up the downlinks
    /// behind it.
    deferred: Vec<usize>,
}

impl FskDemod {
    pub fn new() -> Self {
        assert!(
            (CHANNEL_RATE / BIT_RATE - SPB as f64).abs() < 1e-6,
            "the demod is built for exactly 2 samples/bit"
        );
        // Hamming-windowed sinc low-pass, linear phase.
        let fc = (CHANNEL_CUTOFF_HZ / CHANNEL_RATE) as f32;
        let mut fir = [0f32; FIR_TAPS];
        let mid = (FIR_TAPS - 1) as f32 / 2.0;
        for (i, t) in fir.iter_mut().enumerate() {
            let m = i as f32 - mid;
            let sinc = if m == 0.0 {
                2.0 * fc
            } else {
                (std::f32::consts::TAU * fc * m).sin() / (std::f32::consts::PI * m)
            };
            let w = 0.54 - 0.46 * (std::f32::consts::TAU * i as f32 / (FIR_TAPS - 1) as f32).cos();
            *t = sinc * w;
        }
        let sum: f32 = fir.iter().sum();
        fir.iter_mut().for_each(|t| *t /= sum);
        Self {
            prev_sample: Complex::new(0.0, 0.0),
            fir,
            fir_hist: [Complex::new(0.0, 0.0); FIR_TAPS],
            level: 0.0,
            diff: Vec::new(),
            scanned: 0,
            deferred: Vec::new(),
        }
    }

    /// Feed channel IQ. Every sliced burst is handed to `accept`; return
    /// `true` from it when the burst decoded (the demod then skips past it),
    /// `false` to keep hunting from the next sample.
    pub fn process(&mut self, input: &[Complex<f32>], mut accept: impl FnMut(&Burst) -> bool) {
        for &raw in input {
            self.level += LEVEL_ALPHA * (raw.norm_sqr() - self.level);
            // Channel filter: the signal sits inside about ±600 kHz of the
            // ±1.04 MHz the samples span, so the outer band is only noise.
            self.fir_hist.copy_within(1.., 0);
            self.fir_hist[FIR_TAPS - 1] = raw;
            let mut x = Complex::new(0.0f32, 0.0);
            for (h, t) in self.fir_hist.iter().zip(self.fir.iter()) {
                x += h * t;
            }
            self.diff.push(x * self.prev_sample.conj());
            self.prev_sample = x;
        }
        self.scan(&mut accept);

        // Retire scanned history; everything from `scanned` on is still
        // needed (a sync starting there has not had its lookahead yet).
        let keep = self.deferred.first().copied().unwrap_or(self.scanned).min(self.scanned);
        if keep > 4096 {
            self.diff.drain(..keep);
            self.scanned -= keep;
            self.deferred.iter_mut().for_each(|p| *p -= keep);
        }
    }

    /// Bit cell starting at sample `k` (+ half a sample when `half`): the
    /// sum of the differential products inside the bit.
    #[inline]
    fn cell(&self, k: usize, half: bool) -> Complex<f32> {
        let d = &self.diff;
        if half {
            d[k + 1] * 0.5 + d[k + 2] + d[k + 3] * 0.5
        } else {
            d[k + 1] + d[k + 2]
        }
    }

    fn scan(&mut self, accept: &mut impl FnMut(&Burst) -> bool) {
        // A position is tested once a whole downlink could follow it; an
        // uplink hit without its full lookahead waits for the next call.
        let need_down = (SYNC_LEN + DOWNLINK_LONG_BITS) * SPB + 8;
        let need_up = (SYNC_LEN + UPLINK_BITS) * SPB + 8;
        const MASK: u64 = (1 << SYNC_LEN) - 1;
        // Cheap pre-gate: hard bits (sign of the cell, no carrier
        // correction) in four shift registers, one per sample parity and
        // grid phase. Only a near match pays for the full soft test.
        // Uplink syncs that were waiting for their lookahead.
        let mut waiting = Vec::new();
        let mut decoded_to = 0usize;
        for p in std::mem::take(&mut self.deferred) {
            if p < decoded_to {
                continue; // inside an uplink that has just decoded
            }
            if p + 8 * SPB + need_up >= self.diff.len() {
                waiting.push(p);
                continue;
            }
            let mut hits: Vec<(f32, usize, bool, SyncHit)> = Vec::new();
            for k in p..p + 8 * SPB {
                for half in [false, true] {
                    if let Some(hit) = self.match_sync(k, half).filter(|h| !h.downlink) {
                        hits.push((hit.metric, k, half, hit));
                    }
                }
            }
            hits.sort_by(|a, b| b.0.total_cmp(&a.0));
            for (_, k, half, hit) in &hits {
                if accept(&self.slice(*k, *half, hit)) {
                    decoded_to = k + (SYNC_LEN + UPLINK_BITS) * SPB;
                    break;
                }
            }
        }
        self.deferred = waiting;

        let mut regs = [[0u64; 2]; 2];
        let mut run = 0usize;
        let mut s = self.scanned;
        while s + need_down < self.diff.len() {
            let newest = s + (SYNC_LEN - 1) * SPB;
            let mut near = run < 2 * SYNC_LEN;
            for (h, half) in [false, true].into_iter().enumerate() {
                let bit = (self.cell(newest, half).im > 0.0) as u64;
                let r = &mut regs[h][s & 1];
                *r = ((*r << 1) | bit) & MASK;
                let d = (*r ^ SYNC_DOWNLINK).count_ones();
                near |= d <= PREGATE_ERRORS || d >= SYNC_LEN as u32 - PREGATE_ERRORS;
            }
            run += 1;
            if !near {
                s += 1;
                continue;
            }
            // Collect the sync hits within one bit of the first one: the
            // same burst passes at neighbouring timings, best metric first.
            let mut hits: Vec<(f32, usize, bool, SyncHit)> = Vec::new();
            if let Some(h) = self
                .match_sync(s, false)
                .or_else(|| self.match_sync(s, true))
            {
                if !h.downlink && s + 8 * SPB + need_up >= self.diff.len() {
                    // Not all of the uplink is here yet: come back to it.
                    // (One entry per burst: its neighbouring timings match too.)
                    if self.deferred.last().is_none_or(|&p| p + 8 * SPB <= s) {
                        self.deferred.push(s);
                    }
                    s += 1;
                    continue;
                }
                for k in s..s + SPB {
                    for half in [false, true] {
                        if let Some(hit) = self.match_sync(k, half) {
                            if hit.downlink == h.downlink {
                                hits.push((hit.metric, k, half, hit));
                            }
                        }
                    }
                }
                hits.sort_by(|a, b| b.0.total_cmp(&a.0));
            }
            let mut skipped = false;
            for (_, k, half, hit) in &hits {
                let burst = self.slice(*k, *half, hit);
                if accept(&burst) {
                    // A short downlink is shorter than the long slice; step
                    // only past the short block so the next burst is safe.
                    let bits = if hit.downlink {
                        DOWNLINK_SHORT_BLOCK * 8
                    } else {
                        UPLINK_BITS
                    };
                    s = k + (SYNC_LEN + bits) * SPB;
                    skipped = true;
                    break;
                }
            }
            if skipped {
                run = 0;
            } else {
                s += 1;
            }
        }
        self.scanned = s;
    }

    /// Test the sync words with the first sync bit's cell starting at `k`
    /// (+½). Returns `(metric, downlink, e^{-jθ})` on a hit, where θ is the
    /// burst's per-sample carrier rotation.
    #[inline]
    fn match_sync(&self, k: usize, half: bool) -> Option<SyncHit> {
        let mut ones = Complex::new(0.0f32, 0.0);
        let mut zeros = Complex::new(0.0f32, 0.0);
        let mut cells = [Complex::new(0.0f32, 0.0); SYNC_LEN];
        for (b, c) in cells.iter_mut().enumerate() {
            *c = self.cell(k + b * SPB, half);
            if (SYNC_DOWNLINK >> (SYNC_LEN - 1 - b)) & 1 == 1 {
                ones += *c;
            } else {
                zeros += *c;
            }
        }
        // Downlink: the `1` cells lead the `0` cells in angle (by πh);
        // uplink is the complement, so they lag.
        let (n1, n0) = (ones.norm(), zeros.norm());
        if n1 <= 0.0 || n0 <= 0.0 {
            return None;
        }
        let cross = (ones * zeros.conj()).im / (n1 * n0);
        if cross.abs() < 0.35 {
            return None;
        }
        let downlink = cross > 0.0;
        let bis = ones / n1 + zeros / n0;
        let bn = bis.norm();
        if bn < 1e-6 {
            return None;
        }
        let rot = bis.conj() / bn;
        let word = if downlink { SYNC_DOWNLINK } else { SYNC_UPLINK };
        let mut errors = 0u32;
        let (mut good, mut total) = (0.0f32, 0.0f32);
        for (b, c) in cells.iter().enumerate() {
            let soft = (c * rot).im;
            let want = (word >> (SYNC_LEN - 1 - b)) & 1 == 1;
            if (soft > 0.0) != want {
                errors += 1;
                good -= soft.abs();
            } else {
                good += soft.abs();
            }
            total += c.norm();
        }
        if errors > SYNC_MAX_ERRORS || total <= 0.0 {
            return None;
        }
        // Half the angle between the two tones (πh/2 per sample), as a
        // unit vector: the `1` cells sit at θ+sep, the `0` cells at θ−sep.
        let hi = if downlink { ones / n1 } else { zeros / n0 };
        let sep = hi * rot;
        Some(SyncHit {
            metric: good / total,
            downlink,
            rot,
            sep,
        })
    }

    /// Slice the message bits after a sync hit into soft values.
    fn slice(&self, k: usize, half: bool, hit: &SyncHit) -> Burst {
        let (downlink, rot) = (hit.downlink, hit.rot);
        let nbits = if downlink {
            DOWNLINK_LONG_BITS
        } else {
            UPLINK_BITS
        };
        let start = k + SYNC_LEN * SPB;
        let cells: Vec<Complex<f32>> = (0..nbits)
            .map(|b| self.cell(start + b * SPB, half))
            .collect();
        // Second pass: re-estimate the carrier rotation from every sliced
        // bit (decision-directed), which is far less noisy than 36 bits. A
        // frame that is nearly all zeros (an empty uplink) must not pull
        // the estimate onto one tone, so that case is handled apart. A
        // downlink uses only its short prefix: past it a short burst is
        // noise.
        let est = if downlink {
            DOWNLINK_SHORT_BLOCK * 8
        } else {
            nbits
        };
        let (mut ones, mut zeros) = (Complex::new(0.0f32, 0.0), Complex::new(0.0f32, 0.0));
        let mut n_ones = 0usize;
        for c in &cells[..est] {
            if (c * rot).im > 0.0 {
                ones += *c;
                n_ones += 1;
            } else {
                zeros += *c;
            }
        }
        let (n1, n0) = (ones.norm(), zeros.norm());
        // Half the angle between the tones: from the data when both tones
        // have enough bits behind them (this also absorbs the
        // transmitter's own modulation index), else from the sync word.
        let n_zeros = est - n_ones;
        let sep = if n_ones >= MIN_TONE_BITS && n_zeros >= MIN_TONE_BITS && n1 > 0.0 && n0 > 0.0 {
            let half = 0.5 * (ones * zeros.conj()).arg();
            Complex::new(half.cos(), half.sin())
        } else {
            hit.sep
        };
        // Turn each tone back by its own angle and sum: every bit then
        // counts by its own strength, however lopsided the data is.
        let sum = ones * sep.conj() + zeros * sep;
        let mut rot2 = rot;
        let n = sum.norm();
        // Keep the sync estimate if the refinement disagrees wildly.
        if n > 0.0 && (sum * rot).re > 0.0 {
            rot2 = sum.conj() / n;
        }
        let mut power = 0.0f32;
        let soft: Vec<f32> = cells
            .iter()
            .map(|c| {
                power += c.norm();
                (c * rot2).im
            })
            .collect();
        // |cell| is twice the signal power (two products per bit).
        let level = power / (2.0 * nbits as f32);
        Burst {
            soft,
            downlink,
            level_dbfs: 10.0 * level.max(1e-12).log10(),
        }
    }

    /// Smoothed channel power in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }
}

impl Default for FskDemod {
    fn default() -> Self {
        Self::new()
    }
}
