//! WSPR decoding of one two-minute period of 12 kHz audio.
//!
//! 1. The 375 Hz of spectrum around 1500 Hz is taken out as a complex
//!    baseband signal (256 samples per symbol).
//! 2. A spectrogram is searched for the synchronising pattern over
//!    frequency, start time and linear drift.
//! 3. Each candidate gets its own narrow baseband (32 samples per symbol);
//!    frequency, time and drift are refined on the sync pattern, the four
//!    tone correlations of every symbol are taken, and soft data bits are
//!    formed one symbol at a time and coherently over blocks of symbols.
//! 4. The sequential decoder is run on each set of soft bits.
//! 5. Decoded signals are rebuilt and subtracted, and the search repeated.
//! 6. What is left is compared with the messages heard in earlier periods
//!    (a WSPR station repeats the same message): a strong enough match is
//!    reported, marked as aided.

use crate::fano;
use crate::protocol::{self, interleave_order, CallHash, Unpacked, BAUD, NSYM, SYNC};
use num_complex::Complex;
use rayon::prelude::*;
use rustfft::{Fft, FftPlanner};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

type C32 = Complex<f32>;

/// Audio sample rate.
pub const SAMPLE_RATE: f64 = 12_000.0;
/// Audio samples in a period.
const N_AUDIO: usize = 1_440_000;
/// Centre of the band taken, Hz.
pub const CENTER_HZ: f64 = 1500.0;
/// Wide baseband: 375 Hz, 256 samples per symbol.
const DECIM: usize = 32;
const N_BB: usize = N_AUDIO / DECIM;
const BB_RATE: f64 = SAMPLE_RATE / DECIM as f64;
const SPS: usize = 256;
/// Spectrogram: 512-point transforms of one symbol, a quarter symbol apart.
const NFFT: usize = 512;
const STEP: usize = SPS / 4;
/// Candidate baseband: 46.875 Hz, 32 samples per symbol.
const N_NARROW: usize = N_BB / 8;
const SPS_N: usize = SPS / 8;
const NARROW_RATE: f64 = BB_RATE / 8.0;

/// Decoder moves in the first, quick try of a candidate.
const QUICK_MOVES: u32 = 10_000;
/// Least match of a decoded message with the single-symbol soft bits. The
/// decoder, given long enough, sometimes ends on a wrong message that fits
/// the one set of soft bits it was run on; such a message fits the others
/// poorly (4.7 to 5.5 seen), a real one well (6.3 and up in 890 decodes).
const Z1_MIN: f32 = 6.0;
/// Soft-bit sets of the quick try.
/// Soft-bit kind: single symbols weighed by the noise measured on each
/// tone around them.
const ROBUST: usize = 7;
/// Least sync score of a candidate whose second fit in drift is tried, and
/// of one whose frequency is followed when it does not decode.
const ALT_MIN: f32 = 0.2;
const FOLLOW_MIN: f32 = 0.2;
const QUICK_SETS: [(usize, bool); 5] = [
    (1, true),
    (ROBUST, false),
    (3, false),
    (6, false),
    (1, false),
];

/// What a decode relied on besides the signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Aid {
    /// Nothing: the code alone.
    None,
    /// The message was one heard in an earlier period.
    History,
}

#[derive(Debug, Clone)]
pub struct Options {
    /// Half-width of the band searched around 1500 Hz, for the centre of a
    /// signal. WSPR sub-bands are 200 Hz wide.
    pub half_span_hz: f64,
    /// Search-and-subtract rounds.
    pub max_passes: usize,
    /// Candidates examined per round.
    pub max_candidates: usize,
    /// Least sync score for a candidate.
    pub sync_min: f32,
    /// Decoder moves allowed per attempt.
    pub max_moves: u32,
    /// Least refined sync score for the full move budget.
    pub sync_deep: f32,
    /// Soft-bit sets in the order tried: symbols detected together, and
    /// whether each bit is weighted by the signal strength around it (for
    /// signals that fade or are covered part of the time).
    pub blocks: Vec<(usize, bool)>,
    /// Look for messages heard in earlier periods.
    pub history: bool,
    /// Least match (in standard deviations of noise) for such a message.
    pub history_z: f32,
    /// Test aid: add this many messages nobody sent (calls starting with
    /// Q) to the history search of every period, to count false matches.
    pub decoys: usize,
    /// Test aid: flip the soft bits by a fixed random pattern before
    /// decoding, so that nothing sent can decode and whatever is reported
    /// is false.
    pub scramble: bool,
}

impl Options {
    /// Everything on: for recordings.
    pub fn max() -> Self {
        Self {
            half_span_hz: 112.0,
            max_passes: 8,
            max_candidates: 100,
            sync_min: 0.08,
            max_moves: 400_000,
            sync_deep: 0.10,
            blocks: vec![
                (1, true),
                (ROBUST, false),
                (3, false),
                (6, false),
                (1, false),
                (0, false),
                (4, false),
                (2, false),
                (3, true),
            ],
            history: true,
            history_z: 5.4,
            decoys: 0,
            scramble: false,
        }
    }

    /// Lighter settings for a small computer decoding live.
    pub fn live() -> Self {
        Self {
            max_passes: 4,
            max_candidates: 60,
            max_moves: 100_000,
            blocks: vec![
                (1, true),
                (ROBUST, false),
                (3, false),
                (6, false),
                (1, false),
            ],
            ..Self::max()
        }
    }
}

/// One decoded transmission.
#[derive(Debug, Clone, Serialize)]
pub struct Decode {
    #[serde(flatten)]
    pub message: Unpacked,
    /// The 50 message bits.
    #[serde(skip)]
    pub bits: u64,
    /// Signal-to-noise ratio in a 2500 Hz bandwidth, dB.
    pub snr_db: f32,
    /// Start time relative to the nominal start, seconds.
    pub dt_s: f32,
    /// Audio frequency of the middle of the four tones, Hz.
    pub freq_hz: f64,
    /// Frequency drift over the transmission (110.6 s), Hz, as `wsprd`
    /// reports it.
    pub drift_hz: f32,
    /// Round that found it (1 = before any subtraction).
    pub pass: u8,
    /// Outside knowledge the decode leaned on.
    pub aid: Aid,
    /// Symbols detected together when it decoded.
    #[serde(skip)]
    pub block: u8,
    /// Sync score and match figures (diagnostics).
    #[serde(skip)]
    pub sync: f32,
    #[serde(skip)]
    pub z: f32,
    #[serde(skip)]
    pub z1: f32,
    #[serde(skip)]
    pub zmin: f32,
    #[serde(skip)]
    pub moves: u32,
}

