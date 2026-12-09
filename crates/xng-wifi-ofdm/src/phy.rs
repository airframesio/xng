//! OFDM symbol layer: preamble, synchronization, channel estimate,
//! SIGNAL and DATA fields.

use crate::coding::{
    conv_encode, deinterleave, demap, depuncture, fcs_ok, interleave, map, pilot_polarity,
    puncture, viterbi, Rate, Scrambler,
};
use num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

type C = Complex<f32>;

/// The only sample rate the receiver and modulator work at.
pub const SAMPLE_RATE: f64 = 20_000_000.0;

const NFFT: usize = 64;
const CP: usize = 16;
const SYM: usize = NFFT + CP;
/// Samples the FFT window is moved back into the cyclic prefix, so a
/// timing estimate a few samples late does not reach into the next symbol.
const BACKOFF: usize = 4;
/// Largest PSDU the receiver will wait for.
const MAX_PSDU: usize = 2400;

/// Long training symbol, subcarriers -26..=26.
const LTF: [i8; 53] = [
    1, 1, -1, -1, 1, 1, -1, 1, -1, 1, 1, 1, 1, 1, 1, -1, -1, 1, 1, -1, 1, -1, 1, 1, 1, 1, 0, 1, -1,
    -1, 1, 1, -1, 1, -1, 1, -1, -1, -1, -1, -1, 1, 1, -1, -1, 1, -1, 1, -1, 1, 1, 1, 1,
];
/// Short training symbol: sign of (1+j) on subcarriers -24, -20, ..., 24
/// (the entry for subcarrier 0 is unused).
const STF_SIGNS: [i8; 13] = [1, -1, 1, -1, -1, 1, 0, -1, -1, 1, 1, 1, 1];
const PILOT_CARRIERS: [i32; 4] = [-21, -7, 7, 21];
const PILOT_VALUES: [f32; 4] = [1.0, 1.0, 1.0, -1.0];

fn bin(k: i32) -> usize {
    k.rem_euclid(NFFT as i32) as usize
}

/// The 48 data subcarriers in transmission order.
fn data_carriers() -> Vec<i32> {
    (-26..=26).filter(|k| *k != 0 && !PILOT_CARRIERS.contains(k)).collect()
}

fn ltf_freq() -> [C; NFFT] {
    let mut f = [C::new(0.0, 0.0); NFFT];
    for (i, v) in LTF.iter().enumerate() {
        f[bin(i as i32 - 26)] = C::new(*v as f32, 0.0);
    }
    f
}

struct Ffts {
    fwd: Arc<dyn Fft<f32>>,
    inv: Arc<dyn Fft<f32>>,
}

impl Ffts {
    fn new() -> Self {
        let mut p = FftPlanner::new();
        Self { fwd: p.plan_fft_forward(NFFT), inv: p.plan_fft_inverse(NFFT) }
    }

    /// Frequency bins to 64 time samples with unit mean power for 52
    /// unit-power subcarriers.
    fn to_time(&self, mut bins: [C; NFFT]) -> [C; NFFT] {
        self.inv.process(&mut bins);
        let s = 1.0 / 52f32.sqrt();
        for v in bins.iter_mut() {
            *v *= s;
        }
        bins
    }

    fn to_freq(&self, samples: &[C]) -> [C; NFFT] {
        let mut b = [C::new(0.0, 0.0); NFFT];
        b.copy_from_slice(&samples[..NFFT]);
        self.fwd.process(&mut b);
        let s = 52f32.sqrt() / NFFT as f32;
        for v in b.iter_mut() {
            *v *= s;
        }
        b
    }
}

fn ltf_time(f: &Ffts) -> [C; NFFT] {
    f.to_time(ltf_freq())
}

/// One OFDM symbol from 48 constellation points and its pilot polarity.
fn build_symbol(f: &Ffts, points: &[C], polarity: f32, carriers: &[i32], out: &mut Vec<C>) {
    let mut bins = [C::new(0.0, 0.0); NFFT];
    for (p, k) in points.iter().zip(carriers) {
        bins[bin(*k)] = *p;
    }
    for (k, v) in PILOT_CARRIERS.iter().zip(PILOT_VALUES) {
        bins[bin(*k)] = C::new(v * polarity, 0.0);
    }
    let t = f.to_time(bins);
    out.extend_from_slice(&t[NFFT - CP..]);
    out.extend_from_slice(&t);
}

