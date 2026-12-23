//! Mode S PPM demodulator (magnitude domain).
//!
//! 1090 MHz PPM at 1 Mbps: each 1 µs bit cell carries a 0.5 µs pulse in
//! the first half (bit 1) or second half (bit 0). Frames start with an
//! 8 µs preamble: pulses at 0, 1.0, 3.5, 4.5 µs, quiet elsewhere.
//!
//! Works at any sample rate of 2 MS/s and up, in three stages:
//!
//! 1. **Screen** (every sample, vectorized): at two sub-sample phases,
//!    the preamble's pulse energy minus half its quiet energy (box
//!    filter rows, a few adds per sample) must reach [`SCREEN_SNR`]
//!    times the noise floor. Only local maxima of that statistic are
//!    kept, so a preamble yields one candidate instead of a run of them
//!    and the samples inside a strong reply don't each become one.
//! 2. **Gate** (per candidate): every timing pass, at the start sample
//!    that puts its phase within half a sample of the candidate's peak,
//!    applies the exact preamble gates: the same statistic
//!    ([`PASS_SNR`]) and the pulse/quiet contrast, which tolerates one
//!    damaged pulse or quiet slot (an overlapping reply, a clipped
//!    edge).
//! 3. **Decode** (best gate first): bits are decided from the power at
//!    each half-bit centre; formats the CRC layer cannot accept are
//!    dropped after five bits, unsure starts after sixteen; extended
//!    squitters failing parity get a soft repair of their least certain
//!    bits ([`crate::frame::soft_repair_es`]); then the CRC layer
//!    ([`crate::frame`]) confirms. Only parity-valid frames are emitted.
//!
//! The noise floor is a robust estimate (a low percentile of short
//! chunk means), not the mean power: on a busy channel the mean is
//! dominated by the replies themselves.

use crate::frame::{AdsbFrame, FrameValidator};
use num_complex::Complex;

/// Preamble length in µs.
const PREAMBLE_US: usize = 8;
/// Pulse starts within the preamble, in half-µs units.
const PREAMBLE_PULSES: [usize; 4] = [0, 2, 7, 9];
/// Quiet half-µs slots within the preamble (between/after pulses).
const PREAMBLE_QUIET: [usize; 6] = [1, 3, 5, 11, 13, 15];
/// Preamble contrast: the weakest pulse must exceed this multiple of the
/// strongest quiet slot, or (one damaged slot allowed) the second
/// weakest pulse this multiple of the second strongest quiet slot.
const PULSE_QUIET_RATIO: f32 = 0.5;
/// Long frame length in bits (DF >= 16).
const LONG_BITS: usize = 112;
const SHORT_BITS: usize = 56;
/// Half-µs slots in a long frame including the preamble.
const FRAME_SLOTS: usize = (PREAMBLE_US + LONG_BITS) * 2;
/// Screen and gate statistic: (pulse energy - quiet energy / 2) / 4 per
/// sample, over the noise floor (pure noise averages 0.25; a reply at
/// SNR s about s). Frames need ~8 dB to pass CRC; 3.0 keeps those and
/// lets ~0.2% of noise samples through on quiet RF.
const SCREEN_SNR: f32 = 3.0;
const PASS_SNR: f32 = 3.0;
/// Screen candidates must be the largest screen value within this many
/// samples either side.
const PEAK_RADIUS: usize = 3;
/// A preamble inside a decoded frame needs this multiple of that frame's
/// screen value to start a frame of its own (an overlapping stronger
/// reply); anything weaker is the frame's own data.
const OVERLAP_RATIO: f32 = 2.0;
/// Mean bit confidence over the first 16 bits a start with a damaged
/// preamble needs before the rest of the frame is decided (noise
/// decodes average ~0.5, real replies ~0.8 and up).
const DAMAGED_MIN_CONFIDENCE: f32 = 0.5;
/// Least certain bits the soft repair tries in pairs.
const WEAK_BITS: usize = 12;
/// Noise floor: chunk length (samples) and the percentile of chunk
/// means taken as the floor, with the bias of that percentile for
/// Gaussian noise (chunk means ~ Gamma(32)/32: 5th pct ≈ 0.728).
const NOISE_CHUNK: usize = 32;
const NOISE_PCT: f32 = 0.05;
const NOISE_PCT_BIAS: f32 = 0.728;
/// Screen work is done in strips this long so the rows stay in cache.
const STRIP: usize = 4096;
/// Sub-sample phases the screen evaluates.
const SCREEN_PHASES: usize = 2;
/// Most taps a slot integral can need (slot width + 1, up to 7 samples
/// per half µs, i.e. 14 MS/s at fractional rates).
const MAX_TAPS: usize = 8;