/// Memory carried from one period to the next.
#[derive(Debug, Default, Clone)]
pub struct Session {
    pub hash: CallHash,
    /// Messages heard: bits, and the period last heard in.
    known: HashMap<u64, i64>,
}

impl Session {
    pub fn new() -> Self {
        Self::default()
    }
    /// Messages remembered.
    pub fn known(&self) -> usize {
        self.known.len()
    }
}

#[derive(Debug, Clone, Copy)]
struct Candidate {
    /// Lowest tone relative to the band centre, Hz.
    f0: f64,
    /// Start of the first symbol, wide-baseband samples.
    t0: f64,
    /// Drift over the whole transmission, Hz.
    drift: f64,
    /// Bow of the frequency track, Hz (see [`protocol::drift_at`]).
    bow: f64,
    score: f32,
}

struct Hit {
    bits: u64,
    cand: Candidate,
    symbols: [u8; NSYM],
    snr_db: f32,
    aid: Aid,
    block: u8,
    z: f32,
    /// Match on single-symbol soft bits and on the weakest set tried.
    z1: f32,
    zmin: f32,
    moves: u32,
    /// Frequency of each symbol relative to the candidate's, when it was
    /// followed instead of fitted with a line or a curve.
    track: Option<Vec<f64>>,
}

/// Decoder with its transform plans; share one between periods.
pub struct Decoder {
    pub options: Options,
    bb_taps: Vec<C32>,
    bb_fft: Arc<dyn Fft<f32>>,
    narrow_ifft: Arc<dyn Fft<f32>>,
    spec_fft: Arc<dyn Fft<f32>>,
    order: [usize; NSYM],
}

/// `exp(-2 pi j k / 32)`: one cycle per narrow-baseband symbol.
static TONE: std::sync::LazyLock<[C32; 32]> = std::sync::LazyLock::new(|| {
    let mut t = [C32::new(0.0, 0.0); 32];
    for (k, v) in t.iter_mut().enumerate() {
        let a = -std::f64::consts::TAU * k as f64 / 32.0;
        *v = C32::new(a.cos() as f32, a.sin() as f32);
    }
    t
});

/// Length of the filter that brings the audio to baseband.
const BB_TAPS: usize = 768;

/// Kaiser-windowed low-pass (cutoff 187.5 Hz) times `exp(-2 pi j 1500 t)`,
/// centred on tap `BB_TAPS / 2`.
fn bb_taps() -> Vec<C32> {
    fn i0(x: f64) -> f64 {
        let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
        while term > 1e-12 * sum {
            term *= (x / (2.0 * k)).powi(2);
            sum += term;
            k += 1.0;
        }
        sum
    }
    let (beta, fc) = (8.0, BB_RATE / 2.0 / SAMPLE_RATE);
    let mid = (BB_TAPS / 2) as f64;
    let mut h: Vec<f64> = (0..BB_TAPS)
        .map(|k| {
            let t = k as f64 - mid;
            let sinc = if t == 0.0 {
                2.0 * fc
            } else {
                (std::f64::consts::TAU * fc * t).sin() / (std::f64::consts::PI * t)
            };
            let r = t / mid;
            sinc * i0(beta * (1.0 - r * r).max(0.0).sqrt()) / i0(beta)
        })
        .collect();
    let gain: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= gain);
    h.iter()
        .enumerate()
        .map(|(k, &v)| {
            let a = -std::f64::consts::TAU * CENTER_HZ * (k as f64 - mid) / SAMPLE_RATE;
            C32::new((v * a.cos()) as f32, (v * a.sin()) as f32)
        })
        .collect()
}

/// Tone correlations of every symbol: `[symbol][tone]`.
type Corr = Vec<[C32; 4]>;

impl Decoder {
    pub fn new(options: Options) -> Self {
        let mut p = FftPlanner::<f32>::new();
        Self {
            options,
            bb_taps: bb_taps(),
            bb_fft: p.plan_fft_forward(N_BB),
            narrow_ifft: p.plan_fft_inverse(N_NARROW),
            spec_fft: p.plan_fft_forward(NFFT),
            order: interleave_order(),
        }
    }

    /// The 375 Hz around 1500 Hz as complex baseband: one low-pass filter
    /// that also shifts the band down, keeping every 32nd output. 1500 Hz
    /// turns exactly four times in 32 samples, so the shift needs no
    /// oscillator. Flat to 148 Hz from the centre (the search goes to 110),
    /// more than 80 dB down from 226 Hz, where aliases would land in it.
    fn baseband(&self, audio: &[f32]) -> Vec<C32> {
        let half = (BB_TAPS / 2) as isize;
        (0..N_BB)
            .into_par_iter()
            .map(|n| {
                let first = (n * DECIM) as isize - half;
                let k0 = (-first).clamp(0, BB_TAPS as isize) as usize;
                let k1 = (audio.len() as isize - first).clamp(0, BB_TAPS as isize) as usize;
                let mut acc = C32::new(0.0, 0.0);
                if k0 < k1 {
                    let x = &audio[(first + k0 as isize) as usize..(first + k1 as isize) as usize];
                    for (&s, g) in x.iter().zip(&self.bb_taps[k0..k1]) {
                        acc += g * s;
                    }
                }
                acc
            })
            .collect()
    }

    /// Amplitude spectrogram: `[time step][bin]`, bin `NFFT/2` at the band
    /// centre, bins 375/512 Hz apart.
    fn spectrogram(&self, z: &[C32]) -> (Vec<f32>, usize) {
        let steps = (N_BB - SPS) / STEP + 1;
        let mut out = vec![0f32; steps * NFFT];
        out.par_chunks_mut(NFFT).enumerate().for_each(|(t, row)| {
            let mut buf = vec![C32::new(0.0, 0.0); NFFT];
            buf[..SPS].copy_from_slice(&z[t * STEP..t * STEP + SPS]);
            self.spec_fft.process(&mut buf);
            for k in 0..NFFT {
                row[(k + NFFT / 2) % NFFT] = buf[k].norm();
            }
        });
        (out, steps)
    }

