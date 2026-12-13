//! HFDL burst demodulator: LMS equalizer trained on the T segments plus
//! decision-directed carrier tracking (see PROVENANCE.md).
//!
//! Hunt: differential correlation against the 127-chip A sequence (CFO-
//! immune); the correlation phase gives the per-symbol carrier rotation,
//! A1→A2 coherent phases refine it, the coherent correlation sign
//! resolves the global π ambiguity. M1 is matched against all 8 cyclic
//! shifts to learn the rate/slot setting. Data segments are demodulated
//! with the phase re-estimated at every 15-symbol T training segment;
//! per-symbol scrambler π flips are removed before Gray soft demod.

use crate::fec::{self, Setting, SETTINGS};
use num_complex::Complex;
use std::f32::consts::PI;
use xng_dsp::viterbi::Viterbi;

pub const SYMBOL_RATE: f64 = 1_800.0;
/// Differential A1 correlation that starts a lock. 0.4 until the
/// repetition gate and the no-skip-on-failure rule made false locks cheap
/// and harmless; 0.3 catches weaker preambles.
const CORR_A1: f32 = 0.3;
/// Coherent M1 match that accepts a lock on its own (as before).
const M1_GATE: f32 = 0.2;
/// Weaker M1 matches are accepted when the 135 preamble T symbols that
/// follow also match: real bursts score T >= 0.4 on the off-air capture,
/// noise locks mostly < 0.07 (0.10 keeps every weak frame of the sweep).
const M1_WEAK: f32 = 0.15;
const T_GATE: f32 = 0.10;
/// Expected sign of the differential product of A chips j-1 and j
/// (+1 same bit, -1 bit change); index 0 unused.
const A_DIFF_SIGN: [f32; 127] = {
    let a = fec::A_BITS.as_bytes();
    let mut out = [0.0f32; 127];
    let mut j = 1;
    while j < 127 {
        out[j] = if a[j] != a[j - 1] { -1.0 } else { 1.0 };
        j += 1;
    }
    out
};
/// Burst equalizer and decision-directed carrier loop. Retuned on the
/// 6661 kHz KuupaOrk capture (weak 300 bps downlinks at 2-3 dB) and
/// checked on the 21931 kHz sigidwiki capture: the old 7 taps / mu 0.10 /
/// loop gains 0.08 and 0.002 tracked noise on weak bursts (EVM on the
/// embedded T segments fell to ~0.5 dB and every CRC failed although the
/// preamble matched cleanly). A shorter, slower equalizer and a quieter
/// carrier loop decode 19 bursts there instead of 15 (dumphfdl 18) and
/// the same 26 on 21931 kHz. Plateau, not a knife edge: loop gains
/// 0.02-0.04 and 0.0002-0.0005 give the same counts on both.
const EQ_TAPS: usize = 5;
const EQ_MU: f32 = 0.06;
const CARR_KP: f32 = 0.04;
const CARR_KF: f32 = 0.0005;
const PREAMBLE_SYMS: usize = 127 + 127 + 127 + 15 + 135;

pub struct Burst {
    pub bps: u32,
    /// The burst filled a double slot (the M1 sequence says which).
    pub double_slot: bool,
    pub payload: Vec<u8>,
    /// Coded symbols corrected by the Viterbi decoder (HFDL-5): Hamming
    /// distance from the received hard decisions to the chosen codeword.
    pub fec_corrected: u32,
    /// Carrier frequency offset of this burst, Hz (HFDL-5). Derived from
    /// the recovered per-symbol carrier rotation `theta` at the symbol
    /// rate: f = theta * SYMBOL_RATE / 2π. Measured, never fabricated.
    pub freq_skew_hz: f32,
    /// Burst SNR estimate, dB (HFDL-5). Measured as the ratio of mean
    /// equalized-symbol power to the residual error power on the KNOWN T
    /// training symbols (an EVM-derived SNR): 10·log10(S/N). Set only
    /// when training symbols were actually processed.
    pub snr_db: Option<f32>,
}

enum State {
    Hunt,
    /// A1 found at this absolute position (first A1 symbol center).
    Collect { a1_pos: f64, theta: f32, needed_syms: Option<(Setting, usize)> },
}

/// Symbol-spaced LMS feed-forward equalizer (VERIFY-5: as-built this crate
/// runs `EQ_TAPS` (5) SYMBOL-spaced taps, with the delay line
/// advanced one sample per symbol. dumphfdl instead runs liquid's eqlms_cccf
/// with 15 T/2-spaced taps because its input is matched-filtered at 2
/// samples/symbol; ours is not, so the two tap counts are not comparable —
/// they describe different sample geometries. Trains on the known T training
/// symbols, output at the symbol instant.)
struct Lms {
    w: Vec<Complex<f32>>,
    x: Vec<Complex<f32>>,
    pos: usize,
    mu: f32,
}

impl Lms {
    fn new(taps: usize, mu: f32) -> Self {
        // Identity initialization (unit center tap): the equalizer starts
        // as a pass-through of the symbol-center sample — exactly the
        // pre-equalizer behavior — and training can only improve on it.
        // (dumphfdl initializes as a lowpass instead, but its input is
        // matched-filtered at 2 samples/symbol; ours is not.)
        let mut w = vec![Complex::new(0.0f32, 0.0); taps];
        w[taps / 2] = Complex::new(1.0, 0.0);
        Self { w, x: vec![Complex::new(0.0, 0.0); taps], pos: 0, mu }
    }

    fn push(&mut self, s: Complex<f32>) {
        self.pos = (self.pos + 1) % self.x.len();
        self.x[self.pos] = s;
    }