/// (offset, weight) taps of a slot integral.
#[derive(Clone, Copy, Default)]
struct Taps {
    n: u8,
    off: [u32; MAX_TAPS],
    w: [f32; MAX_TAPS],
}

impl Taps {
    /// Integral over [start, start + len) of the sample-held power
    /// (sample j holds over [j, j+1)), as taps relative to sample 0.
    fn integral(start: f64, len: f64) -> Self {
        let end = start + len;
        let mut t = Taps::default();
        let mut j = start.floor();
        while j < end - 1e-9 && (t.n as usize) < MAX_TAPS {
            let w = (end.min(j + 1.0) - start.max(j)) as f32;
            if w > 1e-6 {
                t.off[t.n as usize] = j as u32;
                t.w[t.n as usize] = w;
                t.n += 1;
            }
            j += 1.0;
        }
        t
    }

    #[inline]
    fn eval(&self, p: &[f32]) -> f32 {
        let mut s = 0.0;
        for k in 0..self.n as usize {
            s += p[self.off[k] as usize] * self.w[k];
        }
        s
    }
}

/// How a timing pass reads its half-µs slots.
#[derive(Clone, Copy)]
enum Kind {
    /// Even integer samples per µs: slot = sum of `half` samples (gates
    /// and bits).
    Integer { half: usize },
    /// 2 MS/s sub-sample grid: slot = |lerp(x[j], x[j+1], frac)|². These
    /// grids add the frames whose pulses straddle two samples.
    Lerp { frac: f32 },
    /// Non-integer (or odd) samples per µs, e.g. 2.4 MS/s: gates
    /// integrate the held power over each slot, bits compare the power
    /// interpolated at each half-bit centre (the slot integral splits a
    /// boundary-straddling sample across both halves and flips bits at
    /// adverse phases; the centre is always inside its pulse).
    Fractional,
}

struct Pass {
    kind: Kind,
    /// Sub-sample timing phase (fraction of a sample).
    frac: f64,
    /// Fractional: the 4 pulse then 6 quiet slot integrals.
    gate: [Taps; 10],
    /// Fractional, slots of at most 3 taps (rates up to ~4 MS/s): the
    /// same taps zero-padded so the gate is straight-line code.
    gate3: Option<[[(u32, f32); 3]; 10]>,
    /// Fractional: (offset, weight of offset+1) at each half-bit centre.
    centers: Vec<(u32, f32)>,
    /// Samples a long / short frame spans on this pass.
    long_len: usize,
    short_len: usize,
    /// Absolute sample before which this pass doesn't start a frame
    /// (set past the end of the last frame it decoded).
    next_free: u64,
}

/// A timing pass at one start sample that passed the preamble gates.
#[derive(Clone, Copy, Default)]
struct Look {
    /// Gate statistic (per sample).
    stat: f32,
    /// Mean pulse power (per sample), for the reported signal level.
    pulses: f32,
    start: usize,
    pass: u8,
    /// All four pulses clear the quiet slots (no damaged slot).
    clean: bool,
}