    /// Search the spectrogram for the sync pattern.
    fn candidates(&self, spec: &[f32], steps: usize) -> Vec<Candidate> {
        let bin_hz = BB_RATE / NFFT as f64;
        // Lowest tone is 1.5 tone spacings below the signal's centre.
        let lo = ((-self.options.half_span_hz - 1.5 * BAUD) / bin_hz).floor() as isize;
        let hi = ((self.options.half_span_hz - 1.5 * BAUD) / bin_hz).ceil() as isize;
        // Start up to 4.2 s early (the first symbols are then lost) or
        // 4.5 s late; drift up to 5 Hz over the transmission.
        let t_lo = ((protocol::NOMINAL_START_S - 4.2) * BB_RATE / STEP as f64).floor() as isize;
        let t_hi = ((protocol::NOMINAL_START_S + 4.5) * BB_RATE / STEP as f64).ceil() as isize;
        let drifts: Vec<f64> = (-5..=5).map(|d| d as f64).collect();
        let nil = |k0: isize| Candidate {
            f0: k0 as f64 * bin_hz,
            t0: 0.0,
            drift: 0.0,
            bow: 0.0,
            score: f32::MIN,
        };
        let both: Vec<(Candidate, Candidate)> = (lo..=hi)
            .into_par_iter()
            .map(|k0| {
                let mut best = nil(k0);
                let mut per_drift = vec![nil(k0); drifts.len()];
                for (kd, &drift) in drifts.iter().enumerate() {
                    // Bin shift of each symbol for this drift.
                    let shift: Vec<isize> = (0..NSYM)
                        .map(|i| {
                            (drift * (i as f64 - 80.5) / NSYM as f64 / bin_hz).round() as isize
                        })
                        .collect();
                    for t0 in t_lo..=t_hi {
                        let (mut s, mut norm) = (0f32, 0f32);
                        for i in 0..NSYM {
                            let t = t0 + 4 * i as isize;
                            if t < 0 || t as usize >= steps {
                                continue;
                            }
                            let k = (k0 + shift[i] + NFFT as isize / 2) as usize;
                            let row = &spec[t as usize * NFFT + k..t as usize * NFFT + k + 7];
                            let d = row[2] + row[6] - row[0] - row[4];
                            s += if SYNC[i] == 1 { d } else { -d };
                            norm += row[0] + row[2] + row[4] + row[6];
                        }
                        let score = if norm > 0.0 { s / norm } else { 0.0 };
                        if score > per_drift[kd].score {
                            per_drift[kd] = Candidate {
                                f0: k0 as f64 * bin_hz,
                                t0: (t0 * STEP as isize) as f64,
                                drift,
                                bow: 0.0,
                                score,
                            };
                        }
                    }
                    if per_drift[kd].score > best.score {
                        best = per_drift[kd];
                    }
                }
                // Two signals on one frequency drifting apart: the best
                // fit elsewhere in drift.
                let mut other = nil(k0);
                for c in &per_drift {
                    if (c.drift - best.drift).abs() >= 2.0 && c.score > other.score {
                        other = *c;
                    }
                }
                (best, other)
            })
            .collect();
        let best: Vec<Candidate> = both.iter().map(|b| b.0).collect();
        // Peaks along frequency.
        let mut out: Vec<Candidate> = (0..best.len())
            .filter(|&i| {
                let s = best[i].score;
                s >= self.options.sync_min
                    && (i == 0 || best[i - 1].score <= s)
                    && (i + 1 == best.len() || best[i + 1].score < s)
            })
            .map(|i| best[i])
            .collect();
        out.sort_by(|a, b| b.score.total_cmp(&a.score));
        out.truncate(self.options.max_candidates);
        // After those, the second fits of the strong ones.
        let alts: Vec<Candidate> = (0..best.len())
            .filter(|&i| {
                let (s, o) = (best[i].score, both[i].1.score);
                s >= ALT_MIN
                    && o >= 0.6 * s
                    && (i == 0 || best[i - 1].score <= s)
                    && (i + 1 == best.len() || best[i + 1].score < s)
            })
            .map(|i| both[i].1)
            .collect();
        out.extend(alts);
        out
    }

    /// The 46.875 Hz around `center_hz` (relative to the band centre).
    fn narrow(&self, spectrum: &[C32], center_hz: f64) -> (Vec<C32>, f64) {
        let kc = (center_hz * N_BB as f64 / BB_RATE).round() as isize;
        let mut y = vec![C32::new(0.0, 0.0); N_NARROW];
        let half = (N_NARROW / 2) as isize;
        let scale = 1.0 / N_BB as f32;
        for j in -half + 1..half {
            let k = (kc + j).rem_euclid(N_BB as isize) as usize;
            y[j.rem_euclid(N_NARROW as isize) as usize] = spectrum[k] * scale;
        }
        self.narrow_ifft.process(&mut y);
        (y, kc as f64 * BB_RATE / N_BB as f64)
    }

    /// Tone correlations of every symbol of a signal in a narrow baseband:
    /// lowest tone `f0` Hz from the baseband's centre, first symbol at
    /// sample `t0`, total drift `drift` Hz. The mixing phase runs on from
    /// symbol to symbol, so a phase-continuous transmitter gives
    /// correlations that add coherently across symbols.
    fn correlate(y: &[C32], f0: f64, t0: f64, drift: f64, bow: f64) -> Corr {
        Self::correlate_along(y, f0, t0, |i| protocol::drift_at(i as f64, drift, bow))
    }

    /// As [`Self::correlate`], with the frequency of each symbol relative
    /// to `f0` given by `offset`.
    fn correlate_along(y: &[C32], f0: f64, t0: f64, offset: impl Fn(usize) -> f64) -> Corr {
        let mut out = vec![[C32::new(0.0, 0.0); 4]; NSYM];
        let start = t0.round() as isize;
        let mut phase = 0f64;
        for (i, slot) in out.iter_mut().enumerate() {
            let f = f0 + offset(i);
            let w = std::f64::consts::TAU * f / NARROW_RATE;
            let n0 = start + (i * SPS_N) as isize;
            if n0 >= 0 && (n0 as usize + SPS_N) <= y.len() {
                let seg = &y[n0 as usize..n0 as usize + SPS_N];
                // Mix down by the lowest tone, then the four tones are
                // 0, 1, 2 and 3 cycles per symbol.
                let rot = C32::new((-w).cos() as f32, (-w).sin() as f32);
                let mut ph = C32::new((-phase).cos() as f32, (-phase).sin() as f32);
                let mut acc = [C32::new(0.0, 0.0); 4];
                for (n, &v) in seg.iter().enumerate() {
                    let x = v * ph;
                    ph *= rot;
                    acc[0] += x;
                    acc[1] += x * TONE[n & 31];
                    acc[2] += x * TONE[(2 * n) & 31];
                    acc[3] += x * TONE[(3 * n) & 31];
                }
                *slot = acc;
            }
            phase = (phase + w * SPS_N as f64) % std::f64::consts::TAU;
        }
        out
    }