    /// Equalizer output for the current window.
    fn exec(&self) -> Complex<f32> {
        let n = self.x.len();
        let mut y = Complex::new(0.0f32, 0.0);
        for k in 0..n {
            y += self.w[k] * self.x[(self.pos + n - k) % n];
        }
        y
    }

    /// One LMS step toward reference `d` given output `y`.
    fn step(&mut self, d: Complex<f32>, y: Complex<f32>) {
        let n = self.x.len();
        let e = d - y;
        let energy: f32 =
            self.x.iter().map(|v| v.norm_sqr()).sum::<f32>().max(1e-9);
        let g = self.mu / energy;
        for k in 0..n {
            let xk = self.x[(self.pos + n - k) % n];
            self.w[k] += g * e * xk.conj();
        }
    }
}

/// Preamble detections since they were last taken, for the link counters:
/// the repeated A sequence found, then the M1 sequence matched or not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DemodCounts {
    pub a2_found: u32,
    pub m1_found: u32,
    pub m1_not_found: u32,
}

pub struct HfdlDemod {
    pub counts: DemodCounts,
    sps: f64,
    buf: Vec<Complex<f32>>,
    start_abs: f64,
    cursor: f64,
    state: State,
    level: f32,
    viterbi: Viterbi,
    rep: RepGate,
    /// Same detector at half the lag: a steady tone or carrier repeats at
    /// every lag, the A sequence only at 127 symbols. Without this contrast
    /// a quiet channel with a carrier in it passed the gate on 14% of samples.
    rep_half: RepGate,
}

/// Running A1/A2 repetition detector. The preamble sends the 127-chip A
/// sequence twice back to back, so a window of 127 symbols correlates
/// with the next 127 symbols whatever the carrier offset, multipath or
/// data rate. The sums slide by one sample in O(1); the full differential
/// A correlation (the expensive matched test) only runs where this
/// normalized repetition is above `REP_GATE`, i.e. near real preambles
/// instead of at every noise sample.
struct RepGate {
    lag: usize,
    /// Absolute sample index the sums describe (window start), if valid.
    at: Option<u64>,
    r: Complex<f64>,
    e1: f64,
    e2: f64,
    steps: u32,
}

/// Normalized repetition |R|/sqrt(E1 E2) a window must reach before the
/// A correlator runs. Noise sits near 1/sqrt(847) ~ 0.035; a burst at
/// SNR s peaks near s/(1+s) at the A1 start (0.5 at 0 dB, 0.24 at -5 dB)
/// and falls off linearly over +-847 samples. 0.10-0.20 decode the same
/// frames on the off-air sweep; 0.15 halves the correlator calls of 0.10.
const REP_GATE: f64 = 0.15;
/// How far the 127-symbol repetition must exceed the 63-symbol one (a
/// steady tone repeats at every lag, a preamble only at 127 symbols).
/// 0.08 halved the hunt CPU but lost a weak 21928 kHz burst; 0 keeps it.
const REP_CONTRAST: f64 = 0.0;
/// The A correlator runs on every 4th sample that passes the gate: its
/// peak is about a symbol (6.7 samples) wide, and the peak search after a
/// crossing finds the exact start. 4 decodes the same frames as 1 at
/// about 70% of the 6-channel CPU; 5 and 6 start losing weak frames.
const HUNT_DEC: u64 = 4;

impl RepGate {
    fn metric(&mut self, buf: &[Complex<f32>], start_abs: u64, n: u64) -> Option<f64> {
        let l = self.lag;
        let rel = n.checked_sub(start_abs)? as usize;
        if rel + 2 * l >= buf.len() {
            return None;
        }
        let term = |i: usize| -> (Complex<f64>, f64, f64) {
            let a = buf[i];
            let b = buf[i + l];
            let p = a * b.conj();
            (
                Complex::new(p.re as f64, p.im as f64),
                a.norm_sqr() as f64,
                b.norm_sqr() as f64,
            )
        };
        match self.at {
            Some(m) if m + 1 == n && self.steps < 8192 && rel >= 1 => {
                let (pa, a1, a2) = term(rel - 1);
                let (pb, b1, b2) = term(rel - 1 + l);
                self.r += pb - pa;
                self.e1 += b1 - a1;
                self.e2 += b2 - a2;
                self.steps += 1;
            }
            Some(m) if m == n => {}
            _ => {
                self.r = Complex::new(0.0, 0.0);
                self.e1 = 0.0;
                self.e2 = 0.0;
                for i in rel..rel + l {
                    let (p, a1, a2) = term(i);
                    self.r += p;
                    self.e1 += a1;
                    self.e2 += a2;
                }
                self.steps = 0;
            }
        }
        self.at = Some(n);
        let den = (self.e1.max(0.0) * self.e2.max(0.0)).sqrt();
        if den <= 1e-30 {
            return Some(0.0);
        }
        // sqrt of norm_sqr (one sqrtsd), not norm() (libm hypot).
        Some(self.r.norm_sqr().sqrt() / den)
    }
}

impl HfdlDemod {
    pub fn new(channel_rate: f64) -> Self {
        Self {
            counts: DemodCounts::default(),
            sps: channel_rate / SYMBOL_RATE,
            buf: Vec::new(),
            start_abs: 0.0,
            cursor: 0.0,
            state: State::Hunt,
            level: 0.0,
            // 133-output first in each coded pair, as off-air validation
            // showed for Aero; confirmed for HFDL against the sigidwiki
            // 21931 kHz capture (171-first yields no valid FCS).
            viterbi: Viterbi::new(7, 0o133, 0o171),
            rep_half: RepGate {
                lag: (63.0 * channel_rate / SYMBOL_RATE).round() as usize,
                at: None,
                r: Complex::new(0.0, 0.0),
                e1: 0.0,
                e2: 0.0,
                steps: 0,
            },
            rep: RepGate {
                lag: (127.0 * channel_rate / SYMBOL_RATE).round() as usize,
                at: None,
                r: Complex::new(0.0, 0.0),
                e1: 0.0,
                e2: 0.0,
                steps: 0,
            },
        }
    }

