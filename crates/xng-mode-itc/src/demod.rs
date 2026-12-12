//! pi/4-DQPSK burst demodulator.
//!
//! Works on one channel at [`crate::CHANNEL_RATE`]. Every sample, the
//! differential symbols of the last 32 symbol periods are correlated with
//! the unique word's phase steps. The size of that sum finds the burst and
//! its symbol timing; its angle is the carrier offset, which the
//! differential detector sees as a constant rotation. The header is then
//! decoded with soft bits, and it says how many data symbols follow.

use crate::fec;
use crate::link::{self, Burst, Header, UNIQUE_WORD, UNIQUE_WORD_BITS};
use crate::modulate::{phase_step, rrc_taps};
use num_complex::Complex;

type C = Complex<f32>;

/// Roll-off of the receive filter. The transmit pulse shape is not in
/// any public source. 0.5 is our choice: the real half rate recording
/// fills at least 12 kHz, and full rate has to fit 25 kHz channels.
pub const ROLLOFF: f32 = 0.5;

const UW_SYMBOLS: usize = UNIQUE_WORD_BITS / 2;
const HEADER_SYMBOLS: usize = fec::HEADER_CODED_BITS / 2;
/// Normalized unique word correlation needed to start a burst. Noise
/// alone gives about 0.18.
const SYNC_THRESHOLD: f32 = 0.62;
/// Unique word bit errors tolerated after the carrier correction.
const MAX_UW_ERRORS: u32 = 10;
/// Gain of the decision-directed carrier tracking.
const TRACK_GAIN: f32 = 0.03;

/// Loop gains of the coherent detector (phase and frequency, per symbol).
const COHERENT_PHASE_GAIN: f32 = 0.08;
const COHERENT_FREQ_GAIN: f32 = 0.002;

/// One demodulated burst.
#[derive(Debug, Clone)]
pub struct DemodBurst {
    pub burst: Burst,
    /// Carrier offset measured on the unique word.
    pub freq_offset_hz: f32,
    /// Unique word bit errors.
    pub uw_errors: u32,
    /// Burst power in dBFS.
    pub level_dbfs: f32,
    /// How many earlier failed bursts with the same content were added
    /// to this one before it decoded (0 = decoded on its own).
    pub combined: usize,
}

/// A burst that failed its CRC, kept to be added to a later repeat.
struct Failed {
    header: Header,
    soft: Vec<f32>,
    at: u64,
}

/// Failed bursts kept, and for how long (seconds).
const POOL_SIZE: usize = 256;
const POOL_SECONDS: u64 = 90;
/// Soft-bit correlation above which two failed bursts are taken to be
/// the same message. Unrelated bursts of the shortest length give about
/// 0 +/- 0.1.
const SAME_MESSAGE: f32 = 0.5;