    fn sync_score(c: &Corr) -> f32 {
        let (mut s, mut norm) = (0f32, 0f32);
        for (i, r) in c.iter().enumerate() {
            let a = [r[0].norm(), r[1].norm(), r[2].norm(), r[3].norm()];
            let d = a[1] + a[3] - a[0] - a[2];
            s += if SYNC[i] == 1 { d } else { -d };
            norm += a[0] + a[1] + a[2] + a[3];
        }
        if norm > 0.0 {
            s / norm
        } else {
            0.0
        }
    }

    /// Sum over blocks of six symbols of the largest coherent sum any data
    /// pattern gives, after turning symbol `i` by `i * step` radians: large
    /// when frequency and timing are right to a few hundredths of a hertz.
    fn block_metric(c: &Corr, step: f32) -> f32 {
        const L: usize = 6;
        let mut total = 0f32;
        let mut i0 = 0;
        while i0 + L <= NSYM {
            // Partial sums for the two halves of the block.
            let mut half = [[C32::new(0.0, 0.0); 8]; 2];
            for (h, sums) in half.iter_mut().enumerate() {
                for (b, sum) in sums.iter_mut().enumerate() {
                    for j in 0..3 {
                        let i = i0 + 3 * h + j;
                        let a = step * i as f32;
                        *sum += c[i][SYNC[i] as usize + 2 * ((b >> j) & 1)]
                            * C32::new(a.cos(), a.sin());
                    }
                }
            }
            let mut top = 0f32;
            for a in &half[0] {
                for b in &half[1] {
                    top = top.max((a + b).norm_sqr());
                }
            }
            total += top.sqrt();
            i0 += L;
        }
        total
    }

    /// Sharpen frequency and timing for coherent detection: the sync
    /// pattern alone leaves the frequency uncertain by a tenth of a hertz
    /// or more on a weak signal, which is too much to add symbols in phase.
    fn refine_coherent(y: &[C32], p: &[f64; 4]) -> [f64; 4] {
        let symbol_s = SPS_N as f64 / NARROW_RATE;
        let mut best = (f32::MIN, *p);
        for dt in -2..=2 {
            let c = Self::correlate(y, p[0], p[1] + dt as f64, p[2], p[3]);
            for k in -12i32..=12 {
                let df = k as f64 * 0.025;
                let m = Self::block_metric(&c, (-std::f64::consts::TAU * df * symbol_s) as f32);
                if m > best.0 {
                    best = (m, [p[0] + df, p[1] + dt as f64, p[2], p[3]]);
                }
            }
        }
        best.1
    }

    /// Follow a signal's frequency through the transmission: the offset
    /// from the fitted track that gives the best sync in each stretch of
    /// 18 symbols, smoothed and joined up. Returns the frequency of each
    /// symbol relative to `p[0]` and the sync score along it, when that is
    /// clearly better than the fitted track's `score`.
    fn follow(y: &[C32], p: &[f64; 4], score: f32) -> Option<(Vec<f64>, f32)> {
        const SEG: usize = 9;
        const NSEG: usize = NSYM / SEG;
        const STEPS: i32 = 12;
        const NK: usize = 2 * STEPS as usize + 1;
        const STEP_HZ: f64 = 0.25;
        let base: Vec<f64> = (0..NSYM)
            .map(|i| protocol::drift_at(i as f64, p[2], p[3]))
            .collect();
        // Sync of each stretch at each offset.
        let mut table = [[0f32; NK]; NSEG];
        for k in 0..NK {
            let df = (k as i32 - STEPS) as f64 * STEP_HZ;
            let c = Self::correlate_along(y, p[0], p[1], |i| base[i] + df);
            for (g, row) in table.iter_mut().enumerate() {
                for i in g * SEG..(g + 1) * SEG {
                    let d = c[i][1].norm() + c[i][3].norm() - c[i][0].norm() - c[i][2].norm();
                    row[k] += if SYNC[i] == 1 { d } else { -d };
                }
            }
        }
        // The path through the stretches with the most sync, a change of
        // frequency from one stretch to the next costing in proportion.
        let mut tops: Vec<f32> = table
            .iter()
            .map(|r| r.iter().copied().fold(f32::MIN, f32::max))
            .collect();
        tops.sort_by(|a, b| a.total_cmp(b));
        let lambda = 0.15 * tops[NSEG / 2].max(0.0);
        let mut total = [[0f32; NK]; NSEG];
        let mut from = [[0usize; NK]; NSEG];
        total[0] = table[0];
        for g in 1..NSEG {
            for k in 0..NK {
                let (mut best, mut arg) = (f32::MIN, 0);
                for j in 0..NK {
                    let v = total[g - 1][j] - lambda * (k as f32 - j as f32).abs();
                    if v > best {
                        (best, arg) = (v, j);
                    }
                }
                total[g][k] = table[g][k] + best;
                from[g][k] = arg;
            }
        }
        let mut k = (0..NK)
            .max_by(|&a, &b| total[NSEG - 1][a].total_cmp(&total[NSEG - 1][b]))
            .unwrap_or(STEPS as usize);
        let mut path = [0f64; NSEG];
        for g in (0..NSEG).rev() {
            path[g] = (k as i32 - STEPS) as f64 * STEP_HZ;
            k = from[g][k];
        }
        if path.iter().all(|d| d.abs() < 2.0 * STEP_HZ) {
            return None;
        }
        let track: Vec<f64> = (0..NSYM)
            .map(|i| {
                // Straight lines between the middles of the stretches.
                let x = (i as f64 + 0.5) / SEG as f64 - 0.5;
                let g = (x.floor().max(0.0) as usize).min(NSEG - 2);
                let t = (x - g as f64).clamp(0.0, 1.0);
                base[i] + path[g] * (1.0 - t) + path[g + 1] * t
            })
            .collect();
        let s = Self::sync_score(&Self::correlate_along(y, p[0], p[1], |i| track[i]));
        (s > score + 0.03).then_some((track, s))
    }