pub struct PpmDemod {
    /// Samples per half µs.
    hf: f64,
    passes: Vec<Pass>,
    /// Screen phases: per phase, (box row, offset) of the 4 pulse and 6
    /// quiet slots.
    screen: Vec<[(usize, u32); 10]>,
    /// Box-filter row definitions (taps of one half-µs slot at a phase).
    box_taps: Vec<Taps>,
    /// Power (|x|²) carry buffer across process() calls.
    power: Vec<f32>,
    /// Complex carry buffer (only kept when a Lerp pass needs it).
    iq: Vec<Complex<f32>>,
    keep_iq: bool,
    /// Scratch: box rows, the screen strip, candidates.
    rows: Vec<Vec<f32>>,
    strip: Vec<f32>,
    cands: Vec<(usize, f32, u8)>,
    peaks: Vec<(usize, f32, u8)>,
    pub(crate) validator: FrameValidator,
    noise: f32,
    noise_init: bool,
    chunk_means: Vec<f32>,
    /// Input sample rate (for the 12 MHz MLAT tick conversion).
    input_rate: f64,
    /// Absolute count of samples already drained from `power` — the stream
    /// index of `power[0]`. A frame at buffer position `pos` is at absolute
    /// sample `base_samples + pos`, giving a monotonic per-frame receive time.
    base_samples: u64,
    /// Samples a long frame spans (plus interpolation margin).
    frame_samples: usize,
    /// End (absolute sample) of the latest decoded frame and the screen
    /// value of its preamble (see [`OVERLAP_RATIO`]).
    busy_until: u64,
    busy_level: f32,
}

impl PpmDemod {
    /// Full effort: every timing phase (16 at fractional rates, the
    /// on-grid stream plus seven ⅛-sample grids at 2 MS/s).
    pub fn new(input_rate: f64) -> Result<Self, String> {
        Self::with_phases(input_rate, &[0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875])
    }

    /// `fracs` selects the interpolated timing grids decoded besides
    /// the on-grid one at 2 MS/s; at fractional rates one phase or none
    /// selects 8 passes, more select 16.
    pub fn with_phases(input_rate: f64, fracs: &[f32]) -> Result<Self, String> {
        let spu = input_rate / 1e6;
        if spu < 2.0 {
            return Err(format!(
                "Mode S needs at least 2 samples per µs; {input_rate} S/s gives {spu}"
            ));
        }
        // Non-integer (or odd) samples/µs runs the fractional-slot path:
        // 2.4 MS/s — the RTL-SDR's best rate — works natively.
        let fractional =
            (spu - spu.round()).abs() > 1e-9 || !(spu.round() as usize).is_multiple_of(2);
        let hf = spu / 2.0;
        if hf.ceil() as usize + 1 > MAX_TAPS {
            return Err(format!(
                "Mode S at {input_rate} S/s: rates above 14 MS/s aren't supported"
            ));
        }
        let mk = |kind: Kind, frac: f64, len_of: &dyn Fn(usize) -> usize| Pass {
            kind,
            frac,
            gate: [Taps::default(); 10],
            gate3: None,
            centers: Vec::new(),
            long_len: len_of(LONG_BITS),
            short_len: len_of(SHORT_BITS),
            next_free: 0,
        };
        let mut passes = Vec::new();
        if fractional {
            let npass: usize = if fracs.len() <= 1 { 8 } else { 16 };
            for k in 0..npass {
                let frac = k as f64 / npass as f64;
                let mut p = mk(Kind::Fractional, frac, &|bits| {
                    (((PREAMBLE_US + bits) * 2) as f64 * hf) as usize
                });
                for (n, &s) in PREAMBLE_PULSES.iter().chain(&PREAMBLE_QUIET).enumerate() {
                    p.gate[n] = Taps::integral(frac + s as f64 * hf, hf);
                }
                if p.gate.iter().all(|t| t.n <= 3) {
                    let mut g3 = [[(0u32, 0f32); 3]; 10];
                    for (d, t) in g3.iter_mut().zip(&p.gate) {
                        for (k, slot) in d.iter_mut().enumerate().take(t.n as usize) {
                            *slot = (t.off[k], t.w[k]);
                        }
                    }
                    p.gate3 = Some(g3);
                }
                // Half-bit centres in the same held-sample frame as the
                // gate integrals (sample j's value sits at j + 0.5).
                p.centers = (0..FRAME_SLOTS)
                    .map(|s| {
                        let pos = frac + (s as f64 + 0.5) * hf - 0.5;
                        let s0 = pos.floor();
                        (s0 as u32, (pos - s0) as f32)
                    })
                    .collect();
                passes.push(p);
            }
        } else {
            let half = spu.round() as usize / 2;
            passes.push(mk(Kind::Integer { half }, 0.0, &|bits| {
                (PREAMBLE_US + bits) * 2 * half
            }));
            if half == 1 {
                // Grids are only decoded at screened peaks, so even the
                // live effort affords quarter-sample steps.
                let live = [0.25f32, 0.5, 0.75];
                let fracs = if fracs.len() <= 1 { &live[..] } else { fracs };
                for &frac in fracs {
                    passes.push(mk(Kind::Lerp { frac }, frac as f64, &|bits| {
                        (PREAMBLE_US + bits) * 2
                    }));
                }
            }
        }
        let keep_iq = passes.iter().any(|p| matches!(p.kind, Kind::Lerp { .. }));

        // Screen phases: evenly spaced sub-sample phases; each slot edge
        // is rounded to the nearest phase row.
        let nphase = SCREEN_PHASES;
        let box_taps: Vec<Taps> = (0..nphase)
            .map(|g| Taps::integral(g as f64 / nphase as f64, hf))
            .collect();
        let screen = (0..nphase)
            .map(|k| {
                let mut v = [(0usize, 0u32); 10];
                for (n, &s) in PREAMBLE_PULSES.iter().chain(&PREAMBLE_QUIET).enumerate() {
                    let start = k as f64 / nphase as f64 + s as f64 * hf;
                    let mut off = start.floor();
                    let mut ph = ((start - off) * nphase as f64).round() as usize;
                    if ph == nphase {
                        ph = 0;
                        off += 1.0;
                    }
                    v[n] = (ph, off as u32);
                }
                v
            })
            .collect();

        let frame_samples = (FRAME_SLOTS as f64 * hf).ceil() as usize + MAX_TAPS + 2;
        Ok(Self {
            hf,
            passes,
            screen,
            rows: vec![Vec::new(); box_taps.len()],
            box_taps,
            power: Vec::new(),
            iq: Vec::new(),
            keep_iq,
            strip: Vec::new(),
            cands: Vec::new(),
            peaks: Vec::new(),
            validator: FrameValidator::new(),
            noise: 1e-12,
            noise_init: false,
            chunk_means: Vec::new(),
            input_rate,
            base_samples: 0,
            frame_samples,
            busy_until: 0,
            busy_level: 0.0,
        })
    }