fn signal_bits(rate: Rate, len: usize) -> Vec<u8> {
    let mut b = vec![0u8; 24];
    for i in 0..4 {
        b[i] = (rate.signal_bits >> (3 - i)) & 1;
    }
    for i in 0..12 {
        b[5 + i] = ((len >> i) & 1) as u8;
    }
    b[17] = b[..17].iter().fold(0, |a, x| a ^ x);
    b
}

/// Modulate one PSDU (FCS included) into a PPDU at 20 MS/s: short and
/// long training, SIGNAL, DATA. For tests and loopback.
pub fn modulate(psdu: &[u8], rate: Rate, scrambler_seed: u8) -> Vec<C> {
    let f = Ffts::new();
    let carriers = data_carriers();
    let pol = pilot_polarity();
    let mut out = Vec::new();

    // Short training: ten repetitions of a 16-sample pattern.
    let mut bins = [C::new(0.0, 0.0); NFFT];
    let a = (13.0f32 / 6.0).sqrt();
    for (i, s) in STF_SIGNS.iter().enumerate() {
        let k = -24 + 4 * i as i32;
        if k != 0 {
            bins[bin(k)] = C::new(a, a) * *s as f32;
        }
    }
    let st = f.to_time(bins);
    for n in 0..160 {
        out.push(st[n % NFFT]);
    }
    // Long training: a double-length guard, then two symbols.
    let lt = ltf_time(&f);
    out.extend_from_slice(&lt[NFFT - 32..]);
    out.extend_from_slice(&lt);
    out.extend_from_slice(&lt);

    // SIGNAL: BPSK, rate 1/2, not scrambled.
    let sig = interleave(&conv_encode(&signal_bits(rate, psdu.len())), 1);
    let pts: Vec<C> = sig.iter().map(|b| map(&[*b], 1)).collect();
    build_symbol(&f, &pts, pol[0], &carriers, &mut out);

    // DATA: SERVICE, PSDU, tail, pad; scrambled, coded, interleaved.
    let nsym = rate.symbols_for(psdu.len());
    let mut bits = vec![0u8; nsym * rate.dbps()];
    for (i, byte) in psdu.iter().enumerate() {
        for j in 0..8 {
            bits[16 + 8 * i + j] = (byte >> j) & 1;
        }
    }
    let mut s = Scrambler(scrambler_seed & 0x7F);
    for b in bits.iter_mut() {
        *b ^= s.next_bit();
    }
    let tail = 16 + 8 * psdu.len();
    for b in &mut bits[tail..tail + 6] {
        *b = 0;
    }
    let coded = puncture(&conv_encode(&bits), rate.code);
    for (n, chunk) in coded.chunks(rate.cbps()).enumerate() {
        let il = interleave(chunk, rate.bpsc);
        let pts: Vec<C> = il.chunks(rate.bpsc).map(|b| map(b, rate.bpsc)).collect();
        build_symbol(&f, &pts, pol[(n + 1) % 127], &carriers, &mut out);
    }
    out
}

/// One demodulated frame.
#[derive(Debug, Clone, PartialEq)]
pub struct OfdmFrame {
    /// The PSDU: the MPDU followed by its 4-byte FCS.
    pub psdu: Vec<u8>,
    /// Whether the FCS matches.
    pub fcs_ok: bool,
    pub rate_kbps: u32,
    /// Index, in the stream given to `process`, of the first long
    /// training symbol.
    pub sample_index: u64,
    /// Carrier frequency offset of the transmitter, Hz.
    pub cfo_hz: f32,
    /// Mean power over the frame, dBFS.
    pub level_dbfs: f32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OfdmStats {
    /// Short-training plateaus found.
    pub detections: u64,
    /// SIGNAL fields that passed parity and named a valid rate and length.
    pub signals: u64,
    /// Frames demodulated.
    pub frames: u64,
    /// Frames whose FCS matched.
    pub fcs_ok: u64,
}

/// Streaming 802.11a/g OFDM receiver for IQ at [`SAMPLE_RATE`].
pub struct OfdmReceiver {
    f: Ffts,
    ltf_t: [C; NFFT],
    ltf_f: [C; NFFT],
    carriers: Vec<i32>,
    pol: [f32; 127],
    buf: Vec<C>,
    /// Stream index of `buf[0]`.
    base: u64,
    /// Next buffer position to search from.
    pos: usize,
    stats: OfdmStats,
}

enum Attempt {
    Frame(OfdmFrame, usize),
    /// Not a frame; resume the search at this buffer position.
    Reject(usize),
    /// More samples are needed.
    Wait,
}

impl Default for OfdmReceiver {
    fn default() -> Self {
        Self::new()
    }
}

impl OfdmReceiver {
    pub fn new() -> Self {
        let f = Ffts::new();
        let ltf_t = ltf_time(&f);
        Self {
            ltf_t,
            ltf_f: ltf_freq(),
            f,
            carriers: data_carriers(),
            pol: pilot_polarity(),
            buf: Vec::new(),
            base: 0,
            pos: 0,
            stats: OfdmStats::default(),
        }
    }

