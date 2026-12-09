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
//! The lanes are the cost, so they only run inside squelch openings
//! long enough to hold a frame: the demod works [`LOOKAHEAD`] samples
//! behind its input to know how long an opening lasted, and publishes
//! those openings ([`Activity`]) for the other two demods to work in.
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
/// AIS frame (5 slots) plus flags, at 5 samples per bit, plus the
/// lookahead the lanes run behind by.
const POW_HIST: usize = 1 << 14;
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
/// The shortest AIS frame is 200 bits on the air (start flag, 168 data
/// bits, FCS, end flag), and a lane only delivers a frame it ran through
/// without a gap. A squelch opening shorter than that (hang included)
/// cannot hold one, and on a real channel those are most openings: noise
/// bumps and fragments of bursts too weak to decode (3 600 of the 4 250
/// openings on the off-air fixture, two thirds of the open time). So
/// the demod runs this far behind the input, and an opening only gets
/// lanes once it has lasted this long.
pub const MIN_OPEN_BITS: usize = 200;
/// Lookahead in samples: how far the lanes run behind the input.
pub const LOOKAHEAD: usize = MIN_OPEN_BITS * SPB;
/// Ring sizes for the delayed samples and the per-bit floor history.
const DELAY_RING: usize = 1 << 10;
const FLOOR_RING: usize = 1 << 8;
const _: () = assert!(DELAY_RING > LOOKAHEAD && FLOOR_RING > MIN_OPEN_BITS + 1);
/// Qualified openings kept for the other demods (see [`Activity`]).
const SPAN_HISTORY: usize = 64;

/// Which channel samples lie in a squelch opening long enough to hold a
/// frame, as far as that is settled: every sample below `resolved` is
/// decided, and `spans` lists the qualifying openings `[start, end)` in
/// order (`end` is `u64::MAX` while the last one is still open). The
/// discriminator and coherent paths only work inside them.
#[derive(Clone, Copy)]
pub struct Activity<'a> {
    pub resolved: u64,
    spans: &'a std::collections::VecDeque<(u64, u64)>,
}