    /// Monotonic 12 MHz sample-clock tick for absolute sample `abs`.
    /// Beast MLAT counter convention.
    fn tick(&self, abs: u64) -> u64 {
        ((abs as f64 / self.input_rate) * 12_000_000.0) as u64
    }

    /// Robust noise floor from `power[..n]`: a low percentile of short
    /// chunk means, smoothed across calls.
    fn update_noise(&mut self, n: usize) {
        self.chunk_means.clear();
        for c in self.power[..n].chunks_exact(NOISE_CHUNK) {
            self.chunk_means
                .push(c.iter().sum::<f32>() / NOISE_CHUNK as f32);
        }
        if self.chunk_means.is_empty() {
            return;
        }
        let k = ((self.chunk_means.len() - 1) as f32 * NOISE_PCT) as usize;
        let (_, v, _) = self
            .chunk_means
            .select_nth_unstable_by(k, |a, b| a.total_cmp(b));
        let est = (*v / NOISE_PCT_BIAS).max(1e-12);
        if !self.noise_init {
            self.noise = est;
            self.noise_init = true;
        } else {
            // ~0.25 s time constant regardless of block size.
            let a = (n as f64 / (self.input_rate * 0.25)).min(1.0) as f32;
            self.noise += a * (est - self.noise);
        }
    }

    /// Slot `s` value of an Integer or Lerp pass at buffer position `i`.
    #[inline]
    fn grid_slot(power: &[f32], iq: &[Complex<f32>], kind: Kind, i: usize, s: usize) -> f32 {
        match kind {
            Kind::Integer { half } => {
                let b = i + s * half;
                power[b..b + half].iter().sum()
            }
            Kind::Lerp { frac } => {
                let j = i + s;
                (iq[j] * (1.0 - frac) + iq[j + 1] * frac).norm_sqr()
            }
            Kind::Fractional => unreachable!("fractional slots use the gate taps"),
        }
    }