    /// Noise power on each tone around each symbol, the signal's power, and
    /// the band's noise power. The sync bit says which two tones a symbol
    /// cannot be on, so what is on them is noise or another signal.
    fn tone_noise(c: &Corr, half: usize) -> (Vec<[f32; 4]>, f32, f32) {
        let pw: Vec<[f32; 4]> = c
            .iter()
            .map(|r| {
                [
                    r[0].norm_sqr(),
                    r[1].norm_sqr(),
                    r[2].norm_sqr(),
                    r[3].norm_sqr(),
                ]
            })
            .collect();
        let mut off: Vec<f32> = (0..NSYM)
            .flat_map(|i| {
                let s = SYNC[i] as usize;
                [pw[i][1 - s], pw[i][3 - s]]
            })
            .collect();
        off.sort_unstable_by(|x, y| x.total_cmp(y));
        // The median of an exponential is ln 2 of its mean.
        let floor = (off[off.len() / 2] / std::f32::consts::LN_2).max(1e-30);
        let mut on: Vec<f32> = (0..NSYM)
            .map(|i| {
                let s = SYNC[i] as usize;
                pw[i][s].max(pw[i][s + 2])
            })
            .collect();
        on.sort_unstable_by(|x, y| x.total_cmp(y));
        let a2 = (on[NSYM / 2] - floor).max(0.25 * floor);
        let var = (0..NSYM)
            .map(|i| {
                let (lo, hi) = (i.saturating_sub(half), (i + half + 1).min(NSYM));
                std::array::from_fn(|k| {
                    let (mut sum, mut n) = (0f32, 0u32);
                    for j in lo..hi {
                        if (SYNC[j] as usize ^ k) & 1 == 1 {
                            sum += pw[j][k];
                            n += 1;
                        }
                    }
                    // Mixed with the floor so a few quiet symbols do not
                    // make a tone look better than the band is.
                    ((sum + 2.0 * floor) / (n as f32 + 2.0)).max(floor)
                })
            })
            .collect();
        (var, a2, floor)
    }

    /// Soft data bits (positive = 1), unit RMS, in symbol order, detecting
    /// `block` symbols together.
    fn soft_bits(c: &Corr, block: usize, weighted: bool) -> [f32; NSYM] {
        let mut d = [0f32; NSYM];
        if block >= 20 {
            // Blocks of symbols, each symbol first divided by the noise
            // power measured on its tone around it.
            let (var, _, floor) = Self::tone_noise(c, 4);
            let white: Corr = c
                .iter()
                .zip(&var)
                .map(|(r, v)| std::array::from_fn(|k| r[k] * (floor / v[k])))
                .collect();
            return Self::soft_bits(&white, block - 20, weighted);
        }
        if block == 0 {
            // Single symbols, hardened against a carrier or another signal
            // sitting on one of the tones: each tone's own running median
            // (it is used a quarter of the time, so the median is what is
            // there when it is not) is taken off it, and outsize values
            // are cut down.
            const HALF: usize = 10;
            let mag: Vec<[f32; 4]> = c
                .iter()
                .map(|r| [r[0].norm(), r[1].norm(), r[2].norm(), r[3].norm()])
                .collect();
            let mut flat = mag.clone();
            let mut win = Vec::with_capacity(2 * HALF + 1);
            for i in 0..NSYM {
                let (a, b) = (i.saturating_sub(HALF), (i + HALF + 1).min(NSYM));
                for k in 0..4 {
                    win.clear();
                    win.extend(mag[a..b].iter().map(|m| m[k]));
                    win.sort_unstable_by(|x, y| x.total_cmp(y));
                    flat[i][k] = mag[i][k] - win[win.len() / 2];
                }
            }
            for i in 0..NSYM {
                let s = SYNC[i] as usize;
                d[i] = flat[i][s + 2] - flat[i][s];
            }
            let mut size: Vec<f32> = d.iter().map(|x| x.abs()).collect();
            size.sort_unstable_by(|x, y| x.total_cmp(y));
            let cap = 2.5 * size[NSYM / 2];
            for x in &mut d {
                *x = x.clamp(-cap, cap);
            }
        } else if block == ROBUST {
            // Likelihoods with the noise measured where it is: by tone and
            // by time. The sync bit says which two tones a symbol cannot
            // be on, so what is on them is noise or another signal, and
            // its power around each symbol is known without knowing the
            // data. A symbol under a carrier or a burst then counts for
            // little instead of for a lot.
            let (var, a2, _) = Self::tone_noise(c, 4);
            let a = a2.sqrt();
            let pw = |i: usize, k: usize| c[i][k].norm_sqr();
            let ln_i0 = |x: f32| -> f32 {
                if x < 3.75 {
                    let t = (x / 3.75).powi(2);
                    (1.0 + t
                        * (3.5156229
                            + t * (3.0899424
                                + t * (1.2067492
                                    + t * (0.2659732 + t * (0.0360768 + t * 0.0045813))))))
                        .ln()
                } else {
                    x - 0.5 * (std::f32::consts::TAU * x).ln()
                }
            };
            for i in 0..NSYM {
                let s = SYNC[i] as usize;
                let ll = |k: usize| ln_i0(2.0 * a * pw(i, k).sqrt() / var[i][k]) - a2 / var[i][k];
                d[i] = ll(s + 2) - ll(s);
            }
        } else if block == 1 {
            for i in 0..NSYM {
                let s = SYNC[i] as usize;
                d[i] = c[i][s + 2].norm() - c[i][s].norm();
            }
        } else {
            // Adding symbols coherently needs the frequency to a few
            // hundredths of a hertz, finer than the sync pattern gives: try
            // small offsets (a phase step per symbol) and keep the one whose
            // best block sums are largest.
            let symbol_s = (SPS_N as f64 / NARROW_RATE) as f32;
            let mut best = (f32::MIN, [0f32; NSYM]);
            for k in -1i32..=1 {
                let step = -std::f32::consts::TAU * (k as f32 * 0.02) * symbol_s;
                let rot: Vec<C32> = (0..NSYM)
                    .map(|i| C32::new((step * i as f32).cos(), (step * i as f32).sin()))
                    .collect();
                let mut dk = [0f32; NSYM];
                let mut total = 0f32;
                let mut i0 = 0;
                while i0 < NSYM {
                    let len = block.min(NSYM - i0);
                    let mut one = [0f32; 8];
                    let mut zero = [0f32; 8];
                    let mut top = 0f32;
                    for b in 0..1usize << len {
                        let mut sum = C32::new(0.0, 0.0);
                        for j in 0..len {
                            let bit = (b >> j) & 1;
                            sum += c[i0 + j][SYNC[i0 + j] as usize + 2 * bit] * rot[i0 + j];
                        }
                        let m = sum.norm();
                        top = top.max(m);
                        for j in 0..len {
                            let slot = if (b >> j) & 1 == 1 {
                                &mut one[j]
                            } else {
                                &mut zero[j]
                            };
                            if m > *slot {
                                *slot = m;
                            }
                        }
                    }
                    for j in 0..len {
                        dk[i0 + j] = one[j] - zero[j];
                    }
                    total += top;
                    i0 += len;
                }
                if total > best.0 {
                    best = (total, dk);
                }
            }
            d = best.1;
        }
        if weighted {
            // A bit is worth as much as the signal is strong where it was
            // sent: weight by the mean size of the nine bits around it.
            let size: Vec<f32> = d.iter().map(|x| x.abs()).collect();
            for i in 0..NSYM {
                let (a, b) = (i.saturating_sub(4), (i + 5).min(NSYM));
                d[i] *= size[a..b].iter().sum::<f32>() / (b - a) as f32;
            }
        }
        let rms = (d.iter().map(|x| x * x).sum::<f32>() / NSYM as f32)
            .sqrt()
            .max(1e-20);
        for x in &mut d {
            *x /= rms;
        }
        d
    }