    fn sample(&self, abs_pos: f64) -> Option<Complex<f32>> {
        let rel = abs_pos - self.start_abs;
        if rel < 0.0 {
            return None;
        }
        let i = rel.floor() as usize;
        if i + 1 >= self.buf.len() {
            return None;
        }
        let frac = (rel - i as f64) as f32;
        Some(self.buf[i] * (1.0 - frac) + self.buf[i + 1] * frac)
    }

    /// Differential correlation of the A sequence at `pos` (first symbol
    /// center): returns (metric, per-symbol rotation).
    fn a_diff_correlate(&self, pos: f64) -> Option<(f32, f32)> {
        // Hot path: run at nearly every sample while hunting. Indexing and
        // interpolation are done inline (truncation instead of floor, no
        // per-call allocation, hardware sqrt instead of hypot): this one
        // function was ~90% of the HFDL CPU.
        let rel0 = pos - self.start_abs;
        if rel0 < 0.0 {
            return None;
        }
        let last = rel0 + 126.0 * self.sps;
        if last as usize + 1 >= self.buf.len() {
            return None;
        }
        let buf = &self.buf[..];
        let at = |t: f64| -> Complex<f32> {
            let i = t as usize;
            let f = (t - i as f64) as f32;
            let a = buf[i];
            a + (buf[i + 1] - a) * f
        };
        let mut corr = Complex::new(0.0f32, 0.0);
        let mut norm = 0.0f32;
        let mut prev = at(rel0);
        for j in 1..127 {
            let s = at(rel0 + j as f64 * self.sps);
            let d = s * prev.conj();
            prev = s;
            // Expected differential: ±1 depending on bit change.
            corr += d * A_DIFF_SIGN[j];
            norm += (d.re * d.re + d.im * d.im).sqrt();
        }
        // No per-point consistency gate here: at fractional samples per
        // symbol, some symbol-spaced samples interpolate across phase
        // transitions and legitimately dip to ~0. False locks are caught
        // by the metric threshold and the M1 confirmation stage.
        if norm < 1e-9 {
            return None;
        }
        Some((corr.norm() / norm, corr.arg()))
    }

    /// Coherent correlation against a ±1 sequence with rotation `theta`
    /// per symbol from `pos`. Returns the complex correlation.
    /// Joint A1+A2 coherent search over timing and carrier. The hunt's
    /// differential estimate of the per-symbol rotation is unreliable on
    /// weak or faded bursts (seen 1.78 rad/symbol on a burst whose real
    /// offset was ~0.07), and the coherent M1/T checks and the A1->A2
    /// refinement in `finish` (which aliases at 2*pi/127) cannot recover
    /// from it. A1 and A2 are the same 127 chips back to back, so their
    /// 254 symbols are one coherent reference: maximize its magnitude over
    /// +-3 samples and +-0.26 rad/symbol (+-75 Hz), coarse then fine.
    fn coarse_refine(&self, pos: f64, theta0: f32) -> (f64, f32) {
        let a = fec::bits_of(fec::A_BITS);
        let mut z = [Complex::new(0.0f32, 0.0); 254];
        // Magnitude of the 254-symbol sum rotated by th per symbol.
        let score = |z: &[Complex<f32>; 254], th: f32| -> f32 {
            let step = Complex::from_polar(1.0, -th);
            let mut ph = Complex::new(1.0f32, 0.0);
            let mut acc = Complex::new(0.0f32, 0.0);
            for v in z.iter() {
                acc += v * ph;
                ph *= step;
            }
            acc.norm()
        };
        let fill = |z: &mut [Complex<f32>; 254], p: f64| -> bool {
            for (j, zj) in z.iter_mut().enumerate() {
                match self.sample(p + j as f64 * self.sps) {
                    Some(v) => *zj = if a[j % 127] == 1 { -v } else { v },
                    None => return false,
                }
            }
            true
        };
        // Coarse carrier at the hunt's timing: 0.02 rad/symbol steps (the
        // main lobe half-width is 2*pi/254 = 0.025).
        if !fill(&mut z, pos) {
            return (pos, theta0);
        }
        let mut coarse = (0.0f32, 0.0f32);
        for k in -13..=13 {
            let th = k as f32 * 0.02;
            let v = score(&z, th);
            if v > coarse.0 {
                coarse = (v, th);
            }
        }
        // Then timing and fine carrier together around it.
        let mut best = (0.0f32, pos, coarse.1);
        for i in -3..=3 {
            let p = pos + i as f64;
            if !fill(&mut z, p) {
                continue;
            }
            for k in -2..=2 {
                let th = coarse.1 + k as f32 * 0.005;
                let v = score(&z, th);
                if v > best.0 {
                    best = (v, p, th);
                }
            }
        }
        (best.1, best.2)
    }

    fn coherent(&self, pos: f64, bits: &[u8], theta: f32) -> Option<Complex<f32>> {
        self.coherent_with_energy(pos, bits, theta).map(|(c, _)| c)
    }

