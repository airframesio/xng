//! Local-phase coherent AIS demodulator: the main decode path.
//!
//! GMSK with h = 0.5 is, to a close approximation, offset-QPSK with
//! half-sine pulses (the classic MSK ≡ OQPSK identity, and Laurent's
//! main pulse for GMSK): at the bit instants the carrier phase advances
//! by exactly ±π/2 per bit. Rotating the k-th bit sample back by k·π/2
//! therefore leaves a BPSK sequence `z_k = ±A·e^{jθ}`, where θ is the
//! carrier phase (slowly turning with any residual frequency offset).
//!
//! θ is estimated *locally* for every bit from the squared samples of
//! the few bits around it (`z²` drops the data sign), so the decoder
//! needs no preamble, no loop to converge, and follows the slow phase
//! wander of real transmitters. The BPSK sign `b_k` is the parity of
//! the levels sent so far, so the NRZI-coded data bit is simply
//! `b_k == b_{k-2}`.
//!
//! Timing is not recovered: each of the five sample phases runs its own
//! lane (BPSK slicer + HDLC deframer), and whichever lies nearest the
//! true bit instants delivers the frame. Frequency is not tracked
//! either: a short grid of fixed carrier-offset hypotheses each runs
//! its own five lanes. (A discriminator-DC tracker, as in the old
//! streaming demod, is pulled by the data inside a burst; fixed
//! hypotheses are not.)
//!
//! Many lanes means many chances for noise to pass the 16-bit FCS, so a
//! frame is only accepted when the channel power over its duration
//! stands clearly above the noise floor: random FCS passes on noise
//! carry no energy.

use crate::frame::{AisFrame, HdlcDeframer};
use num_complex::Complex;

const SPB: usize = 5;
/// Half-width (bits) of the local phase-estimation window.
const HALF_WIN: usize = 4;
const WIN: usize = 2 * HALF_WIN + 1;
/// Carrier-offset grid (Hz), ±1200 Hz like the coherent path's search:
/// ships are within ±500 Hz, the rest is receiver ppm. One hypothesis
/// tolerates about ±200 Hz on the off-air fixture; 150 Hz steps keep the
/// weakest bursts near a hypothesis centre (300 Hz steps lost one frame
/// there and ~1 dB on the sweep). Lanes only run while the squelch is
/// open, so the grid costs little on an idle channel.
pub const CFO_GRID_HZ: [f32; 17] = [
    -1200.0, -1050.0, -900.0, -750.0, -600.0, -450.0, -300.0, -150.0, 0.0, 150.0, 300.0, 450.0,
    600.0, 750.0, 900.0, 1050.0, 1200.0,
];
/// Power history kept for the frame-energy gate (samples): longest
/// AIS frame (5 slots) plus flags, at 5 samples per bit.
const POW_HIST: usize = 1 << 13;
/// A frame's mean power must exceed the noise floor ([`NoiseFloor`],
/// ≈ 0.45× the mean noise power) by this factor, ≈ 1.3 dB above the mean
/// noise. On the off-air fixture every real frame sits at 5.2 or more,
/// and the random FCS passes the 45 lanes find in noise at 2.3 or less.
const ENERGY_GATE: f32 = 3.0;

/// Channel noise floor from per-bit power blocks: a quantile tracker
/// (multiplicative steps up and down), so it settles in a few hundred
/// bits from any start (filter warm-up, gain change), and bursts above
/// it barely move it as long as the channel is idle most of the time.
/// It sits at the 30th percentile of the per-bit noise power, which for
/// the band-limited channel (few degrees of freedom per bit) is ≈ 0.45×
/// the mean.
#[derive(Clone, Copy)]
pub(crate) struct NoiseFloor {
    v: f32,
}

impl NoiseFloor {
    const DOWN: f32 = 4e-3;
    const UP: f32 = Self::DOWN * 0.3 / 0.7;