impl Activity<'_> {
    /// The squelch needs a few bits of a burst to open (more on a weak
    /// one), and the coherent path anchors on the training sequence at
    /// the very start: an opening counts from this many samples earlier.
    const LEAD: u64 = (16 * SPB) as u64;

    /// Is sample `at` (below `resolved`) inside a qualifying opening?
    pub fn active(&self, at: u64) -> bool {
        self.spans.iter().rev().any(|&(s, e)| s <= at + Self::LEAD && at < e)
    }

    /// The first sample at or after `at` inside a qualifying opening
    /// (`None` when nothing known lies ahead).
    pub fn next_active(&self, at: u64) -> Option<u64> {
        self.spans
            .iter()
            .find(|&&(_, e)| at < e)
            .map(|&(s, _)| s.saturating_sub(Self::LEAD).max(at))
    }
}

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
    /// Filtered samples awaiting the lanes, and the floor after each
    /// bit's update (the energy gate uses the floor as it stood when
    /// the frame ended).
    delay: Vec<Complex<f32>>,
    floor_hist: Vec<f32>,
    /// First sample of the squelch opening in progress, and whether it
    /// already qualified (it is then the last entry of `spans`).
    open_start: Option<u64>,
    open_listed: bool,
    /// Qualifying openings `[start, end)`, oldest first.
    spans: std::collections::VecDeque<(u64, u64)>,
    /// Index ranges of the last `process` call's input with the
    /// squelch open.
    open_runs: Vec<(usize, usize)>,
    /// Cumulative power up to the newest sample.
    cum: f64,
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
            delay: vec![Complex::new(0.0, 0.0); DELAY_RING],
            floor_hist: vec![1e-20; FLOOR_RING],
            open_start: None,
            open_listed: false,
            spans: std::collections::VecDeque::new(),
            open_runs: Vec::new(),
            cum: 0.0,
        }
    }

    /// Where the squelch was open in the last `process` call's input,
    /// as index ranges in order (no lookahead: open as soon as the
    /// power rises).
    pub fn open_runs(&self) -> &[(usize, usize)] {
        &self.open_runs
    }

    /// The openings long enough to hold a frame, settled up to the
    /// sample the lanes have reached.
    pub fn activity(&self) -> Activity<'_> {
        // An opening is listed LOOKAHEAD after it starts and counts from
        // LEAD before that, so only samples older than both are settled.
        let behind = LOOKAHEAD as u64 + Activity::LEAD;
        Activity { resolved: self.n.saturating_sub(behind), spans: &self.spans }
    }

    /// Mean power over the `len` samples ending at sample `newest`.
    fn mean_power(&self, newest: u64, len: usize) -> f32 {
        let len = (len.clamp(1, POW_HIST - 1) as u64).min(newest).max(1);
        let now = (newest as usize) & (POW_HIST - 1);
        let then = ((newest - len) as usize) & (POW_HIST - 1);
        ((self.pow_cum[now] - self.pow_cum[then]) / len as f64) as f32
    }

    /// Mean power over the `len` samples ending at sample `newest`,
    /// relative to the noise floor as it stood then.
    fn snr_over(&self, newest: u64, len: usize) -> f32 {
        let len = (len.clamp(1, POW_HIST - 1) as u64).min(newest).max(1);
        let now = (newest as usize) & (POW_HIST - 1);
        let then = ((newest - len) as usize) & (POW_HIST - 1);
        let e = self.pow_cum[now] - self.pow_cum[then];
        // Floor updates happen on every fifth sample, before its lane.
        let floor = self.floor_hist[(((newest + 1) / SPB as u64) as usize) & (FLOOR_RING - 1)];
        (e / len as f64) as f32 / floor
    }

    /// `m` is the sample whose lane delivered the frame.
    fn gate(&self, f: AisFrame, m: u64, out: &mut Vec<(AisFrame, u64, u64)>) {
        // Frame span: stuffed payload + FCS + both flags.
        let bits = f.wire_bytes.len() * 8 * 21 / 20 + 16;
        if (1..=27).contains(&f.msg_type) && self.snr_over(m, bits * SPB) >= ENERGY_GATE {
            // (frame, first sample, last sample) in this demod's sample
            // count; the preamble precedes the span by 24 bits.
            let end = m + 1;
            out.push((f, end.saturating_sub(((bits + 24) * SPB) as u64), end));
        }
    }

    /// Feed channel IQ; FCS-valid frames that pass the energy gate are
    /// appended to `out` with the sample span they cover (the same burst
    /// may arrive from several lanes: the caller dedups by content).
    /// Frames arrive [`LOOKAHEAD`] samples after their last bit.
    pub fn process(&mut self, input: &[Complex<f32>], out: &mut Vec<(AisFrame, u64, u64)>) {
        const D: u64 = LOOKAHEAD as u64;
        self.open_runs.clear();
        let mut run_start = (self.hang > 0).then_some(0usize);
        let mut got: Vec<AisFrame> = Vec::new();
        // This loop sees every channel sample, the lanes only a few
        // percent of them: its state lives in locals.
        let mut n = self.n;
        let mut cum = self.cum;
        let mut blk = self.blk;
        let mut phase = (n % SPB as u64) as usize;
        let (mut x1, mut x2) = (self.x1, self.x2);
        // The qualifying opening the delayed sample can lie in (only
        // the newest one), empty when there is none.
        let (mut lo, mut hi) = self.spans.back().copied().unwrap_or((u64::MAX, 0));
        for (idx, &x) in input.iter().enumerate() {
            // Power bookkeeping (cumulative sum over a ring; f64 so the
            // running difference does not lose precision).
            let p = x.norm_sqr();
            cum += p as f64;
            self.pow_cum[(n as usize) & (POW_HIST - 1)] = cum;
            blk += p;
            phase += 1;
            if phase == SPB {
                phase = 0;
                self.floor.update(blk / SPB as f32);
                blk = 0.0;
                let floor = self.floor.get();
                self.floor_hist[(((n + 1) / SPB as u64) as usize) & (FLOOR_RING - 1)] = floor;
                let recent = self.mean_power(n, SQUELCH_BITS * SPB);
                if recent >= SQUELCH_OPEN * floor {
                    self.hang = SQUELCH_HANG;
                    if self.open_start.is_none() {
                        self.open_start = Some(n);
                        self.open_listed = false;
                        run_start = Some(idx);
                    }
                } else if self.hang > 0 {
                    self.hang -= 1;
                    if self.hang == 0 {
                        if let Some(start) = run_start.take() {
                            self.open_runs.push((start, idx));
                        }
                        if self.open_start.take().is_some() && self.open_listed {
                            if let Some(last) = self.spans.back_mut() {
                                last.1 = n;
                                hi = n;
                            }
                        }
                    }
                }
            }
            if let (Some(start), false) = (self.open_start, self.open_listed) {
                if n - start >= D {
                    self.open_listed = true;
                    self.spans.push_back((start, u64::MAX));
                    if self.spans.len() > SPAN_HISTORY {
                        self.spans.pop_front();
                    }
                    (lo, hi) = (start, u64::MAX);
                }
            }
            self.delay[(n as usize) & (DELAY_RING - 1)] = x + x1 + x2;
            x2 = x1;
            x1 = x;
            n += 1;

            // The lanes take the sample from LOOKAHEAD ago, if it lies
            // in an opening that qualified.
            let m = (n - 1).wrapping_sub(D);
            if m < lo || m >= hi {
                continue;
            }
            let s = self.delay[(m as usize) & (DELAY_RING - 1)];
            let lane = (m % SPB as u64) as usize;
            let renorm = (m + 1) & 1023 == 0;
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
            for g in got.drain(..) {
                self.gate(g, m, out);
            }
        }
        if let Some(start) = run_start {
            self.open_runs.push((start, input.len()));
        }
        (self.n, self.cum, self.blk, self.x1, self.x2) = (n, cum, blk, x1, x2);
        // Keep the cumulative sums bounded (rebase occasionally).
        if self.n & ((1 << 22) - 1) < input.len() as u64 {
            let base = self.cum;
            for v in &mut self.pow_cum {
                *v -= base;
            }
            self.cum = 0.0;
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
    fn only_openings_long_enough_for_a_frame_qualify() {
        // Noise, a 60-bit blip of carrier, noise, a real burst, noise:
        // the blip opens the squelch but cannot hold a frame, so it
        // never becomes an active span; the burst does, lead included.
        let msg = payload_to_bits("177KQJ5000G?tO`K>RA1wUbN0TKH");
        let burst = burst_iq_gmsk(&msg, 48_000.0, 0.0, 0.5);
        let (blip_at, burst_at) = (3000usize, 6000usize);
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut iq: Vec<Complex<f32>> = (0..burst_at + burst.len() + 4000)
            .map(|_| Complex::new(noise(&mut seed), noise(&mut seed)) * 0.02)
            .collect();
        for v in &mut iq[blip_at..blip_at + 60 * SPB] {
            *v += Complex::new(0.5, 0.0);
        }
        for (k, v) in burst.iter().enumerate() {
            iq[burst_at + k] += v;
        }
        let mut d = LocalPhaseDemod::default();
        let mut out = Vec::new();
        for c in iq.chunks(480) {
            d.process(c, &mut out);
        }
        assert!(out.iter().any(|(f, _, _)| f.mmsi == 477_553_000), "{} frames", out.len());
        let act = d.activity();
        assert!(act.resolved > (burst_at + burst.len()) as u64);
        assert!(!act.active((blip_at + 30 * SPB) as u64), "blip must not qualify");
        assert!(act.active((burst_at + burst.len() / 2) as u64), "burst must qualify");
        assert!(act.active(burst_at as u64 - 8 * SPB as u64), "lead before the burst");
        assert_eq!(act.next_active(blip_at as u64).map(|s| s < burst_at as u64), Some(true));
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