    /// Coherent correlation plus a scale-invariant quality metric in
    /// 0..1 (|corr| normalized by the window's signal energy) — gates
    /// must not depend on absolute signal amplitude (off-air captures
    /// are far below the synthetic unit level).
    fn coherent_with_energy(
        &self,
        pos: f64,
        bits: &[u8],
        theta: f32,
    ) -> Option<(Complex<f32>, f32)> {
        let mut corr = Complex::new(0.0f32, 0.0);
        let mut energy = 0.0f32;
        for (j, &b) in bits.iter().enumerate() {
            let s = self.sample(pos + j as f64 * self.sps)?;
            energy += s.norm_sqr();
            let derot = s * Complex::from_polar(1.0, -theta * j as f32);
            corr += if b == 1 { -derot } else { derot };
        }
        let metric = corr.norm() / (energy * bits.len() as f32).sqrt().max(1e-12);
        Some((corr, metric))
    }

    /// Coherent A1 fit: over a fine timing grid around `pos`, take the
    /// per-symbol phases of the 127 known BPSK chips (sign removed),
    /// unwrap, and fit residual ≈ a + b·k weighted by sample energy.
    /// The minimum-cost grid point yields timing and per-symbol CFO (b)
    /// jointly — the same coherent preamble sync that recovered the VDL2
    /// XID bursts, and unlike the A1→A2 dphi refinement it has no
    /// 2π/127-per-symbol aliasing.
    fn a1_fit(&self, pos: f64, theta0: f32) -> Option<(f64, f32)> {
        let a = fec::bits_of(fec::A_BITS);
        let mut best: Option<(f32, f64, f32)> = None;
        // Symbol-denominated search (floored at the old ±4-sample width
        // so the 12 kS/s path is unchanged): the trigger's peak width in
        // samples scales with the channel rate (same lesson as VDL2).
        let half = (0.6 * self.sps).max(4.0);
        let mut t = -half;
        while t <= half {
            let cand = pos + t;
            t += 0.25;
            if cand < self.start_abs {
                continue;
            }
            let mut r = vec![0.0f32; 127];
            let mut w = vec![0.0f32; 127];
            let mut prev = 0.0f32;
            for k in 0..127 {
                let s = self.sample(cand + k as f64 * self.sps)?;
                let sign = if a[k] == 1 { -1.0f32 } else { 1.0 };
                // Remove the expected per-symbol rotation estimate so the
                // unwrap only has to track the residual.
                let mut ph = (s * Complex::from_polar(sign, -theta0 * k as f32)).arg();
                while ph - prev > PI {
                    ph -= 2.0 * PI;
                }
                while ph - prev < -PI {
                    ph += 2.0 * PI;
                }
                prev = ph;
                r[k] = ph;
                w[k] = s.norm_sqr();
            }
            let sw: f32 = w.iter().sum();
            if sw < 1e-12 {
                continue;
            }
            let kbar = w.iter().enumerate().map(|(k, &wk)| wk * k as f32).sum::<f32>() / sw;
            let rbar = w.iter().zip(&r).map(|(&wk, &rk)| wk * rk).sum::<f32>() / sw;
            let mut num = 0.0f32;
            let mut den = 0.0f32;
            for k in 0..127 {
                let dk = k as f32 - kbar;
                num += w[k] * dk * (r[k] - rbar);
                den += w[k] * dk * dk;
            }
            if den < 1e-12 {
                continue;
            }
            let b = num / den;
            let aoff = rbar - b * kbar;
            let mut cost = 0.0f32;
            for (k, (&wk, &rk)) in w.iter().zip(&r).enumerate() {
                let e = rk - aoff - b * k as f32;
                cost += wk * e * e;
            }
            cost /= sw;
            if best.map(|(c, _, _)| cost < c).unwrap_or(true) {
                best = Some((cost, cand, theta0 + b));
            }
        }
        best.map(|(_, p, th)| (p, th))
    }

    /// Position in `[pos, pos + win]` (whole-sample steps from `pos`) where
    /// the A1/A2 repetition metric peaks, from fresh sliding sums. None when
    /// the buffer does not reach two A sequences past the window yet.
    fn rep_peak(&self, pos: f64, win: usize) -> Option<f64> {
        let l = self.rep.lag;
        let rel0 = pos - self.start_abs;
        if rel0 < 0.0 {
            return None;
        }
        let rel0 = rel0 as usize;
        if rel0 + win + 2 * l + 1 >= self.buf.len() {
            return None;
        }
        let b = &self.buf;
        let term = |i: usize| {
            let p = b[i] * b[i + l].conj();
            (p.re as f64, p.im as f64, b[i].norm_sqr() as f64, b[i + l].norm_sqr() as f64)
        };
        let (mut rr, mut ri, mut e1, mut e2) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        for i in rel0..rel0 + l {
            let (a, c, d, e) = term(i);
            rr += a;
            ri += c;
            e1 += d;
            e2 += e;
        }
        let mut best = (-1.0f64, 0usize);
        for k in 0..=win {
            if k > 0 {
                let (a, c, d, e) = term(rel0 + k - 1);
                let (a2, c2, d2, e2n) = term(rel0 + k - 1 + l);
                rr += a2 - a;
                ri += c2 - c;
                e1 += d2 - d;
                e2 += e2n - e;
            }
            let den = e1.max(0.0) * e2.max(0.0);
            if den > 1e-30 {
                // Compare squared metrics: no sqrt per position.
                let m2 = (rr * rr + ri * ri) / den;
                if m2 > best.0 {
                    best = (m2, k);
                }
            }
        }
        Some(pos + best.1 as f64)
    }