    /// Bit-decision value of half-bit slot `s` (counted from the
    /// preamble start).
    #[inline]
    fn bit_slot(power: &[f32], iq: &[Complex<f32>], pass: &Pass, i: usize, s: usize) -> f32 {
        match pass.kind {
            Kind::Fractional => {
                let (o, f) = pass.centers[s];
                let j = i + o as usize;
                power[j] * (1.0 - f) + power[j + 1] * f
            }
            kind => Self::grid_slot(power, iq, kind, i, s),
        }
    }

    /// Per-sample slot width (samples) the gate compares against.
    #[inline]
    fn slot_width(&self, pass: &Pass) -> f32 {
        match pass.kind {
            Kind::Integer { half } => half as f32,
            Kind::Lerp { .. } => 1.0,
            Kind::Fractional => self.hf as f32,
        }
    }

    /// Screen `[0, end)` into `self.cands`: (position, screen value, best
    /// phase) for every position whose best screen phase passes.
    fn screen_candidates(&mut self, end: usize) {
        self.cands.clear();
        // Rows are read up to the last preamble slot's offset past a
        // strip's end.
        let span = (PREAMBLE_US as f64 * 2.0 * self.hf).ceil() as usize + MAX_TAPS;
        // Statistic: pulse energy minus half the quiet energy (4 - 3 = 1
        // noise unit on pure noise; a reply keeps most of its pulse
        // energy even when one quiet slot is hit by an overlapping one).
        let thr = 4.0 * SCREEN_SNR * self.noise * self.hf as f32;
        let mut s0 = 0;
        while s0 < end {
            let len = STRIP.min(end - s0);
            let need = len + span;
            // Box rows for this strip: row g[j] = slot integral starting
            // at s0 + j + g/nphase.
            for (row, taps) in self.rows.iter_mut().zip(&self.box_taps) {
                row.clear();
                let o0 = s0 + taps.off[0] as usize;
                let w0 = taps.w[0];
                row.extend(self.power[o0..o0 + need].iter().map(|&p| w0 * p));
                for k in 1..taps.n as usize {
                    let (o, w) = (s0 + taps.off[k] as usize, taps.w[k]);
                    for (r, &p) in row.iter_mut().zip(&self.power[o..o + need]) {
                        *r += w * p;
                    }
                }
            }
            self.strip.clear();
            self.strip.resize(len, f32::MIN);
            let strip = &mut self.strip[..len];
            for ph in &self.screen {
                let r = |n: usize| {
                    let (row, off) = ph[n];
                    let b = off as usize;
                    &self.rows[row][b..b + len]
                };
                let (p0, p1, p2, p3) = (r(0), r(1), r(2), r(3));
                let (q0, q1, q2, q3, q4, q5) = (r(4), r(5), r(6), r(7), r(8), r(9));
                for t in 0..len {
                    let pulses = (p0[t] + p1[t]) + (p2[t] + p3[t]);
                    let quiet = (q0[t] + q1[t]) + (q2[t] + q3[t]) + (q4[t] + q5[t]);
                    let v = pulses - 0.5 * quiet;
                    strip[t] = if v > strip[t] { v } else { strip[t] };
                }
            }
            for (t, &v) in self.strip.iter().enumerate() {
                if v >= thr {
                    // Which phase won (recomputed only for candidates, so
                    // the strip loop above stays vectorized).
                    let mut best = 0u8;
                    let mut bv = f32::MIN;
                    for (k, ph) in self.screen.iter().enumerate() {
                        let x = |n: usize| self.rows[ph[n].0][ph[n].1 as usize + t];
                        let pv = (x(0) + x(1)) + (x(2) + x(3))
                            - 0.5 * ((x(4) + x(5)) + (x(6) + x(7)) + (x(8) + x(9)));
                        if pv > bv {
                            bv = pv;
                            best = k as u8;
                        }
                    }
                    self.cands.push((s0 + t, v, best));
                }
            }
            s0 += len;
        }
    }