    pub(crate) fn new() -> Self {
        Self { v: 0.0 }
    }

    pub(crate) fn update(&mut self, bit_power: f32) {
        if self.v <= 0.0 {
            self.v = bit_power.max(1e-20);
        } else if bit_power > self.v {
            self.v *= 1.0 + Self::UP;
        } else {
            self.v *= 1.0 - Self::DOWN;
        }
    }

    pub(crate) fn get(&self) -> f32 {
        self.v.max(1e-20)
    }
}

/// Squelch: lanes run only while the power over the last
/// `SQUELCH_BITS` bits is above `SQUELCH_OPEN`× the floor, and keep
/// running until it has stayed below for `SQUELCH_HANG` bits. A burst's
/// 8-bit ramp and 24-bit training sequence open it well before the
/// start flag; an idle channel (most of the time, most places) costs
/// only the power bookkeeping. Real frames sit at ≥ 5× the floor,
/// noise at ≈ 2.2× (3.5 and 4.0 decode the same on the fixture and the
/// sweep; 3.5 keeps margin for weak bursts).
const SQUELCH_BITS: usize = 8;
const SQUELCH_OPEN: f32 = 3.5;
const SQUELCH_HANG: u32 = 48;

struct Lane {
    /// Bit counter mod 4 for the k·π/2 back-rotation.
    k: u8,
    /// Last WIN bit samples (z) and their magnitude-normalised squares.
    z: [Complex<f32>; WIN],
    sq: [Complex<f32>; WIN],
    sum: Complex<f32>,
    idx: usize,
    filled: usize,
    /// Half-angle reference e^{-jθ} direction (unnormalised), kept
    /// continuous across bits to resolve the squaring's π ambiguity.
    href: Complex<f32>,
    b1: bool,
    b2: bool,
    deframer: HdlcDeframer,
}

impl Lane {
    fn new() -> Self {
        let zero = Complex::new(0.0, 0.0);
        Self {
            k: 0,
            z: [zero; WIN],
            sq: [zero; WIN],
            sum: zero,
            idx: 0,
            filled: 0,
            href: Complex::new(1.0, 0.0),
            b1: false,
            b2: false,
            deframer: HdlcDeframer::new(),
        }
    }

    /// One bit sample (already filtered and carrier-derotated).
    #[inline]
    fn push(&mut self, s: Complex<f32>) -> Option<AisFrame> {
        // z_k = s · (−j)^k
        let z = match self.k {
            0 => s,
            1 => Complex::new(s.im, -s.re),
            2 => -s,
            _ => Complex::new(-s.im, s.re),
        };
        self.k = (self.k + 1) & 3;
        let m = z.norm_sqr().sqrt();
        let q = if m > 0.0 { z * z / m } else { z };
        self.sum += q - self.sq[self.idx];
        self.sq[self.idx] = q;
        self.z[self.idx] = z;
        self.idx = (self.idx + 1) % WIN;
        if self.filled < WIN {
            self.filled += 1;
            if self.filled < WIN {
                return None;
            }
        }
        // The window's centre bit: HALF_WIN bits behind the newest.
        let zc = self.z[(self.idx + HALF_WIN) % WIN];
        // Half angle of conj(sum): c + |c| points at arg(c)/2.
        let c = self.sum.conj();
        let mut h = c + Complex::new(c.norm_sqr().sqrt(), 0.0);
        if (h * self.href.conj()).re < 0.0 {
            h = -h;
        }
        self.href = h;
        let b = (zc * h).re >= 0.0;
        let bit = (b == self.b2) as u8;
        self.b2 = self.b1;
        self.b1 = b;
        self.deframer.push_bit(bit)
    }
}

struct Hypothesis {
    nco: Complex<f32>,
    step: Complex<f32>,
    lanes: [Lane; SPB],
}