    fn hunt(&mut self) -> Option<(f64, f32)> {
        // The repetition gate looks two A sequences (254 symbols) ahead.
        let span = (2 * self.rep.lag) as f64 + 2.0 * self.sps;
        let end_abs = self.start_abs + self.buf.len() as f64 - span - 2.0;
        while self.cursor < end_abs {
            let pos = self.cursor;
            self.cursor += 1.0;
            // The repetition gate replaces the old per-sample power gate
            // (one sample over 4x a low-quantile floor), which passed
            // almost every noise sample and still rejected some weak
            // preamble samples. Slide its sums every sample (O(1)).
            let n = pos.max(0.0) as u64;
            let start = self.start_abs as u64;
            let rep = self.rep.metric(&self.buf, start, n);
            let half = self.rep_half.metric(&self.buf, start, n).unwrap_or(0.0);
            match rep {
                Some(m) if m >= REP_GATE && m >= half + REP_CONTRAST => {}
                _ => continue,
            }
            if n % HUNT_DEC != 0 {
                continue;
            }
            if let Some((metric, theta)) = self.a_diff_correlate(pos) {
                if metric > CORR_A1 {
                    // The first sample over the threshold is usually not
                    // the A1 start: the differential peak has a rising edge
                    // tens of samples wide and sidelobes (multipath, the
                    // tail of an earlier burst) hundreds of samples ahead
                    // of it. Locking there (and refining only +-2 samples)
                    // failed M1 and the hunt skipped past the real start,
                    // losing strong bursts. Take the highest peak over the
                    // next ~120 symbols instead (short of A2, 127 symbols
                    // on), then +-0.5 sample around it.
                    let win = (120.0 * self.sps).round() as usize;
                    // The repetition metric peaks at the A1 start (A1 against
                    // A2) and is O(1) per sample, so profile it over the
                    // window and run the A correlator only within +-96
                    // samples of its peak (every 3rd sample, then +-2): the
                    // same lock as scanning all ~800 positions at a tenth of
                    // the correlator calls.
                    let Some(rep_peak) = self.rep_peak(pos, win) else {
                        // Not buffered yet: retry this crossing later.
                        self.cursor = pos;
                        return None;
                    };
                    let mut best = (metric, pos);
                    let mut k = -96.0f64;
                    while k <= 96.0 {
                        let c = rep_peak + k;
                        k += 3.0;
                        if c < pos {
                            continue;
                        }
                        if let Some((m, _)) = self.a_diff_correlate(c) {
                            if m > best.0 {
                                best = (m, c);
                            }
                        }
                    }
                    let coarse = best.1;
                    for d in [-2.0f64, -1.0, 1.0, 2.0] {
                        if let Some((m, _)) = self.a_diff_correlate(coarse + d) {
                            if m > best.0 {
                                best = (m, coarse + d);
                            }
                        }
                    }
                    // Past the window: the next hunt starts after it.
                    self.cursor = self.cursor.max(pos + win as f64);
                    self.cursor = self.cursor.max(best.1 + 1.0);
                    // If the peak is A2 (A1 faded or missed), step back.
                    let lag = 127.0 * self.sps;
                    if best.1 - lag >= self.start_abs {
                        if let Some((m, _)) = self.a_diff_correlate(best.1 - lag) {
                            if m > 0.7 * best.0 && m > CORR_A1 {
                                best = (m, best.1 - lag);
                            }
                        }
                    }
                    let centre = best.1;
                    for k in [-0.5f64, 0.5] {
                        if let Some((m, _)) = self.a_diff_correlate(centre + k) {
                            if m > best.0 {
                                best = (m, centre + k);
                            }
                        }
                    }
                    let (_, theta2) = self.a_diff_correlate(best.1).unwrap_or((0.0, theta));
                    // Coherent joint timing/CFO refinement over the whole
                    // A1 (the differential peak is broad; a ~3-sample
                    // timing error nulls the coherent M1 correlation at
                    // 6.67 samples/symbol, and the differential CFO
                    // estimate is noisy).
                    if let Some(fit) = self.a1_fit(best.1, theta2) {
                        return Some(fit);
                    }
                    return Some((best.1, theta2));
                }
            }
        }
        None
    }