    /// How well unit-RMS soft bits match a codeword, in standard deviations
    /// of what noise gives.
    fn match_z(d: &[f32; NSYM], data: &[u8; NSYM]) -> f32 {
        let s: f32 = d
            .iter()
            .zip(data)
            .map(|(x, &b)| if b == 1 { *x } else { -*x })
            .sum();
        s / (NSYM as f32).sqrt()
    }

    /// Whether a decode that took a long search is believable. A search
    /// that long has tried enough messages to find one that fits noise
    /// fairly well, and of messages picked at random five in six are of
    /// the compound-callsign and six-character-locator kinds, which on the
    /// air are a few in a hundred: those need a better fit.
    fn credible(hit: &Hit) -> bool {
        const LONG_SEARCH: u32 = 20_000;
        const FIT_MIN: f32 = 15.5;
        if hit.moves <= LONG_SEARCH || hit.z + hit.z1 >= FIT_MIN {
            return true;
        }
        protocol::unpack(hit.bits, &mut CallHash::default()).is_some_and(|m| m.message_type == 1)
    }

    /// Run the sequential decoder on one set of soft bits.
    fn fano_try(&self, set: usize, d: &[f32; NSYM], budget: u32) -> Option<(u64, u32)> {
        // Scale, bias and threshold step that decode the most real signals
        // for each kind of soft bit, found by trial on the recordings.
        let (scale, bias, delta) = if (10..20).contains(&set) {
            (4.0, 0.4, 2.0)
        } else {
            (2.5, 0.4, 4.0)
        };
        let mut llr = [0f32; NSYM];
        for p in 0..NSYM {
            llr[p] = scale * d[self.order[p]];
        }
        // From the front, then from the back: where one end of the message
        // was covered, the search from the other end gets through.
        let share = budget / 2;
        for backward in [false, true] {
            if let Some(path) = fano::decode_from(&llr, delta, bias, share, backward) {
                if protocol::unpack(path.msg, &mut CallHash::default()).is_some() {
                    return Some((path.msg, path.moves));
                }
            }
        }
        None
    }