    pub fn stats(&self) -> OfdmStats {
        self.stats
    }

    /// Feed IQ; returns every frame demodulated, FCS good or bad.
    pub fn process(&mut self, iq: &[C]) -> Vec<OfdmFrame> {
        self.buf.extend_from_slice(iq);
        let mut out = Vec::new();
        loop {
            let Some(n0) = self.find_plateau() else { break };
            self.stats.detections += 1;
            match self.attempt(n0) {
                Attempt::Frame(fr, next) => {
                    self.stats.signals += 1;
                    self.stats.frames += 1;
                    self.stats.fcs_ok += fr.fcs_ok as u64;
                    out.push(fr);
                    self.pos = next;
                }
                Attempt::Reject(next) => self.pos = next,
                Attempt::Wait => {
                    self.stats.detections -= 1;
                    self.pos = n0;
                    break;
                }
            }
        }
        // Drop what has been searched.
        if self.pos > 0 {
            self.buf.drain(..self.pos);
            self.base += self.pos as u64;
            self.pos = 0;
        }
        out
    }

    /// Find where the lag-16 autocorrelation stays high: the periodic
    /// short training field. Returns the plateau's first sample.
    fn find_plateau(&mut self) -> Option<usize> {
        const W: usize = 48;
        const LAG: usize = 16;
        const NEED: usize = 40;
        let b = &self.buf;
        let end = b.len().checked_sub(W + LAG)?;
        let mut n = self.pos;
        let mut run = 0usize;
        let (mut p, mut e) = (C::new(0.0, 0.0), 0.0f32);
        let mut fresh = true;
        while n < end {
            if fresh || n % 4096 == 0 {
                p = C::new(0.0, 0.0);
                e = 0.0;
                for k in 0..W {
                    p += b[n + k] * b[n + k + LAG].conj();
                    e += b[n + k + LAG].norm_sqr();
                }
                fresh = false;
            }
            if e > W as f32 * 1e-9 && p.norm() > 0.75 * e {
                run += 1;
                if run >= NEED {
                    return Some(n + 1 - run);
                }
            } else {
                run = 0;
            }
            p += b[n + W] * b[n + W + LAG].conj() - b[n] * b[n + LAG].conj();
            e += b[n + W + LAG].norm_sqr() - b[n + LAG].norm_sqr();
            n += 1;
        }
        // Nothing found: everything before a possible partial run is done.
        self.pos = n - run;
        None
    }