    /// Demodulate the whole burst once enough samples are buffered.
    fn finish(&mut self, a1_pos: f64, theta0: f32, s: Setting) -> Option<Burst> {
        let a = fec::bits_of(fec::A_BITS);
        let t = fec::bits_of(fec::T_BITS);
        let m = fec::bits_of(fec::M_BITS);

        // Refine carrier: coherent A1/A2 phases 127 symbols apart.
        let c1 = self.coherent(a1_pos, &a, theta0)?;
        let c2 = self.coherent(a1_pos + 127.0 * self.sps, &a, theta0)?;
        let dphi = (c2 * c1.conj()).arg();
        let theta = theta0 + dphi / 127.0;
        // Global π ambiguity: sign of the coherent correlation.
        let c1r = self.coherent(a1_pos, &a, theta)?;
        let flip = if c1r.re < 0.0 { -1.0f32 } else { 1.0 };
        let phase = (c1r * flip).arg();
        // Mean symbol amplitude from the A correlation, for normalizing
        // the equalizer input to a unit constellation.
        let amp = (c1r.norm() / 127.0).max(1e-9);

        // Verify M1 with the refined carrier (sanity).
        let m1_pos = a1_pos + 254.0 * self.sps;
        let m1_bits: Vec<u8> = (0..127).map(|j| m[(s.m1_shift + j) % 127]).collect();
        let (_, m1_metric) = self.coherent_with_energy(m1_pos, &m1_bits, theta)?;
        if m1_metric < 0.2 {
            return None;
        }

        // Walk the burst with a symbol-spaced LMS equalizer (VERIFY-5:
        // EQ_TAPS SYMBOL-spaced taps — not dumphfdl's 15 T/2-spaced taps, which
        // assume a 2-sample/symbol matched-filtered input we do not run):
        // CFO is removed by derotating with theta relative to
        // a1_pos; the equalizer absorbs the constant phase, the global pi
        // flip (its training references include `flip`), and multipath
        // ISI. It trains on the 9 preamble T segments and retrains on
        // every embedded T segment, which replaces the previous per-T
        // phase re-estimation.
        // Remove CFO ramp, constant phase, the global pi flip, and the
        // amplitude — the equalizer then starts from a unit constellation
        // and the identity-initialized taps are already correct. `extra`
        // carries the decision-directed carrier correction: the A1→A2
        // theta refinement aliases at ±pi/127 per symbol, so a residual
        // rotation of up to ~0.025 rad/symbol can survive it (observed on
        // synthetic bursts); the DD loop below tracks it out.
        let derot_at = |this: &Self, p: f64, extra: f32| -> Option<Complex<f32>> {
            let y = this.sample(p)?;
            let rel = ((p - a1_pos) / this.sps) as f32;
            Some(y * Complex::from_polar(flip / amp, -theta * rel - phase - extra))
        };
        let mut eq = Lms::new(EQ_TAPS, EQ_MU);
        // Decision-directed 2nd-order carrier loop (per symbol), applied
        // to the equalizer input.
        let mut carr_ph = 0.0f32;
        let mut carr_fr = 0.0f32;
        // Symbol-spaced (T-spaced) taps with the decision at the window
        // center: the delay line runs EQ_TAPS/2 symbols ahead of the symbol
        // being decided.
        let seg0 = a1_pos + (127.0 * 2.0 + 127.0 + 15.0) * self.sps;
        let mut tap_pos = seg0 - (EQ_TAPS / 2) as f64 * self.sps;
        for _ in 0..EQ_TAPS {
            eq.push(derot_at(self, tap_pos, carr_ph)?);
            tap_pos += self.sps;
        }

        let step = std::f32::consts::TAU / (1u32 << s.bps_per_sym) as f32;
        // EVM-based SNR accumulators (HFDL-5): on KNOWN T training symbols,
        // the reference is the unit BPSK point `d`, so |d|^2 is the signal
        // power and |y-d|^2 the residual (noise + ISI + carrier-loop)
        // power. Accumulated only when `measure` is set, so convergence-era
        // preamble training is excluded — see below.
        let mut sig_pow = 0.0f64;
        let mut err_pow = 0.0f64;
        // Process one symbol: window already contains the lookahead;
        // exec, train (known T bit) or slice (data), update the carrier
        // loop, push the next sample. `measure` gates EVM accumulation to
        // post-convergence training symbols.
        let mut symbol = |this: &Self,
                          eq: &mut Lms,
                          tap_pos: &mut f64,
                          train: Option<u8>,
                          measure: bool|
         -> Option<Complex<f32>> {
            let y = eq.exec();
            let perr = match train {
                Some(bit) => {
                    let d = Complex::new(if bit == 1 { -1.0 } else { 1.0 }, 0.0);
                    eq.step(d, y);
                    if measure {
                        sig_pow += d.norm_sqr() as f64;
                        err_pow += (y - d).norm_sqr() as f64;
                    }
                    (y * d.conj()).arg()
                }
                None => {
                    // Phase error to the nearest constellation point.
                    let ang = y.arg();
                    ang - (ang / step).round() * step
                }
            };
            carr_fr += CARR_KF * perr;
            carr_ph += carr_fr + CARR_KP * perr;
            eq.push(derot_at(this, *tap_pos, carr_ph)?);
            *tap_pos += this.sps;
            Some(y)
        };

        // Train over the 9 preamble T segments (135 known BPSK symbols).
        // EVM is NOT measured here: the equalizer/carrier loop are still
        // converging, so the residual would understate the steady-state SNR.
        for _ in 0..9 {
            for &tb in t.iter() {
                symbol(self, &mut eq, &mut tap_pos, Some(tb), false)?;
            }
        }

        let flips = fec::scramble_flips(s.data_segments() * 30);
        let m_levels = 1u32 << s.bps_per_sym;
        let mut soft: Vec<f32> = Vec::with_capacity(s.chips());
        let mut data_idx = 0usize;
        for _ in 0..s.data_segments() {
            for _ in 0..30 {
                let y = symbol(self, &mut eq, &mut tap_pos, None, false)?;
                let y = if flips[data_idx] == 1 { -y } else { y };
                data_idx += 1;
                // Per-bit soft decisions over the Gray ring, from the
                // squared Euclidean distances (amplitude included: a
                // faded or noise-dominated symbol near the origin gives
                // a small value instead of a confident +-1).
                for bit in 0..s.bps_per_sym {
                    soft.push(gray_soft_euclid(y, m_levels, bit));
                }
            }
            // Retrain on the embedded T segment; measure EVM here — the
            // equalizer is converged and these are KNOWN reference symbols.
            for &tb in t.iter() {
                symbol(self, &mut eq, &mut tap_pos, Some(tb), true)?;
            }
        }

        // Deinterleave → (rate-1/4 average) → Viterbi → LSB-first bytes.
        let deleaved = fec::deinterleave(&soft, &s);
        let vit_in: Vec<f32> = if s.rate_quarter {
            deleaved.chunks_exact(2).map(|p| (p[0] + p[1]) / 2.0).collect()
        } else {
            deleaved
        };
        let bits = self.viterbi.decode(&vit_in);
        // FEC-corrected-bit count (HFDL-5): re-encode the decoded bits and
        // count how many received coded symbols disagree with the chosen
        // codeword — i.e. the Hamming distance from the received hard
        // decisions to the nearest valid convolutional codeword, which is
        // exactly the number of channel symbols the Viterbi corrected.
        let recoded = self.viterbi.encode(&bits);
        let fec_corrected = recoded
            .iter()
            .zip(vit_in.iter())
            .filter(|(&c, &y)| (c == 1) != (y > 0.0))
            .count() as u32;
        let payload: Vec<u8> = bits
            .chunks(8)
            .map(|c| c.iter().enumerate().fold(0u8, |b, (i, &v)| b | (v << i)))
            .collect();

        // Carrier frequency offset (HFDL-5): the recovered per-symbol
        // carrier rotation is the acquisition estimate `theta` plus the
        // steady-state decision-directed loop frequency `carr_fr` (rad/
        // symbol). Convert to Hz at the symbol rate: f = rate * rad / 2π.
        // This is the actual rotation the demod removed — measured, not
        // assumed. `theta` is referenced to a1_pos so it already excludes
        // the +1440 Hz subcarrier (removed upstream by the DDC/derotation).
        let cfo_rad_per_sym = theta + carr_fr;
        let freq_skew_hz =
            (cfo_rad_per_sym as f64 * SYMBOL_RATE / std::f64::consts::TAU) as f32;

        // EVM-based SNR (HFDL-5): S/N over the post-convergence embedded T
        // training symbols. Only emitted when such symbols were processed
        // (every setting has data segments, so this is always populated on
        // a completed burst); otherwise left None rather than fabricated.
        let snr_db = if sig_pow > 0.0 && err_pow > 0.0 {
            Some(10.0 * (sig_pow / err_pow).log10() as f32)
        } else {
            None
        };

        Some(Burst { bps: s.bps, double_slot: s.double_slot, payload, fec_corrected, freq_skew_hz, snr_db })
    }

    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<Burst> {
        if self.counts.a2_found > 1 << 30 {
            // Nobody is reading them.
            self.counts = DemodCounts::default();
        }
        self.buf.extend_from_slice(input);
        for x in input {
            self.level += 1e-4 * (x.norm_sqr() - self.level);
        }
        let mut out = Vec::new();
        loop {
            match std::mem::replace(&mut self.state, State::Hunt) {
                State::Hunt => match self.hunt() {
                    Some((a1_pos, theta)) => {
                        self.counts.a2_found += 1;
                        #[cfg(feature = "demod-debug")]
                        eprintln!("DBG hunt: a1 at {a1_pos:.1}, theta {theta:.5}");
                        self.state = State::Collect { a1_pos, theta, needed_syms: None };
                    }
                    None => break,
                },
                State::Collect { mut a1_pos, mut theta, mut needed_syms } => {
                    // Detect M1 once the preamble region is buffered.
                    if needed_syms.is_none() {
                        // Through the 135 preamble T symbols (validation below).
                        let m1_end = a1_pos + (PREAMBLE_SYMS as f64 + 4.0) * self.sps;
                        if self.sample(m1_end).is_none() {
                            self.state = State::Collect { a1_pos, theta, needed_syms };
                            break;
                        }
                        let m = fec::bits_of(fec::M_BITS);
                        (a1_pos, theta) = self.coarse_refine(a1_pos, theta);
                        let m1_pos = a1_pos + 254.0 * self.sps;
                        let mut best: Option<(f32, Setting)> = None;
                        #[cfg(feature = "demod-debug")]
                        eprintln!("DBG ref: a1 {a1_pos:.1} theta {theta:.4}");
                        for s in &SETTINGS {
                            let bits: Vec<u8> =
                                (0..127).map(|j| m[(s.m1_shift + j) % 127]).collect();
                            if let Some((_, metric)) = self.coherent_with_energy(m1_pos, &bits, theta) {
                                if best.map(|(b, _)| metric > b).unwrap_or(true) {
                                    best = Some((metric, *s));
                                }
                            }
                        }
                        #[cfg(feature = "demod-debug")]
                        eprintln!("DBG m1: best {:?}", best.map(|(m, s)| (m, s.bps, s.double_slot)));
                        // The 9 preamble T segments (135 known symbols right
                        // after M1 and its 15-symbol tail) confirm marginal M1
                        // matches: a noise lock that squeaks past a low M1
                        // gate would otherwise hold the hunt for a whole
                        // (possibly double-slot) burst. Not required for
                        // clear M1 matches: on multipath the carrier estimate
                        // can drift over the 396 symbols to T.
                        let t_ok = {
                            let t = fec::bits_of(fec::T_BITS);
                            let t9: Vec<u8> = (0..135).map(|j| t[j % 15]).collect();
                            let t_pos = a1_pos + 396.0 * self.sps;
                            self.coherent_with_energy(t_pos, &t9, theta)
                                .map(|(_, mt)| mt)
                                .unwrap_or(0.0)
                        };
                        #[cfg(feature = "demod-debug")]
                        eprintln!("DBG t: {t_ok}");
                        match best {
                            Some((metric, s))
                                if metric > M1_GATE || (metric > M1_WEAK && t_ok > T_GATE) =>
                            {
                                let total = PREAMBLE_SYMS + s.data_segments() * 45;
                                needed_syms = Some((s, total));
                                self.counts.m1_found += 1;
                            }
                            _ => {
                                self.counts.m1_not_found += 1;
                                self.cursor = self.cursor.max(a1_pos + 64.0);
                                self.state = State::Hunt;
                                continue;
                            }
                        }
                    }
                    let (s, total) = needed_syms.unwrap();
                    // +6 symbols: the LMS equalizer looks 3.5 symbols ahead of the
                    // last trained T symbol.
                    let end = a1_pos + (total as f64 + 6.0) * self.sps;
                    if self.sample(end).is_none() {
                        self.state = State::Collect { a1_pos, theta, needed_syms };
                        break;
                    }
                    let fin = self.finish(a1_pos, theta, s);
                    // Rescue (the AIS deep-weak lesson transplanted):
                    // at 4–5 dB the timing and carrier estimates are
                    // noisy enough that the equalizer trains on a
                    // skewed grid and every PDU CRC fails. Re-run the
                    // demod at small timing/carrier offsets and let
                    // the PDU header CRC arbitrate — pure decode-side,
                    // ~20 extra finishes only on bursts that failed.
                    let clean = |b: &Burst| {
                        !crate::pdu::PduParser::strict().parse(&b.payload, b.bps).is_empty()
                    };
                    let fin = match fin {
                        Some(b) if clean(&b) => Some(b),
                        nominal => {
                            let mut chosen = nominal;
                            'rescue: for dt in [-1.0f64, -0.5, 0.5, 1.0] {
                                for dth in [0.0f32, -0.007, 0.007, -0.017, 0.017] {
                                    if let Some(b) =
                                        self.finish(a1_pos + dt, theta + dth, s)
                                    {
                                        if clean(&b) {
                                            chosen = Some(b);
                                            break 'rescue;
                                        }
                                        if chosen.is_none() {
                                            chosen = Some(b);
                                        }
                                    }
                                }
                            }
                            chosen
                        }
                    };
                    #[cfg(feature = "demod-debug")]
                    eprintln!("DBG finish: ok={} ", fin.is_some());
                    let decoded = fin.as_ref().map(clean).unwrap_or(false);
                    #[cfg(feature = "demod-debug")]
                    eprintln!(
                        "DBG result: t={:.2}s bps={} decoded={} snr={:?}",
                        a1_pos / self.sps / SYMBOL_RATE,
                        s.bps,
                        decoded,
                        fin.as_ref().and_then(|b| b.snr_db)
                    );
                    if let Some(b) = fin {
                        #[cfg(feature = "demod-debug")]
                        eprintln!("DBG payload head: {:02X?}", &b.payload[..16.min(b.payload.len())]);
                        out.push(b);
                    }
                    // Skip the burst only when it decoded. A lock that
                    // passed M1 but gave no valid PDU is often noise or a
                    // sidelobe; jumping a whole burst length past it
                    // swallowed real bursts behind it.
                    self.cursor = if decoded { end } else { self.cursor.max(a1_pos + 64.0) };
                    self.state = State::Hunt;
                }
            }
        }
        // Drop consumed samples.
        let active = match &self.state {
            State::Collect { a1_pos, .. } => *a1_pos - 4.0 * self.sps,
            State::Hunt => self.cursor - 4.0 * self.sps,
        };
        let keep_from = (active - self.start_abs).max(0.0) as usize;
        if keep_from > 0 && keep_from <= self.buf.len() {
            self.buf.drain(..keep_from);
            self.start_abs += keep_from as f64;
        }
        out
    }

    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }
}