/// The local-phase demodulator for one 48 kHz AIS channel.
pub struct LocalPhaseDemod {
    hyps: Vec<Hypothesis>,
    /// Three-tap box filter state (≈ matched to the bit-centre lobe).
    x1: Complex<f32>,
    x2: Complex<f32>,
    /// Sample counter (selects the lane) and renormalisation clock.
    n: u64,
    /// Running power history (cumulative, ring) for the energy gate.
    pow_cum: Vec<f64>,
    blk: f32,
    floor: NoiseFloor,
    /// Bits left before the squelch closes (0 = closed).
    hang: u32,
}

impl Default for LocalPhaseDemod {
    fn default() -> Self {
        Self::new(&CFO_GRID_HZ, 48_000.0)
    }
}

impl LocalPhaseDemod {
    pub fn new(cfo_grid_hz: &[f32], fs: f32) -> Self {
        let hyps = cfo_grid_hz
            .iter()
            .map(|&f| Hypothesis {
                nco: Complex::new(1.0, 0.0),
                step: Complex::from_polar(1.0, -2.0 * std::f32::consts::PI * f / fs),
                lanes: std::array::from_fn(|_| Lane::new()),
            })
            .collect();
        Self {
            hyps,
            x1: Complex::new(0.0, 0.0),
            x2: Complex::new(0.0, 0.0),
            n: 0,
            pow_cum: vec![0.0; POW_HIST],
            blk: 0.0,
            floor: NoiseFloor::new(),
            hang: 0,
        }
    }

    /// Mean power over the last `len` samples (up to the newest one
    /// written into the history).
    fn mean_power(&self, len: usize) -> f32 {
        let newest = self.n; // index of the sample just written
        let len = (len.clamp(1, POW_HIST - 1) as u64).min(newest).max(1);
        let now = (newest as usize) & (POW_HIST - 1);
        let then = ((newest - len) as usize) & (POW_HIST - 1);
        ((self.pow_cum[now] - self.pow_cum[then]) / len as f64) as f32
    }

    /// Mean power over the last `len` samples relative to the noise floor.
    fn snr_over(&self, len: usize) -> f32 {
        // Called after the sample counter advanced past the newest sample.
        let newest = self.n.saturating_sub(1);
        let len = (len.clamp(1, POW_HIST - 1) as u64).min(newest).max(1);
        let now = (newest as usize) & (POW_HIST - 1);
        let then = ((newest - len) as usize) & (POW_HIST - 1);
        let e = self.pow_cum[now] - self.pow_cum[then];
        (e / len as f64) as f32 / self.floor.get()
    }

    fn gate(&self, f: AisFrame, out: &mut Vec<(AisFrame, u64, u64)>) {
        // Frame span: stuffed payload + FCS + both flags.
        let bits = f.wire_bytes.len() * 8 * 21 / 20 + 16;
        if (1..=27).contains(&f.msg_type) && self.snr_over(bits * SPB) >= ENERGY_GATE {
            // (frame, first sample, last sample) in this demod's sample
            // count; the preamble precedes the span by 24 bits.
            let end = self.n;
            out.push((f, end.saturating_sub(((bits + 24) * SPB) as u64), end));
        }
    }