    /// `self.peaks` = the candidates that are the largest screen value
    /// within [`PEAK_RADIUS`] samples (ties: the earliest).
    fn keep_peaks(&mut self) {
        self.peaks.clear();
        let c = &self.cands;
        let mut lo = 0;
        for (k, &(i, v, _)) in c.iter().enumerate() {
            while c[lo].0 + PEAK_RADIUS < i {
                lo += 1;
            }
            let mut j = lo;
            let mut is_max = true;
            while j < c.len() && c[j].0 <= i + PEAK_RADIUS {
                if j != k && (c[j].1 > v || (c[j].1 == v && j < k)) {
                    is_max = false;
                    break;
                }
                j += 1;
            }
            if is_max {
                self.peaks.push(c[k]);
            }
        }
    }

    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<AdsbFrame> {
        self.power.extend(input.iter().map(|x| x.norm_sqr()));
        if self.keep_iq {
            self.iq.extend_from_slice(input);
        }
        let mut out = Vec::new();
        if self.power.len() < self.frame_samples + NOISE_CHUNK {
            return out;
        }
        let end = self.power.len() - self.frame_samples;
        self.update_noise(end);
        self.screen_candidates(end);
        self.keep_peaks();

        let noise = self.noise;
        let mut found: Vec<(u64, AdsbFrame)> = Vec::new();
        let mut bytes = [0u8; 14];
        let mut looks = [Look::default(); 16];
        let peaks = std::mem::take(&mut self.peaks);
        for &(i, sv, phase) in &peaks {
            let abs = self.base_samples + i as u64;
            if abs < self.busy_until && sv < self.busy_level * OVERLAP_RATIO {
                continue;
            }
            // The peak's start time; each pass looks once, at the start
            // sample that puts its phase within half a sample of it.
            let t0 = i as f64 + phase as f64 / SCREEN_PHASES as f64;
            let (power, iq) = (&self.power[..], &self.iq[..]);
            let mut nlook = 0;
            for (pi, pass) in self.passes.iter().enumerate() {
                // ceil without a libm call (x > -1 here).
                let x = t0 - 0.5 - pass.frac;
                let fl = (x + 1.0) as i64 - 1;
                let start = if (fl as f64) < x { fl + 1 } else { fl };
                if start < 0 || start as usize >= end {
                    continue;
                }
                let start = start as usize;
                if self.base_samples + (start as u64) < pass.next_free {
                    continue;
                }
                let mut v = [0f32; 10];
                let w = &power[start..];
                match (pass.kind, &pass.gate3) {
                    (Kind::Fractional, Some(g3)) => {
                        for (o, g) in v.iter_mut().zip(g3) {
                            *o = w[g[0].0 as usize] * g[0].1
                                + w[g[1].0 as usize] * g[1].1
                                + w[g[2].0 as usize] * g[2].1;
                        }
                    }
                    (Kind::Fractional, None) => {
                        for (o, t) in v.iter_mut().zip(&pass.gate) {
                            *o = t.eval(w);
                        }
                    }
                    (kind, _) => {
                        for (o, &s) in v
                            .iter_mut()
                            .zip(PREAMBLE_PULSES.iter().chain(&PREAMBLE_QUIET))
                        {
                            *o = Self::grid_slot(power, iq, kind, start, s);
                        }
                    }
                }
                let width = self.slot_width(pass);
                let pulse_sum = (v[0] + v[1]) + (v[2] + v[3]);
                let quiet_sum = (v[4] + v[5]) + (v[6] + v[7]) + (v[8] + v[9]);
                let stat = (pulse_sum - 0.5 * quiet_sum) / width;
                if stat < 4.0 * PASS_SNR * noise {
                    continue;
                }
                let mut pv = [v[0], v[1], v[2], v[3]];
                let mut qv = [v[4], v[5], v[6], v[7], v[8], v[9]];
                pv.sort_unstable_by(|a, b| a.total_cmp(b));
                qv.sort_unstable_by(|a, b| b.total_cmp(a));
                let clean = pv[0] >= qv[0] * PULSE_QUIET_RATIO;
                if !clean && pv[1] < qv[1] * PULSE_QUIET_RATIO {
                    continue;
                }
                looks[nlook] = Look {
                    stat,
                    pulses: pulse_sum / 4.0 / width,
                    start,
                    pass: pi as u8,
                    clean,
                };
                nlook += 1;
            }
            // Decode the best-aligned looks first.
            looks[..nlook].sort_unstable_by(|a, b| b.stat.total_cmp(&a.stat));
            for look in &looks[..nlook] {
                let (pi, i) = (look.pass as usize, look.start);
                let pass = &self.passes[pi];
                let at = self.base_samples + i as u64;
                if at < pass.next_free {
                    continue;
                }
                let data = PREAMBLE_US * 2;
                let mut margin = [0f32; LONG_BITS];
                let bit = |k: usize, margin: &mut [f32; LONG_BITS]| -> u8 {
                    let first = Self::bit_slot(power, iq, pass, i, data + 2 * k);
                    let second = Self::bit_slot(power, iq, pass, i, data + 2 * k + 1);
                    margin[k] = (first - second).abs() / (first + second).max(1e-20);
                    (first > second) as u8
                };
                let df = (0..5).fold(0u8, |v, k| (v << 1) | bit(k, &mut margin));
                // Formats the CRC layer can never accept are skipped here
                // (address-overlaid ones need a known aircraft).
                if !self.validator.could_accept(df) {
                    continue;
                }
                let nbits = if df >= 16 { LONG_BITS } else { SHORT_BITS };
                bytes[0] = df;
                for k in 5..16 {
                    bytes[k / 8] = (bytes[k / 8] << 1) | bit(k, &mut margin);
                }
                if !look.clean && margin[..16].iter().sum::<f32>() / 16.0 < DAMAGED_MIN_CONFIDENCE {
                    continue;
                }
                for k in 16..nbits {
                    bytes[k / 8] = (bytes[k / 8] << 1) | bit(k, &mut margin);
                }
                if nbits == LONG_BITS && (df == 17 || df == 18) {
                    crate::frame::soft_repair_es(&mut bytes, &margin, WEAK_BITS);
                }
                let frame_len = if nbits == LONG_BITS {
                    pass.long_len
                } else {
                    pass.short_len
                };
                let level = 10.0 * look.pulses.max(1e-12).log10();
                let got = self
                    .validator
                    .validate(&bytes[..nbits / 8], level, at as usize);
                for (p, f) in self.validator.released.drain(..) {
                    push_unique(&mut found, p as u64, f, self.frame_samples);
                }
                if let Some(frame) = got {
                    push_unique(&mut found, at, frame, self.frame_samples);
                    let frame_end = at + frame_len as u64;
                    self.passes[pi].next_free = frame_end;
                    if frame_end > self.busy_until {
                        self.busy_until = frame_end;
                        self.busy_level = sv;
                    }
                }
            }
        }
        self.peaks = peaks;

        found.sort_by_key(|(p, _)| *p);
        let noise_db = self.noise_dbfs();
        out.extend(found.into_iter().map(|(p, mut f)| {
            f.rx_ticks_12mhz = self.tick(p);
            f.noise_dbfs = noise_db;
            f
        }));

        // Keep the unscanned tail for the next call.
        self.power.drain(..end);
        if self.keep_iq {
            self.iq.drain(..end);
        }
        self.base_samples += end as u64;
        out
    }

    pub fn noise_dbfs(&self) -> f32 {
        10.0 * self.noise.max(1e-12).log10()
    }
}

/// Merge a decode unless an equal-bytes frame was already found nearby
/// (legitimate repeats of identical messages are many frame-lengths
/// apart; nearby equal frames are the same reply on another pass).
fn push_unique(found: &mut Vec<(u64, AdsbFrame)>, pos: u64, f: AdsbFrame, span: usize) {
    let dup = found
        .iter()
        .any(|(p, g)| g.bytes == f.bytes && p.abs_diff(pos) < span as u64);
    if !dup {
        found.push((pos, f));
    }
}