    fn attempt(&self, n0: usize) -> Attempt {
        let b = &self.buf;
        // Enough for the rest of the preamble and SIGNAL wherever in the
        // short training the plateau began.
        let search_end = n0 + 240;
        if b.len() < search_end + 128 + SYM + NFFT {
            return Attempt::Wait;
        }
        // Coarse carrier offset from the short training's periodicity.
        let mut p = C::new(0.0, 0.0);
        for k in 0..64 {
            p += b[n0 + k] * b[n0 + k + 16].conj();
        }
        let w_coarse = -p.arg() / 16.0;
        let rot = |i: usize, w: f32| -> C { b[i] * C::from_polar(1.0, -w * (i as f32 - n0 as f32)) };

        // Long training by cross-correlation: two peaks 64 apart.
        let corr = |t: usize| -> f32 {
            let mut c = C::new(0.0, 0.0);
            for k in 0..NFFT {
                c += rot(t + k, w_coarse) * self.ltf_t[k].conj();
            }
            c.norm()
        };
        let scores: Vec<f32> = (n0..search_end + 64).map(corr).collect();
        let (mut best, mut t1) = (0.0f32, n0);
        for i in 0..scores.len() - 64 {
            let s = scores[i] + scores[i + 64];
            if s > best {
                best = s;
                t1 = n0 + i;
            }
        }
        let energy: f32 = (0..128).map(|k| b[t1 + k].norm_sqr()).sum::<f32>() / 128.0;
        let ltf_energy: f32 = self.ltf_t.iter().map(|v| v.norm_sqr()).sum::<f32>() / 64.0;
        let norm = best / (2.0 * 64.0 * (energy * ltf_energy).sqrt().max(1e-12));
        if norm < 0.5 || t1 < BACKOFF {
            return Attempt::Reject(n0 + 64);
        }
        // Fine carrier offset from the two long training symbols.
        let mut q = C::new(0.0, 0.0);
        for k in 0..NFFT {
            q += rot(t1 + k, w_coarse) * rot(t1 + 64 + k, w_coarse).conj();
        }
        let w = w_coarse - q.arg() / 64.0;

        let window = |start: usize| -> [C; NFFT] {
            let mut s = [C::new(0.0, 0.0); NFFT];
            for (k, v) in s.iter_mut().enumerate() {
                *v = rot(start + k, w);
            }
            self.f.to_freq(&s)
        };
        // Channel estimate, with the same window back-off the data uses.
        let (y1, y2) = (window(t1 - BACKOFF), window(t1 + 64 - BACKOFF));
        let mut h = [C::new(0.0, 0.0); NFFT];
        let mut hpow = 0.0;
        for k in (-26..=26).filter(|k| *k != 0) {
            let i = bin(k);
            h[i] = (y1[i] + y2[i]) * 0.5 * self.ltf_f[i].re;
            hpow += h[i].norm_sqr();
        }
        hpow /= 52.0;
        if hpow <= 0.0 {
            return Attempt::Reject(n0 + 64);
        }

        // One symbol: equalized points as soft bits.
        let symbol = |index: usize, bpsc: usize, soft: &mut Vec<f32>| {
            let y = window(t1 + 128 + SYM * index + CP - BACKOFF);
            let pol = self.pol[index % 127];
            let mut ph = C::new(0.0, 0.0);
            for (k, v) in PILOT_CARRIERS.iter().zip(PILOT_VALUES) {
                let i = bin(*k);
                ph += y[i] * h[i].conj() * (v * pol);
            }
            let derot = C::from_polar(1.0, -ph.arg());
            for k in &self.carriers {
                let i = bin(*k);
                let g = h[i].norm_sqr();
                let x = y[i] * h[i].conj() / g.max(1e-12) * derot;
                demap(x, bpsc, g / hpow, soft);
            }
        };

        // SIGNAL.
        let mut soft = Vec::with_capacity(48);
        symbol(0, 1, &mut soft);
        let sig = viterbi(&deinterleave(&soft, 1));
        let rate_bits = (sig[0] << 3) | (sig[1] << 2) | (sig[2] << 1) | sig[3];
        let len: usize = (0..12).map(|i| (sig[5 + i] as usize) << i).sum();
        let parity = sig[..18].iter().fold(0, |a, x| a ^ x);
        let Some(rate) = Rate::from_signal_bits(rate_bits) else {
            return Attempt::Reject(t1 + 128);
        };
        if parity != 0 || sig[4] != 0 || !(4..=MAX_PSDU).contains(&len) {
            return Attempt::Reject(t1 + 128);
        }
        let nsym = rate.symbols_for(len);
        let frame_end = t1 + 128 + SYM * (1 + nsym);
        if b.len() < frame_end {
            return Attempt::Wait;
        }

        // DATA.
        let mut coded = Vec::with_capacity(nsym * rate.cbps());
        for n in 0..nsym {
            let mut s = Vec::with_capacity(rate.cbps());
            symbol(1 + n, rate.bpsc, &mut s);
            coded.extend(deinterleave(&s, rate.bpsc));
        }
        let mut bits = viterbi(&depuncture(&coded, rate.code));
        bits.resize(nsym * rate.dbps(), 0);
        // The first seven SERVICE bits are zeros, so on the air they are
        // the scrambler's own output: its state follows from them.
        let state = bits[..7].iter().fold(0u8, |a, x| (a << 1) | x);
        let mut s = Scrambler(state);
        for bit in bits[7..].iter_mut() {
            *bit ^= s.next_bit();
        }
        let psdu: Vec<u8> = (0..len)
            .map(|i| (0..8).fold(0u8, |a, j| a | (bits[16 + 8 * i + j] << j)))
            .collect();
        let power: f32 =
            b[t1..frame_end].iter().map(|v| v.norm_sqr()).sum::<f32>() / (frame_end - t1) as f32;
        let frame = OfdmFrame {
            fcs_ok: fcs_ok(&psdu),
            psdu,
            rate_kbps: rate.kbps,
            sample_index: self.base + t1 as u64,
            cfo_hz: w * SAMPLE_RATE as f32 / (2.0 * std::f32::consts::PI),
            level_dbfs: 10.0 * power.max(1e-20).log10(),
        };
        Attempt::Frame(frame, frame_end)
    }
}