    /// Feed channel IQ; FCS-valid frames that pass the energy gate are
    /// appended to `out` with the sample span they cover (the same burst
    /// may arrive from several lanes: the caller dedups by content).
    pub fn process(&mut self, input: &[Complex<f32>], out: &mut Vec<(AisFrame, u64, u64)>) {
        for &x in input {
            // Power bookkeeping (cumulative sum over a ring; f64 so the
            // running difference does not lose precision).
            let p = x.norm_sqr();
            let i = (self.n as usize) & (POW_HIST - 1);
            let prev = self.pow_cum[(self.n.wrapping_sub(1) as usize) & (POW_HIST - 1)];
            self.pow_cum[i] = prev + p as f64;
            self.blk += p;
            let lane = (self.n % SPB as u64) as usize;
            if lane == SPB - 1 {
                let b = self.blk / SPB as f32;
                self.blk = 0.0;
                self.floor.update(b);
                let recent = self.mean_power(SQUELCH_BITS * SPB);
                if recent >= SQUELCH_OPEN * self.floor.get() {
                    self.hang = SQUELCH_HANG;
                } else {
                    self.hang = self.hang.saturating_sub(1);
                }
            }
            let s = x + self.x1 + self.x2;
            self.x2 = self.x1;
            self.x1 = x;
            self.n += 1;
            if self.hang == 0 {
                continue;
            }
            let renorm = self.n & 1023 == 0;
            let mut got: Vec<AisFrame> = Vec::new();
            for h in &mut self.hyps {
                let y = s * h.nco;
                h.nco *= h.step;
                if renorm {
                    h.nco /= h.nco.norm();
                }
                if let Some(f) = h.lanes[lane].push(y) {
                    if !got.iter().any(|g| g.wire_bytes == f.wire_bytes) {
                        got.push(f);
                    }
                }
            }
            for g in got {
                self.gate(g, out);
            }
        }
        // Keep the cumulative sums bounded (rebase occasionally).
        if self.n & ((1 << 22) - 1) < input.len() as u64 {
            let base = self.pow_cum[((self.n - 1) as usize) & (POW_HIST - 1)];
            for v in &mut self.pow_cum {
                *v -= base;
            }
        }
    }

    /// Tracked noise floor (linear power).
    pub fn noise_floor(&self) -> f32 {
        self.floor.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modulate::burst_iq_gmsk;
    use crate::nmea::payload_to_bits;

    fn noise(seed: &mut u64) -> f32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed as f32 / u64::MAX as f32) * 2.0 - 1.0
    }

    fn decode(iq: &[Complex<f32>]) -> Vec<(AisFrame, u64, u64)> {
        let mut d = LocalPhaseDemod::default();
        let mut out = Vec::new();
        for c in iq.chunks(480) {
            d.process(c, &mut out);
        }
        out
    }

    #[test]
    fn decodes_bursts_across_the_offset_grid() {
        let msg = payload_to_bits("177KQJ5000G?tO`K>RA1wUbN0TKH");
        for cfo in [-1100.0, -650.0, -75.0, 0.0, 140.0, 520.0, 1000.0] {
            let mut seed = 0x9e37_79b9_7f4a_7c15u64;
            let mut iq: Vec<Complex<f32>> = (0..3000)
                .map(|_| Complex::new(noise(&mut seed), noise(&mut seed)) * 0.05)
                .collect();
            let burst = burst_iq_gmsk(&msg, 48_000.0, cfo, 0.5);
            let at = iq.len();
            iq.extend(vec![Complex::new(0.0, 0.0); burst.len() + 3000]);
            for (k, v) in burst.iter().enumerate() {
                iq[at + k] += v;
            }
            for v in &mut iq[at..] {
                *v += Complex::new(noise(&mut seed), noise(&mut seed)) * 0.05;
            }
            let frames = decode(&iq);
            assert!(
                frames.iter().any(|(f, _, _)| f.mmsi == 477_553_000),
                "cfo {cfo}: {} frames",
                frames.len()
            );
        }
    }

    #[test]
    fn noise_alone_yields_nothing() {
        // 60 s of noise through 45 lanes: random FCS passes do happen at
        // this rate, the energy gate must drop them all.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut d = LocalPhaseDemod::default();
        let mut out = Vec::new();
        let mut buf = vec![Complex::new(0.0f32, 0.0); 4800];
        for _ in 0..600 {
            for v in &mut buf {
                *v = Complex::new(noise(&mut seed), noise(&mut seed)) * 0.01;
            }
            d.process(&buf, &mut out);
        }
        assert!(out.is_empty(), "{} false frames", out.len());
    }
}