fn correlation(a: &[f32], b: &[f32]) -> f32 {
    let (mut ab, mut aa, mut bb) = (0f32, 0f32, 0f32);
    for (x, y) in a.iter().zip(b) {
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    ab / (aa * bb).sqrt().max(1e-20)
}

enum State {
    Search {
        /// Best correlation in the current peak: (metric, index, sum).
        best: Option<(f32, u64, C)>,
    },
    Locked {
        /// Sample index of the last unique word symbol.
        n0: u64,
        rot: C,
        scale: f32,
        uw_errors: u32,
        header: Option<(Header, C)>,
    },
}

pub struct BurstDemod {
    sps: usize,
    symbol_rate: f32,
    taps: Vec<f32>,
    fir: Vec<C>,
    fir_pos: usize,
    /// Filtered samples; `y[0]` has absolute index `base`.
    y: Vec<C>,
    base: u64,
    /// Next absolute index to look at.
    pos: u64,
    template: [C; UW_SYMBOLS],
    state: State,
    /// Bursts whose header decoded.
    pub headers_seen: u64,
    pool: Vec<Failed>,
}

impl BurstDemod {
    /// `sps` samples per symbol at the channel rate.
    pub fn new(sps: usize, symbol_rate: f32) -> Self {
        let taps = rrc_taps(sps, 4, ROLLOFF);
        let gain: f32 = taps.iter().sum();
        let taps: Vec<f32> = taps.iter().map(|t| t / gain).collect();
        let mut template = [C::new(0.0, 0.0); UW_SYMBOLS];
        for (k, t) in template.iter_mut().enumerate() {
            let b0 = ((UNIQUE_WORD >> (63 - 2 * k)) & 1) as u8;
            let b1 = ((UNIQUE_WORD >> (62 - 2 * k)) & 1) as u8;
            *t = C::from_polar(1.0, phase_step(b0, b1));
        }
        Self {
            sps,
            symbol_rate,
            fir: vec![C::new(0.0, 0.0); taps.len()],
            taps,
            fir_pos: 0,
            y: Vec::new(),
            base: 0,
            pos: 0,
            template,
            state: State::Search { best: None },
            headers_seen: 0,
            pool: Vec::new(),
        }
    }

    fn at(&self, n: u64) -> C {
        self.y[(n - self.base) as usize]
    }

    /// Differential symbol ending at sample `n`.
    fn diff(&self, n: u64) -> C {
        self.at(n) * self.at(n - self.sps as u64).conj()
    }

    /// Feed channel samples; returns the bursts completed in this chunk
    /// (also those whose CRC failed).
    pub fn process(&mut self, input: &[C]) -> Vec<DemodBurst> {
        let n = self.taps.len();
        self.y.reserve(input.len());
        for &x in input {
            self.fir[self.fir_pos] = x;
            self.fir_pos = (self.fir_pos + 1) % n;
            let mut acc = C::new(0.0, 0.0);
            let (a, b) = self.fir.split_at(self.fir_pos);
            for (s, t) in b.iter().chain(a.iter()).zip(&self.taps) {
                acc += s * t;
            }
            self.y.push(acc);
        }
        let mut out = Vec::new();
        self.run(&mut out);
        self.trim();
        out
    }

    fn end(&self) -> u64 {
        self.base + self.y.len() as u64
    }

    fn run(&mut self, out: &mut Vec<DemodBurst>) {
        let sps = self.sps as u64;
        let span = UW_SYMBOLS as u64 * sps;
        loop {
            match self.state {
                State::Search { mut best } => {
                    let end = self.end();
                    if self.pos < self.base + span {
                        self.pos = self.base + span;
                    }
                    let mut locked = false;
                    while self.pos < end {
                        let n = self.pos;
                        let mut sum = C::new(0.0, 0.0);
                        let mut energy = 0f32;
                        for (k, t) in self.template.iter().enumerate() {
                            let d = self.diff(n - (UW_SYMBOLS - 1 - k) as u64 * sps);
                            sum += d * t.conj();
                            energy += d.norm();
                        }
                        let metric = if energy > 1e-20 {
                            sum.norm() / energy
                        } else {
                            0.0
                        };
                        if metric > SYNC_THRESHOLD && best.map_or(true, |b| metric > b.0) {
                            best = Some((metric, n, sum));
                        }
                        self.pos += 1;
                        if let Some((_, at, sum)) = best {
                            if n >= at + sps / 2 {
                                let rot = sum / sum.norm().max(1e-20);
                                let errors = self.uw_errors(at, rot);
                                if errors <= MAX_UW_ERRORS {
                                    let scale = self.mean_diff(at);
                                    self.state = State::Locked {
                                        n0: at,
                                        rot,
                                        scale,
                                        uw_errors: errors,
                                        header: None,
                                    };
                                    locked = true;
                                    break;
                                }
                                best = None;
                            }
                        }
                    }
                    if !locked {
                        self.state = State::Search { best };
                        return;
                    }
                }
                State::Locked {
                    n0,
                    rot,
                    scale,
                    uw_errors,
                    header,
                } => {
                    let end = self.end();
                    let Some((h, rot_after)) = header else {
                        if end <= n0 + HEADER_SYMBOLS as u64 * sps {
                            return;
                        }
                        let mut soft = [0f32; fec::HEADER_CODED_BITS];
                        let mut r = rot;
                        for j in 0..HEADER_SYMBOLS {
                            let (s0, s1) = self.symbol(n0 + (j as u64 + 1) * sps, &mut r, scale);
                            soft[2 * j] = s0;
                            soft[2 * j + 1] = s1;
                        }
                        match Header::from_value(fec::header_decode(&soft)) {
                            Some(h) => {
                                self.headers_seen += 1;
                                self.state = State::Locked {
                                    n0,
                                    rot,
                                    scale,
                                    uw_errors,
                                    header: Some((h, r)),
                                };
                            }
                            None => {
                                self.pos = n0 + sps;
                                self.state = State::Search { best: None };
                            }
                        }
                        continue;
                    };
                    let first = n0 + (HEADER_SYMBOLS as u64 + 1) * sps;
                    let symbols = h.data_symbols();
                    let last = first + (symbols as u64 - 1) * sps;
                    if end <= last {
                        return;
                    }
                    let mut r = rot_after;
                    let mut bits = Vec::with_capacity(symbols * 2);
                    let mut power = 0f32;
                    for j in 0..symbols as u64 {
                        let n = first + j * sps;
                        power += self.at(n).norm_sqr();
                        let (s0, s1) = self.symbol(n, &mut r, scale);
                        bits.push(s0);
                        bits.push(s1);
                    }
                    // Coherent detection first; the differential bits are
                    // the fallback (they survive a carrier the loop loses).
                    let coherent = self.coherent_bits(n0, rot, h, symbols);
                    let mut decoded = match link::decode_burst(h, &coherent) {
                        Some(b) if b.crc_ok => Some(b),
                        first => match link::decode_burst(h, &bits) {
                            Some(b) if b.crc_ok => Some(b),
                            second => first.or(second),
                        },
                    };
                    let mut combined = 0;
                    if decoded.as_ref().is_some_and(|b| !b.crc_ok) {
                        if let Some((b, n)) = self.combine(h, coherent, n0) {
                            decoded = Some(b);
                            combined = n;
                        }
                    }
                    // After a good burst, skip it. After a bad one the
                    // header may have been wrong (or the burst cut short),
                    // so look for the next unique word right after this one.
                    self.pos = if decoded.as_ref().is_some_and(|b| b.crc_ok) {
                        last + 1
                    } else {
                        n0 + sps
                    };
                    if let Some(burst) = decoded {
                        out.push(DemodBurst {
                            burst,
                            freq_offset_hz: rot.arg() * self.symbol_rate / std::f32::consts::TAU,
                            uw_errors,
                            level_dbfs: 10.0 * (power / symbols as f32).max(1e-20).log10(),
                            combined,
                        });
                    }
                    self.state = State::Search { best: None };
                }
            }
        }
    }

    /// Soft bits of the symbol ending at `n` (positive = 1), with carrier
    /// tracking on `rot`.
    fn symbol(&self, n: u64, rot: &mut C, scale: f32) -> (f32, f32) {
        let d = self.diff(n);
        let z = d * rot.conj();
        let q = C::new(z.re.signum(), z.im.signum()) * std::f32::consts::FRAC_1_SQRT_2;
        let mag = d.norm();
        if mag > 1e-20 {
            let seen = d * q.conj() / mag;
            let r = *rot + (seen - *rot) * TRACK_GAIN;
            *rot = r / r.norm().max(1e-20);
        }
        (-z.im / scale, -z.re / scale)
    }

    /// Soft bits of the data symbols by coherent detection.
    ///
    /// The unique word and the decoded header are 56 known phase steps.
    /// They give the carrier phase, a finer carrier offset and the
    /// amplitude. From there a decision-directed loop follows the phase,
    /// and each symbol is compared with the *decided* point before it
    /// instead of the noisy sample before it, which is where the gain over
    /// differential detection comes from.
    fn coherent_bits(&self, n0: u64, rot: C, header: Header, symbols: usize) -> Vec<f32> {
        let sps = self.sps as u64;
        let coded = fec::header_encode(header.to_value());
        let mut steps = Vec::with_capacity(UW_SYMBOLS + HEADER_SYMBOLS);
        steps.extend_from_slice(&self.template);
        for j in 0..HEADER_SYMBOLS {
            steps.push(C::from_polar(
                1.0,
                phase_step(coded[2 * j], coded[2 * j + 1]),
            ));
        }
        let known = steps.len();
        let start = n0 - UW_SYMBOLS as u64 * sps;
        let coarse = rot.arg();
        // Known symbols with modulation and coarse offset taken off.
        let mut ideal = C::new(1.0, 0.0);
        let mut flat = Vec::with_capacity(known + 1);
        for k in 0..=known {
            if k > 0 {
                ideal *= steps[k - 1];
            }
            flat.push(
                self.at(start + k as u64 * sps)
                    * ideal.conj()
                    * C::from_polar(1.0, -coarse * k as f32),
            );
        }
        let half = flat.len() / 2;
        let a: C = flat[..half].iter().sum();
        let b: C = flat[flat.len() - half..].iter().sum();
        let fine = (b * a.conj()).arg() / (flat.len() - half) as f32;
        let mut freq = coarse + fine;
        let mut sum = C::new(0.0, 0.0);
        for (k, x) in flat.iter().enumerate() {
            sum += x * C::from_polar(1.0, -fine * (k as f32 - known as f32));
        }
        let amp = (sum.norm() / flat.len() as f32).max(1e-20);
        let mut theta = sum.arg() + coarse * known as f32;
        let mut prev = ideal;
        let mut bits = Vec::with_capacity(symbols * 2);
        for j in 0..symbols {
            theta += freq;
            let k = (known + 1 + j) as u64;
            let s = self.at(start + k * sps) * C::from_polar(1.0, -theta);
            let w = s * prev.conj();
            bits.push(-w.im / amp);
            bits.push(-w.re / amp);
            let q = C::new(w.re.signum(), w.im.signum()) * std::f32::consts::FRAC_1_SQRT_2;
            let decided = prev * q;
            let err = (s * decided.conj()).arg();
            theta += COHERENT_PHASE_GAIN * err;
            freq += COHERENT_FREQ_GAIN * err;
            prev = decided / decided.norm();
        }
        bits
    }

    /// A burst that failed on its own: adds the earlier failed bursts
    /// that carry the same message (units repeat their status every few
    /// seconds) and decodes the sum. Keeps the burst for later repeats
    /// when that fails too.
    fn combine(&mut self, header: Header, mut soft: Vec<f32>, at: u64) -> Option<(Burst, usize)> {
        // Limit single wild values before adding.
        for v in &mut soft {
            *v = v.clamp(-2.0, 2.0);
        }
        let keep = POOL_SECONDS * (self.symbol_rate as u64) * self.sps as u64;
        self.pool.retain(|f| at.saturating_sub(f.at) < keep);
        // Best matches first.
        let mut matches: Vec<(f32, usize)> = self
            .pool
            .iter()
            .enumerate()
            .filter(|(_, f)| f.header == header)
            .map(|(i, f)| (correlation(&f.soft, &soft), i))
            .filter(|m| m.0 > SAME_MESSAGE)
            .collect();
        matches.sort_by(|a, b| b.0.total_cmp(&a.0));
        matches.truncate(3);
        let mut sum = soft.clone();
        for (n, &(_, i)) in matches.iter().enumerate() {
            for (s, v) in sum.iter_mut().zip(&self.pool[i].soft) {
                *s += v;
            }
            if let Some(b) = link::decode_burst(header, &sum).filter(|b| b.crc_ok) {
                let mut used: Vec<usize> = matches[..=n].iter().map(|m| m.1).collect();
                used.sort_unstable();
                for i in used.iter().rev() {
                    self.pool.remove(*i);
                }
                return Some((b, n + 1));
            }
        }
        if self.pool.len() >= POOL_SIZE {
            self.pool.remove(0);
        }
        self.pool.push(Failed { header, soft, at });
        None
    }

    fn mean_diff(&self, at: u64) -> f32 {
        let sps = self.sps as u64;
        let sum: f32 = (0..UW_SYMBOLS as u64)
            .map(|k| self.diff(at - k * sps).norm())
            .sum();
        (sum / UW_SYMBOLS as f32).max(1e-20)
    }

    fn uw_errors(&self, at: u64, rot: C) -> u32 {
        let sps = self.sps as u64;
        let mut errors = 0;
        for k in 0..UW_SYMBOLS {
            let z = self.diff(at - (UW_SYMBOLS - 1 - k) as u64 * sps) * rot.conj();
            let b0 = u64::from(z.im < 0.0);
            let b1 = u64::from(z.re < 0.0);
            errors += u32::from(b0 != (UNIQUE_WORD >> (63 - 2 * k)) & 1);
            errors += u32::from(b1 != (UNIQUE_WORD >> (62 - 2 * k)) & 1);
        }
        errors
    }

    /// Drops samples no state still needs.
    fn trim(&mut self) {
        let keep_from = match self.state {
            State::Search { best } => {
                let p = best.map_or(self.pos, |b| b.1.min(self.pos));
                p.saturating_sub((UW_SYMBOLS as u64 + 1) * self.sps as u64)
            }
            State::Locked { n0, .. } => {
                n0.saturating_sub((UW_SYMBOLS as u64 + 1) * self.sps as u64)
            }
        };
        if keep_from > self.base + 8192 {
            self.y.drain(..(keep_from - self.base) as usize);
            self.base = keep_from;
        }
    }
}