/// Soft decision for bit position `bit` (MSB first) of a Gray M-PSK
/// symbol `y` on the unit ring: (min distance^2 to a 0-labelled point -
/// min distance^2 to a 1-labelled point) / 4, i.e. +-1 for a clean
/// BPSK point and proportional to amplitude for weak ones (the max-log
/// LLR up to the noise scale, which the Viterbi correlation metric does
/// not need). Clamped at +-3 against impulsive noise.
fn gray_soft_euclid(y: Complex<f32>, m: u32, bit: u32) -> f32 {
    let nbits = m.trailing_zeros();
    let mut d0 = f32::MAX;
    let mut d1 = f32::MAX;
    for n in 0..m {
        let label = n ^ (n >> 1);
        let p = Complex::from_polar(1.0f32, std::f32::consts::TAU * n as f32 / m as f32);
        let d = (y - p).norm_sqr();
        if (label >> (nbits - 1 - bit)) & 1 == 1 {
            d1 = d1.min(d);
        } else {
            d0 = d0.min(d);
        }
    }
    ((d0 - d1) / 4.0).clamp(-3.0, 3.0)
}

#[cfg(test)]
mod lms_tests {
    use super::*;

    #[test]
    fn lms_converges_on_scalar_channel() {
        // Channel = pure rotation+gain (1.46j); BPSK symbols; the eq must
        // converge to y ≈ d within ~100 trained symbols.
        let h = Complex::new(0.0, 1.46f32);
        let mut rng = 0x12345u64;
        let mut bit = || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((rng >> 33) & 1) as u8
        };
        let mut eq = Lms::new(7, 0.10);
        // Prime 7 samples.
        let mut syms: Vec<f32> = Vec::new();
        for _ in 0..7 {
            let b = bit();
            let s = if b == 1 { -1.0 } else { 1.0 };
            syms.push(s);
            eq.push(h * s);
        }
        // The decision corresponds to the window center (3 lookahead).
        let mut errs = Vec::new();
        for n in 0..200 {
            let y = eq.exec();
            let d_sym = syms[syms.len() - 4]; // center of 7-tap window
            let d = Complex::new(d_sym, 0.0);
            eq.step(d, y);
            errs.push((d - y).norm());
            let b = bit();
            let s = if b == 1 { -1.0 } else { 1.0 };
            syms.push(s);
            eq.push(h * s);
            let _ = n;
        }
        let early: f32 = errs[..20].iter().sum::<f32>() / 20.0;
        let late: f32 = errs[180..].iter().sum::<f32>() / 20.0;
        eprintln!("early err {early:.3} late err {late:.3}");
        assert!(late < 0.2, "LMS must converge (late err {late})");
    }
}