    /// Refine a candidate and try to decode it. `deep` spends the full
    /// decoder budget, fits a bowed frequency track when the straight one
    /// does not decode, and compares with the messages in `known`.
    fn try_candidate(
        &self,
        spectrum: &[C32],
        cand: &Candidate,
        noise: f32,
        deep: bool,
        known: &[(u64, [u8; NSYM])],
        skip: &HashSet<u64>,
    ) -> Option<Hit> {
        let (y, yc) = self.narrow(spectrum, cand.f0 + 1.5 * BAUD);
        // Parameters: lowest tone, start (narrow samples), drift, bow.
        let mut p = [cand.f0 - yc, cand.t0 / 8.0, cand.drift, 0.0];
        let score_of =
            |p: &[f64; 4]| Self::sync_score(&Self::correlate(&y, p[0], p[1], p[2], p[3]));
        let mut best = score_of(&p);
        let climb = |p: &mut [f64; 4], best: &mut f32, which: usize, steps: &[f64]| {
            let base = *p;
            for &s in steps {
                let mut q = base;
                q[which] += s;
                let sc = score_of(&q);
                if sc > *best {
                    *best = sc;
                    *p = q;
                }
            }
        };
        climb(
            &mut p,
            &mut best,
            0,
            &[-0.30, -0.22, -0.15, -0.07, 0.07, 0.15, 0.22, 0.30],
        );
        climb(
            &mut p,
            &mut best,
            1,
            &[-4.0, -3.0, -2.0, -1.0, 1.0, 2.0, 3.0, 4.0],
        );
        climb(&mut p, &mut best, 2, &[-0.5, -0.25, 0.25, 0.5]);
        climb(
            &mut p,
            &mut best,
            0,
            &[-0.05, -0.03, -0.015, 0.015, 0.03, 0.05],
        );
        if best < self.options.sync_min {
            return None;
        }
        let hit_of = |p: &[f64; 4],
                      score: f32,
                      corr: &Corr,
                      softs: &[(usize, [f32; NSYM])],
                      bits: u64,
                      set: usize,
                      moves: u32,
                      aid: Aid,
                      z: Option<f32>| {
            let symbols = protocol::symbols(bits);
            let mut data = [0u8; NSYM];
            for i in 0..NSYM {
                data[i] = symbols[i] >> 1;
            }
            let d = &softs.iter().find(|(b, _)| *b == set).unwrap().1;
            let all: Vec<f32> = softs.iter().map(|(_, d)| Self::match_z(d, &data)).collect();
            Hit {
                z1: softs
                    .iter()
                    .filter(|(b, _)| *b == 1 || *b == ROBUST)
                    .map(|(_, d)| Self::match_z(d, &data))
                    .fold(0.0, f32::max),
                zmin: all.iter().copied().fold(f32::MAX, f32::min),
                bits,
                cand: Candidate {
                    f0: p[0] + yc,
                    t0: p[1] * 8.0,
                    drift: p[2],
                    bow: p[3],
                    score,
                },
                symbols,
                snr_db: Self::snr(corr, &symbols, noise),
                aid,
                block: set as u8,
                z: z.unwrap_or_else(|| Self::match_z(d, &data)),
                moves,
                track: None,
            }
        };
        // Blocks of symbols are detected at the coherently refined
        // frequency and timing, single symbols where the sync pattern put them.
        let soft_sets = |corr: &Corr,
                         coherent: &Corr,
                         sets: &[(usize, bool)]|
         -> Vec<(usize, [f32; NSYM])> {
            sets.iter()
                .map(|&(b, w)| {
                    let mut d =
                        Self::soft_bits(if b > 1 && b != ROBUST { coherent } else { corr }, b, w);
                    if self.options.scramble {
                        let mut r = 0x9E37_79B9_7F4A_7C15u64;
                        for x in d.iter_mut() {
                            r ^= r << 13;
                            r ^= r >> 7;
                            r ^= r << 17;
                            if r & 1 == 1 {
                                *x = -*x;
                            }
                        }
                    }
                    (b + 10 * w as usize, d)
                })
                .collect()
        };
        // Quick: one symbol at a time, plain and weighted, small budget.
        let quick = self.options.max_moves.min(QUICK_MOVES);
        let corr = Self::correlate(&y, p[0], p[1], p[2], p[3]);
        let pc = Self::refine_coherent(&y, &p);
        let coherent = Self::correlate(&y, pc[0], pc[1], pc[2], pc[3]);
        let first = soft_sets(&corr, &coherent, &QUICK_SETS);
        for (set, d) in &first {
            if let Some((bits, moves)) = self.fano_try(*set, d, quick) {
                if skip.contains(&bits) {
                    return None;
                }
                let hit = hit_of(&p, best, &corr, &first, bits, *set, moves, Aid::None, None);
                if hit.z1 >= Z1_MIN && Self::credible(&hit) {
                    return Some(hit);
                }
            }
        }
        if !deep {
            return None;
        }
        // A transmitter still warming up drifts along a curve, and the
        // straight fit then settles beside the signal: search frequency,
        // drift and bow together, and keep the result if the sync pattern
        // fits better.
        let (mut corr, mut coherent, mut softs) = (corr, coherent, Vec::new());
        if best >= self.options.sync_deep {
            let mut q_best = (best, p);
            for bow in [-3.0, -1.5, 0.0, 1.5, 3.0] {
                for kd in -3..=3 {
                    for kf in -4..=4 {
                        let q = [p[0] + kf as f64 * 0.3, p[1], p[2] + kd as f64, bow];
                        let sc = score_of(&q);
                        if sc > q_best.0 {
                            q_best = (sc, q);
                        }
                    }
                }
            }
            if q_best.0 > best + 0.02 {
                let (mut sc, mut q) = q_best;
                climb(&mut q, &mut sc, 0, &[-0.15, -0.07, 0.07, 0.15]);
                climb(&mut q, &mut sc, 2, &[-0.5, -0.25, 0.25, 0.5]);
                climb(&mut q, &mut sc, 3, &[-0.75, -0.4, 0.4, 0.75]);
                climb(&mut q, &mut sc, 1, &[-2.0, -1.0, 1.0, 2.0]);
                climb(
                    &mut q,
                    &mut sc,
                    0,
                    &[-0.05, -0.03, -0.015, 0.015, 0.03, 0.05],
                );
                (p, best) = (q, sc);
                corr = Self::correlate(&y, p[0], p[1], p[2], p[3]);
                let pc = Self::refine_coherent(&y, &p);
                coherent = Self::correlate(&y, pc[0], pc[1], pc[2], pc[3]);
            }
            softs = soft_sets(&corr, &coherent, &self.options.blocks);
            for (set, d) in &softs {
                if let Some((bits, moves)) = self.fano_try(*set, d, self.options.max_moves) {
                    if skip.contains(&bits) {
                        return None;
                    }
                    let hit = hit_of(&p, best, &corr, &softs, bits, *set, moves, Aid::None, None);
                    if hit.z1 >= Z1_MIN && Self::credible(&hit) {
                        return Some(hit);
                    }
                }
            }
        }
        if softs.is_empty() {
            softs = first;
        }
        // A clear signal that still does not decode may wander in
        // frequency in a way no line or curve fits (a transmitter warming
        // up): follow it piece by piece and try again.
        if best >= FOLLOW_MIN {
            if let Some((track, score)) = Self::follow(&y, &p, best) {
                let followed = Self::correlate_along(&y, p[0], p[1], |i| track[i]);
                let again = soft_sets(&followed, &followed, &self.options.blocks);
                for (set, d) in &again {
                    if let Some((bits, moves)) = self.fano_try(*set, d, self.options.max_moves) {
                        if skip.contains(&bits) {
                            return None;
                        }
                        let mut hit = hit_of(
                            &p,
                            score,
                            &followed,
                            &again,
                            bits,
                            *set,
                            moves,
                            Aid::None,
                            None,
                        );
                        if hit.z1 >= Z1_MIN && Self::credible(&hit) {
                            hit.track = Some(track);
                            return Some(hit);
                        }
                    }
                }
            }
        }
        // Not decodable alone: is it a message heard before?
        if !known.is_empty() {
            let mut top = (f32::MIN, 0usize, 0usize);
            let mut second = f32::MIN;
            for (k, (bits, data)) in known.iter().enumerate() {
                if skip.contains(bits) {
                    continue;
                }
                let mut zk = f32::MIN;
                let mut bk = 0;
                for (block, d) in &softs {
                    let z = Self::match_z(d, data);
                    if z > zk {
                        zk = z;
                        bk = *block;
                    }
                }
                if zk > top.0 {
                    second = top.0;
                    top = (zk, k, bk);
                } else if zk > second {
                    second = zk;
                }
            }
            if top.0 >= self.options.history_z && top.0 - second >= 1.5 {
                return Some(hit_of(
                    &p,
                    best,
                    &corr,
                    &softs,
                    known[top.1].0,
                    top.2,
                    0,
                    Aid::History,
                    Some(top.0),
                ));
            }
        }
        None
    }

    /// Noise power in one tone correlation, from the spectrogram: the
    /// time-averaged power of each bin, and the value 30% of the way up
    /// the sorted bins of the band (bins with no signal in them).
    fn noise_floor(spec: &[f32], steps: usize) -> f32 {
        let (lo, hi) = (NFFT / 2 - 190, NFFT / 2 + 190);
        let mut mean: Vec<f32> = (lo..hi)
            .map(|k| (0..steps).map(|t| spec[t * NFFT + k].powi(2)).sum::<f32>() / steps as f32)
            .collect();
        mean.sort_by(|a, b| a.total_cmp(b));
        // A spectrogram bin sums 256 samples at 375 Hz, a tone correlation
        // 32 samples at an eighth of the rate: 1/64 of the power.
        mean[mean.len() * 3 / 10] / 64.0
    }

    /// Signal-to-noise ratio in 2500 Hz: mean power in the tones sent, less
    /// the noise in one correlation, over the noise in 2500 Hz.
    fn snr(c: &Corr, symbols: &[u8; NSYM], noise: f32) -> f32 {
        let sig: f32 = c
            .iter()
            .zip(symbols)
            .map(|(r, &m)| r[m as usize].norm_sqr())
            .sum::<f32>()
            / NSYM as f32;
        let noise = noise.max(1e-30);
        let ratio = (sig / noise - 1.0).max(1e-3);
        // Noise in one correlation is the noise in 46.875/32 Hz.
        10.0 * (ratio * (NARROW_RATE / SPS_N as f64 / 2500.0) as f32).log10()
    }

    /// Remove a decoded signal from the wide baseband.
    fn subtract(z: &mut [C32], hit: &Hit) {
        let c = &hit.cand;
        let wave = match &hit.track {
            Some(track) => protocol::waveform_along(&hit.symbols, c.f0, track, SPS, BB_RATE),
            None => protocol::waveform(&hit.symbols, c.f0, c.drift, c.bow, SPS, BB_RATE),
        };
        let start = c.t0.round() as isize;
        let n = wave.len();
        // Complex amplitude: the product with the conjugate waveform,
        // smoothed over about a symbol and a half (two running means).
        let mut prod = vec![C32::new(0.0, 0.0); n];
        for k in 0..n {
            let i = start + k as isize;
            if i >= 0 && (i as usize) < z.len() {
                prod[k] = z[i as usize] * wave[k].conj();
            }
        }
        const W: usize = 192;
        let smooth = |x: &[C32]| -> Vec<C32> {
            let mut acc = vec![C32::new(0.0, 0.0); x.len() + 1];
            for (k, v) in x.iter().enumerate() {
                acc[k + 1] = acc[k] + v;
            }
            (0..x.len())
                .map(|k| {
                    let (a, b) = (k.saturating_sub(W / 2), (k + W / 2).min(x.len()));
                    (acc[b] - acc[a]) / (b - a) as f32
                })
                .collect()
        };
        let amp = smooth(&smooth(&prod));
        for k in 0..n {
            let i = start + k as isize;
            if i >= 0 && (i as usize) < z.len() {
                z[i as usize] -= amp[k] * wave[k];
            }
        }
    }

    /// Decode one period. `audio` is 12 kHz samples from the two-minute
    /// boundary (shorter input is zero-padded). `slot` numbers the period;
    /// with it, messages heard in earlier periods are looked for again.
    pub fn decode_period(
        &self,
        audio: &[f32],
        slot: Option<i64>,
        session: &mut Session,
    ) -> Vec<Decode> {
        let mut z = self.baseband(&audio[..audio.len().min(N_AUDIO)]);
        let known: Vec<(u64, [u8; NSYM])> = if self.options.history && slot.is_some() {
            session
                .known
                .keys()
                .map(|&bits| (bits, protocol::encode(bits)))
                .collect()
        } else {
            Vec::new()
        };
        let mut known = known;
        if self.options.decoys > 0 {
            let n = self.options.decoys;
            // Test aid: messages nobody sent (calls starting with Q), to
            // count how often the history search accepts one.
            let mut s = 0x9E37_79B9_7F4A_7C15u64 ^ slot.unwrap_or(0) as u64;
            for _ in 0..n {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                let l = |k: u64, m: u64| (b'A' + ((s >> k) % m) as u8) as char;
                let call = format!(
                    "Q{}{}{}{}{}",
                    l(3, 26),
                    (s >> 9) % 10,
                    l(13, 26),
                    l(19, 26),
                    l(25, 26)
                );
                let grid = format!(
                    "{}{}{}{}",
                    l(31, 18),
                    l(37, 18),
                    (s >> 43) % 10,
                    (s >> 47) % 10
                );
                if let Some(bits) = protocol::pack_type1(
                    &call,
                    &grid,
                    [20, 23, 30, 33, 37][((s >> 51) % 5) as usize],
                ) {
                    known.push((bits, protocol::encode(bits)));
                }
            }
        }
        let mut seen: HashSet<u64> = HashSet::new();
        let mut hits: Vec<(Hit, u8)> = Vec::new();
        let mut noise = 0f32;
        for pass in 1..=self.options.max_passes {
            let (spec, steps) = self.spectrogram(&z);
            if pass == 1 {
                noise = Self::noise_floor(&spec, steps);
            }
            let cands = self.candidates(&spec, steps);
            let mut spectrum = z.clone();
            self.bb_fft.process(&mut spectrum);
            // A quick try of every candidate; the expensive tries only when
            // that finds nothing more (what it finds is subtracted, and the
            // next round searches again).
            let run = |deep: bool| -> Vec<Hit> {
                cands
                    .par_iter()
                    .filter_map(|c| self.try_candidate(&spectrum, c, noise, deep, &known, &seen))
                    .collect()
            };
            let mut found = run(false);
            if found.iter().all(|h| seen.contains(&h.bits)) {
                found = run(true);
            }
            let mut new = 0;
            // Strongest first, so a message found twice keeps its best copy.
            found.sort_by(|a, b| b.cand.score.total_cmp(&a.cand.score));
            for hit in found {
                if !seen.insert(hit.bits) {
                    continue;
                }
                Self::subtract(&mut z, &hit);
                hits.push((hit, pass as u8));
                new += 1;
            }
            if new == 0 {
                break;
            }
        }
        // Unpack in order of confidence so type 3 messages find the
        // callsigns of this period's type 2 messages.
        let mut out = Vec::new();
        for (hit, _) in hits.iter().filter(|(h, _)| h.aid == Aid::None) {
            let _ = protocol::unpack(hit.bits, &mut session.hash);
        }
        for (hit, pass) in &hits {
            let Some(message) = protocol::unpack(hit.bits, &mut session.hash) else {
                continue;
            };
            if let Some(s) = slot {
                if !message.text.starts_with('Q') {
                    session.known.insert(hit.bits, s);
                }
            }
            let c = &hit.cand;
            out.push(Decode {
                message,
                bits: hit.bits,
                snr_db: hit.snr_db,
                dt_s: (c.t0 / BB_RATE - protocol::NOMINAL_START_S) as f32,
                freq_hz: CENTER_HZ + c.f0 + 1.5 * BAUD,
                drift_hz: c.drift as f32,
                pass: *pass,
                aid: hit.aid,
                block: hit.block,
                sync: c.score,
                z: hit.z,
                z1: hit.z1,
                zmin: hit.zmin,
                moves: hit.moves,
            });
        }
        if let Some(s) = slot {
            // Forget stations not heard for two hours.
            session.known.retain(|_, last| s - *last <= 60);
        }
        out.sort_by(|a, b| a.freq_hz.total_cmp(&b.freq_hz));
        out
    }
}
