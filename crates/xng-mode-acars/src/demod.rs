//! ACARS MSK demodulator.
//!
//! Input: complex channel IQ at 24 kHz (10 samples/bit at 2400 bd), AM
//! carrier with audio MSK tones at 1200/2400 Hz.
//!
//! Chain: coherent AM detection ([`CoherentAm`]) → DC block → complex mix by
//! −1800 Hz (the tone midpoint) → 1300 Hz lowpass → bit timing from the
//! zero crossings of a per-sample frequency discriminator → coherent MSK
//! decisions ([`MskDetector`]) at the bit boundaries.
//!
//! ## Why coherent, twice
//!
//! Until 2026-12 both stages were noncoherent: the AM envelope `|IQ|`, then
//! the discriminator integrated over each bit to pick 1200 or 2400 Hz, with
//! the ARINC 618 differential rule (1200 Hz = bit change) applied to the tone
//! decisions. That cost twice:
//!
//! - One wrong tone decision inverts every later bit until the next wrong
//!   one. Odd parity survives an inverted character, so these runs (spaces
//!   read as `_`) slipped past the parity check and needed a dedicated
//!   repair (`frame::correct_tone_errors`).
//! - The envelope detector has a threshold: below a few dB of carrier to
//!   noise in the channel, `|carrier + noise|` is mostly noise and the tones
//!   are lost before the MSK stage ever sees them.
//!
//! MSK with h = 1/2 is offset QPSK with half-sine pulses: at each bit
//! boundary the tone phase sits on one of four points a quarter turn apart,
//! alternating between the I and Q axes. The differential tone rule makes the
//! transmitted bit equal to the sign of that projection (up to one polarity
//! for the whole burst, which the deframer already hunts). A matched filter
//! centred on the boundary and a decision-directed phase loop read the bit
//! straight off it, so a wrong decision costs one bit — which parity flags
//! and the syndrome FEC repairs — instead of a stretch.
//!
//! The AM carrier is likewise recovered (frequency from lag products, phase
//! from a centred average that nulls both tones) and the audio is read as
//! the in-phase component, which has no threshold.
//!
//! CRC-OK out of 400 bursts (`examples/sensitivity.rs`, clean channel,
//! ungated, identical noise; sigma is per I/Q component against a 0.5
//! carrier):
//!
//! | sigma | 0.15 | 0.20 | 0.25 | 0.30 | 0.35 | 0.40 |
//! |---|---|---|---|---|---|---|
//! | envelope + discriminator (before) | 393 | 301 | 38 | 0 | 0 | 0 |
//! | envelope + coherent MSK | 399 | - | 371 | 225 | 1 | 0 |
//! | coherent AM + coherent MSK (shipped) | 396 | 384 | 380 | 348 | 244 | 48 |
//!
//! About 3 dB from the MSK stage and 1.5-2 dB more from the AM stage. With
//! the carrier 700 Hz or -2400 Hz off: 389/385/372/361/256/53 and
//! 389/384/375/349/240/50 (the carrier recovery reaches ±6 kHz, wider than
//! the channel).
//!
//! On the Opflasher recording (`acars_100k.cs16`) with noise added, frames
//! with a good CRC, this demod / the old one / acarsdec 3.7 (on the 12.5 kHz
//! AM WAV made from the same IQ): as recorded 18/16/18, +6 dB noise
//! 17/7/14, +2 dB 13/4/7, 0 dB 9/1/3.

use crate::squelch::{Gate, Squelch};
use crate::CHANNEL_RATE;
use num_complex::Complex;
use std::collections::VecDeque;
use xng_dsp::{lowpass_taps, Fir, Nco};

const BAUD: f64 = 2400.0;
pub(crate) const SAMPLES_PER_BIT: usize = 10;
const TONE_MID_HZ: f64 = 1800.0;
const AUDIO_LPF_CUTOFF: f64 = 1300.0;
/// Sizing here is set by **sensitivity**, not by image rejection: 51 taps
/// already puts the −3000 Hz mixing image 83 dB down, far below the capture's
/// noise floor, yet decode yield kept improving well past that (measured with
/// the noncoherent detector, 400 bursts per σ: 51 taps 336/262/133, 121 taps
/// 361/295/175 at σ 0.18/0.20/0.22). Do not trim it without re-running
/// `examples/sensitivity.rs` against the REAL demod — a reimplemented chain
/// gives misleadingly flat results. ~1.2% of one core across 16 channels
/// (`examples/cpu_budget.rs`).
const AUDIO_LPF_TAPS: usize = 121;
/// Envelope DC tracker: fc ≈ alpha·fs/2π ≈ 19 Hz, settles within the pre-key.
const DC_ALPHA: f32 = 0.005;
/// Timing loop gain (fraction of the phase error applied per zero crossing).
const TIMING_GAIN: f64 = 0.15;
/// Samples without a zero crossing after which the timing is taken as lost:
/// 12 bits. The pre-key is one tone with no transitions, so the timing loop
/// free-runs through it and meets the sync up to half a bit off.
const ACQUIRE_AFTER: usize = 12 * SAMPLES_PER_BIT;
/// Crossings after such a quiet spell that use [`ACQUIRE_GAIN`]. At
/// [`TIMING_GAIN`] alone a half-bit error takes about 15 crossings to pull
/// in, past the sync and into the header, and the phase loop slips on the
/// way: a strong burst could fail outright depending on where its pre-key
/// fell on the sample grid (16 of 400 clean bursts at sigma 0.20 in
/// `examples/sensitivity.rs`, and real frames at -54 dBFS off air).
/// 4 x 0.6 measured best across sigma; 3 x 0.8 gains a little at the top
/// and loses at 0.35, 6 x 0.4 the reverse.
const ACQUIRE_CROSSINGS: u8 = 4;
const ACQUIRE_GAIN: f64 = 0.6;
/// Envelope power smoothing factor for the level estimate.
const LEVEL_ALPHA: f32 = 0.005;
/// Noise-floor EMA factor (slower than the level tracker).
const NOISE_ALPHA: f32 = 0.002;
/// A sample more than this multiple above the running floor is treated as
/// signal (a burst) and excluded from the noise EMA, so a long transmission
/// can't drag the floor up to the carrier level. The pure-noise tail above
/// this is negligible (~e^-8), so the silence estimate stays ~unbiased.
const NOISE_GATE: f32 = 8.0;
/// Per-(above-gate-)sample multiplicative up-creep that lets a too-low frozen
/// floor re-converge (see `process`). Deliberately tiny and decoupled from
/// `NOISE_ALPHA`: this fires on every in-burst sample at the 24 kHz channel
/// rate, so at 2e-5 a worst-case ~250 ms contiguous burst lifts the floor only
/// ~0.5 dB (negligible, reporting-only), while a genuinely stuck floor still
/// recovers over a few seconds of channel activity.
const NOISE_RECOVER: f32 = 2.0e-5;

/// Carrier phase reference window in samples: 2.5 ms, a whole number of
/// periods of both 1200 and 2400 Hz, so the MSK sidebands cancel in it.
/// 40-120 measured the same; 60 sits in the middle.
const CAM_WIN: usize = 60;
/// Lag of the fine carrier-frequency product: unambiguous to ±1200 Hz, the
/// lag-2 product picks the alias (±6 kHz).
const CAM_LAG: usize = 10;
/// EMA factor of the lag products (~10 ms).
const CAM_ALPHA: f32 = 0.004;
/// Samples between carrier-frequency updates. Every sample buys ~3% more
/// frames at the very bottom (σ 0.35) for +60% channel CPU; 16 does not.
const CAM_UPDATE: usize = 16;

/// MSK matched-filter half width in samples (one bit).
const MF_HALF: usize = SAMPLES_PER_BIT;
/// Filtered samples kept for the matched filter (two bits plus slack).
const HIST: usize = 64;
/// Filtered samples kept per channel for burst-buffered timing retry on CRC
/// failures (1.2 s at 24 kHz = ~230 KB/channel; covers the longest ~0.83 s
/// ACARS block plus pre-key lead-in).
const RETRY_RING: usize = 28_800;
/// MSK phase loop gains per bit (proportional, integral). Picked on the
/// Opflasher recording with added noise (the most frames at every level;
/// 0.1 / 0.005 lost one frame at 40 dB and two at 0 dB). The simulated burst
/// prefers 0.1 / 0.005 by a few % at σ 0.35: its tones are perfectly steady.
const MSK_ALPHA: f32 = 0.15;
const MSK_BETA: f32 = 0.01;
/// Largest tone-frequency error the MSK loop follows, rad per bit (0.03 =
/// 11 Hz). Without the clamp the integrator random-walks on noise between
/// bursts and half the bursts arrive with the loop far off.
const NU_MAX: f32 = 0.03;

/// Coherent AM detector.
///
/// The carrier frequency comes from the angle of smoothed lag products
/// (`x[n]·conj(x[n-L])`; the symmetric AM sidebands add a real factor and do
/// not bias it), the carrier phase from a centred average of the derotated
/// signal over [`CAM_WIN`] samples, and the output is each sample's
/// component along that phase.
struct CoherentAm {
    buf: [Complex<f32>; CAM_WIN + 1],
    lagbuf: [Complex<f32>; CAM_LAG],
    prev2: [Complex<f32>; 2],
    n: usize,
    acf: Complex<f32>,
    acf2: Complex<f32>,
    rot: Complex<f32>,
    step_rot: Complex<f32>,
    sum: Complex<f32>,
}

impl CoherentAm {
    fn new() -> Self {
        let zero = Complex::new(0.0, 0.0);
        Self {
            buf: [zero; CAM_WIN + 1],
            lagbuf: [zero; CAM_LAG],
            prev2: [zero; 2],
            n: 0,
            acf: zero,
            acf2: zero,
            rot: Complex::new(1.0, 0.0),
            step_rot: Complex::new(1.0, 0.0),
            sum: zero,
        }
    }

    /// One channel sample in, one audio sample out (delayed by `CAM_WIN/2`).
    fn step(&mut self, x: Complex<f32>) -> f32 {
        let old = self.lagbuf[self.n % CAM_LAG];
        self.lagbuf[self.n % CAM_LAG] = x;
        self.acf += (x * old.conj() - self.acf) * CAM_ALPHA;
        let old2 = self.prev2[self.n % 2];
        self.prev2[self.n % 2] = x;
        self.acf2 += (x * old2.conj() - self.acf2) * CAM_ALPHA;
        if self.n.is_multiple_of(CAM_UPDATE) {
            let coarse = self.acf2.im.atan2(self.acf2.re) / 2.0;
            let fine = self.acf.im.atan2(self.acf.re);
            let lag = CAM_LAG as f32;
            let k = ((coarse * lag - fine) / std::f32::consts::TAU).round();
            let w = (fine + k * std::f32::consts::TAU) / lag;
            let (s, c) = w.sin_cos();
            self.step_rot = Complex::new(c, -s);
            // Renormalise the rotator against rounding drift.
            self.rot /= self.rot.norm_sqr().sqrt();
        }
        self.rot *= self.step_rot;
        let d = x * self.rot;
        let len = self.buf.len();
        let leaving = self.buf[self.n % len];
        self.buf[self.n % len] = d;
        self.sum += d - leaving;
        self.n += 1;
        let mid = self.buf[(self.n + len - 1 - CAM_WIN / 2) % len];
        let m = self.sum.norm_sqr().sqrt();
        if m > 0.0 {
            (mid * self.sum.conj()).re / m
        } else {
            0.0
        }
    }
}

/// Coherent MSK bit decisions at the bit boundaries.
struct MskDetector {
    hist: [Complex<f32>; HIST],
    /// Samples written to `hist` so far.
    n: u64,
    /// Bit boundaries (absolute sample positions) waiting for the second
    /// half of their matched-filter window.
    pending: VecDeque<f64>,
    /// Boundary counter mod 4: undoes the quarter turn per bit.
    k: u8,
    /// Phase loop state: carrier phase (rad) and frequency (rad per bit).
    theta: f32,
    nu: f32,
    /// Matched-filter magnitude EMA, scales the soft output.
    amp: f32,
}

impl MskDetector {
    fn new() -> Self {
        Self {
            hist: [Complex::new(0.0, 0.0); HIST],
            n: 0,
            pending: VecDeque::new(),
            k: 0,
            theta: 0.0,
            nu: 0.0,
            amp: 0.0,
        }
    }

    /// Matched filter (half-cosine over ±1 bit) centred on sample `t`.
    fn mf(&self, t: f64) -> Complex<f32> {
        let lo = (t - MF_HALF as f64).ceil().max(0.0) as u64;
        let hi = ((t + MF_HALF as f64).floor() as u64).min(self.n.saturating_sub(1));
        let lo = lo.max(self.n.saturating_sub(HIST as u64));
        let mut acc = Complex::new(0.0f32, 0.0);
        for i in lo..=hi {
            let w = (std::f64::consts::FRAC_PI_2 * (i as f64 - t) / MF_HALF as f64).cos() as f32;
            acc += self.hist[(i % HIST as u64) as usize] * w;
        }
        acc
    }

    /// Store one filtered sample; emit the decisions whose window is now
    /// complete, optionally recording each bit's filtered-stream position.
    fn push(
        &mut self,
        y: Complex<f32>,
        bits: &mut Vec<u8>,
        mut soft: Option<&mut Vec<f32>>,
        mut pos: Option<&mut Vec<u64>>,
    ) {
        self.hist[(self.n % HIST as u64) as usize] = y;
        self.n += 1;
        while let Some(&t) = self.pending.front() {
            if (self.n as f64) <= t + MF_HALF as f64 + 1.0 {
                break;
            }
            self.pending.pop_front();
            // Undo the quarter turn per bit, then the carrier phase.
            let walk = match self.k {
                0 => Complex::new(1.0, 0.0),
                1 => Complex::new(0.0, -1.0),
                2 => Complex::new(-1.0, 0.0),
                _ => Complex::new(0.0, 1.0),
            };
            self.k = (self.k + 1) & 3;
            let (s, c) = self.theta.sin_cos();
            let u = self.mf(t) * walk * Complex::new(c, -s);
            let mag = u.norm_sqr().sqrt();
            if mag > 0.0 {
                let e = u.re.signum() * u.im / mag;
                self.nu = (self.nu + MSK_BETA * e).clamp(-NU_MAX, NU_MAX);
                self.theta += MSK_ALPHA * e + self.nu;
                if self.theta > std::f32::consts::PI {
                    self.theta -= std::f32::consts::TAU;
                } else if self.theta < -std::f32::consts::PI {
                    self.theta += std::f32::consts::TAU;
                }
            }
            self.amp += 0.05 * (mag - self.amp);
            if let Some(soft) = soft.as_deref_mut() {
                soft.push(u.re.abs() / self.amp.max(1e-9) * 5.0);
            }
            if let Some(pos) = pos.as_deref_mut() {
                pos.push(t.round().max(0.0) as u64);
            }
            bits.push((u.re >= 0.0) as u8);
        }
    }

    /// A bit boundary fell at absolute sample position `t`.
    fn boundary(&mut self, t: f64) {
        self.pending.push_back(t);
    }
}

pub struct MskDemod {
    mix: Nco,
    lpf: Fir,
    mixed: Vec<Complex<f32>>,
    filtered: Vec<Complex<f32>>,
    prev_sample: Complex<f32>,
    prev_disc: f32,
    /// Bit-timing phase in samples, advances by 1 per sample, wraps at
    /// SAMPLES_PER_BIT (the bit boundary).
    timing: f64,
    /// Filtered samples since the discriminator last crossed zero.
    since_crossing: usize,
    /// Crossings left at [`ACQUIRE_GAIN`] (see [`ACQUIRE_AFTER`]).
    acquiring: u8,
    /// Smoothed envelope power for RSSI.
    level: f32,
    /// DC (carrier level) tracker of the coherent AM output.
    dc: f32,
    /// Noise-floor estimate: envelope power EMA over inter-burst silence
    /// (gated by `NOISE_GATE`). 0.0 until the first sample seeds it.
    noise: f32,
    /// Presence gate. Everything from the NCO mix downstream runs only on the
    /// samples this passes; the AM detector and the EMAs above run always.
    squelch: Squelch,
    am: CoherentAm,
    msk: MskDetector,
    /// Circular history of recent `filtered` samples for fixed-clock retry.
    retry_ring: Vec<Complex<f32>>,
}

impl MskDemod {
    pub fn new() -> Self {
        assert_eq!(CHANNEL_RATE as usize, (BAUD as usize) * SAMPLES_PER_BIT);
        Self {
            mix: Nco::new(TONE_MID_HZ, CHANNEL_RATE),
            lpf: Fir::new(lowpass_taps(AUDIO_LPF_CUTOFF / CHANNEL_RATE, AUDIO_LPF_TAPS)),
            mixed: Vec::new(),
            filtered: Vec::new(),
            prev_sample: Complex::new(0.0, 0.0),
            prev_disc: 0.0,
            timing: 0.0,
            since_crossing: 0,
            acquiring: 0,
            level: 0.0,
            dc: 0.0,
            noise: 0.0,
            squelch: Squelch::new(),
            am: CoherentAm::new(),
            msk: MskDetector::new(),
            retry_ring: vec![Complex::new(0.0, 0.0); RETRY_RING],
        }
    }

    /// Hold the presence gate open regardless of signal level.
    ///
    /// The decoder asserts this while its deframer is part-way through a block
    /// so a frame can never be truncated by the gate closing under it, and
    /// holding it from the first sample disables gating altogether.
    pub fn hold_squelch_open(&mut self, hold: bool) {
        self.squelch.hold_open(hold);
    }

    /// Feed channel IQ; append hard bit decisions to `bits`.
    ///
    /// The AM detector and the level EMAs run on every sample, but only the
    /// samples the presence gate passes go on to the mix, the lowpass and the
    /// bit loop — on an idle channel that is almost none of them. The gate
    /// also replays a short pre-roll when it opens; see [`crate::squelch`]
    /// for why that is belt-and-braces rather than load-bearing.
    pub fn process(&mut self, input: &[Complex<f32>], bits: &mut Vec<u8>) {
        self.process_soft(input, bits, None);
    }

    /// [`Self::process`], also appending each bit's reliability to `soft`
    /// when given: the size of the bit's coherent projection against the
    /// burst's typical size (about 5 on a clean signal), so small means the
    /// decision was close. The deframer uses it to find the bits most likely
    /// to be wrong (see [`crate::frame`]).
    pub fn process_soft(&mut self, input: &[Complex<f32>], bits: &mut Vec<u8>, soft: Option<&mut Vec<f32>>) {
        self.process_soft_inner(input, bits, soft, None);
    }

    /// Like [`Self::process_soft`], also recording each bit's filtered-stream
    /// sample index for burst-buffered timing retry.
    pub(crate) fn process_soft_tagged(
        &mut self,
        input: &[Complex<f32>],
        bits: &mut Vec<u8>,
        soft: &mut Vec<f32>,
        pos: &mut Vec<u64>,
    ) {
        self.process_soft_inner(input, bits, Some(soft), Some(pos));
    }

    fn process_soft_inner(
        &mut self,
        input: &[Complex<f32>],
        bits: &mut Vec<u8>,
        mut soft: Option<&mut Vec<f32>>,
        mut bit_pos: Option<&mut Vec<u64>>,
    ) {
        // Coherent AM → DC block → complex, mixed down by the tone midpoint.
        self.mixed.clear();
        for x in input {
            let p = x.norm_sqr();
            self.level += LEVEL_ALPHA * (p - self.level);
            // Noise floor: seed on the first sample, then track only samples
            // near the floor (silence); freeze on bursts. A high seed (tuned
            // in mid-burst) self-corrects, since silence samples fall well
            // below the gate and pull it back down.
            if self.noise == 0.0 {
                self.noise = p;
            } else if p < self.noise * NOISE_GATE {
                self.noise += NOISE_ALPHA * (p - self.noise);
            } else {
                // Tiny up-creep on above-gate samples so a too-LOW floor can
                // re-converge — an anomalously low first sample (a deep fade)
                // would otherwise leave every later silence sample above the
                // gate and freeze the floor low for the whole session,
                // inflating snr_db. NOISE_RECOVER is sized for the per-sample
                // channel rate (see its doc); a correct floor is dominated by
                // the silence EMA above and only creeps <1 dB on long bursts.
                self.noise *= 1.0 + NOISE_RECOVER;
            }
            let audio = self.am.step(*x);
            self.dc += DC_ALPHA * (audio - self.dc);
            let value = audio - self.dc;
            match self.squelch.step(value) {
                Gate::Closed => {}
                Gate::Open => self.mixed.push(Complex::new(value, 0.0)),
                Gate::Opening(n) => {
                    // Replay the burst's lead-in so the lowpass is primed and
                    // the timing loop has something to lock to before the
                    // frame content arrives, rather than starting from a step.
                    self.mixed
                        .extend(self.squelch.preroll(n).iter().map(|&v| Complex::new(v, 0.0)));
                    self.mixed.push(Complex::new(value, 0.0));
                }
            }
        }
        if self.mixed.is_empty() {
            return;
        }
        self.mix.mix(&mut self.mixed);

        self.filtered.clear();
        self.lpf.process(&self.mixed, &mut self.filtered);

        for &y in &self.filtered {
            let pos = self.msk.n;
            self.retry_ring[(pos % RETRY_RING as u64) as usize] = y;
            self.msk.push(y, bits, soft.as_deref_mut(), bit_pos.as_deref_mut());

            // Frequency discriminator for the timing loop only: the imaginary
            // part of y·conj(prev) over its magnitude is sin(Δφ), whose sign
            // changes where the tone does, i.e. at bit boundaries. The divide
            // keeps loud noisy samples from dominating; `norm_sqr().sqrt()`
            // avoids the out-of-line `hypot`.
            let d = y * self.prev_sample.conj();
            let mag = d.norm_sqr().sqrt();
            let disc = if mag > 0.0 { d.im / mag } else { 0.0 };
            self.prev_sample = y;

            // Timing: tone transitions cross zero at bit boundaries
            // (timing == 0 mod SAMPLES_PER_BIT). Nudge the phase so
            // crossings align with the boundary.
            if disc != 0.0 && self.prev_disc != 0.0 && (disc < 0.0) != (self.prev_disc < 0.0) {
                let spb = SAMPLES_PER_BIT as f64;
                let err = self.timing - (self.timing / spb).round() * spb;
                if self.since_crossing >= ACQUIRE_AFTER {
                    self.acquiring = ACQUIRE_CROSSINGS;
                }
                let gain = if self.acquiring > 0 {
                    self.acquiring -= 1;
                    ACQUIRE_GAIN
                } else {
                    TIMING_GAIN
                };
                self.timing -= gain * err;
                self.since_crossing = 0;
            }
            self.since_crossing = self.since_crossing.saturating_add(1);
            self.prev_disc = disc;

            self.timing += 1.0;
            if self.timing >= SAMPLES_PER_BIT as f64 {
                self.timing -= SAMPLES_PER_BIT as f64;
                // The boundary fell `timing` samples before this one.
                self.msk.boundary(pos as f64 - self.timing);
            }
        }
    }

    /// Smoothed envelope level in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }

    /// Noise-floor estimate in dBFS (envelope power over silence).
    pub fn noise_dbfs(&self) -> f32 {
        10.0 * self.noise.max(1e-12).log10()
    }

    /// Current end index of the filtered-sample stream.
    pub(crate) fn filtered_pos(&self) -> u64 {
        self.msk.n
    }

    /// Copy the buffered `filtered` samples spanning `[start, end)` into `out`.
    pub(crate) fn copy_filtered_window(&self, start: u64, end: u64, out: &mut Vec<Complex<f32>>) {
        out.clear();
        let avail_end = self.msk.n;
        let avail_start = avail_end.saturating_sub(RETRY_RING as u64);
        let lo = start.max(avail_start);
        let hi = end.min(avail_end);
        if hi <= lo {
            return;
        }
        out.reserve((hi - lo) as usize);
        let ring_len = RETRY_RING as u64;
        let mut idx = lo;
        while idx < hi {
            let off = (idx % ring_len) as usize;
            let take = ((hi - idx) as usize).min(RETRY_RING - off);
            out.extend_from_slice(&self.retry_ring[off..off + take]);
            idx += take as u64;
        }
    }

    /// Re-demodulate a buffered slice of `filtered` samples using a fresh
    /// coherent [`MskDetector`] on a fixed `SAMPLES_PER_BIT` clock at sub-bit
    /// phase `phase` (bypassing the noisy FM-discriminator timing loop).
    pub(crate) fn demod_fixed_phase(
        filtered: &[Complex<f32>],
        phase: f64,
        bits: &mut Vec<u8>,
        soft: &mut Vec<f32>,
    ) {
        bits.clear();
        soft.clear();
        let mut msk = MskDetector::new();
        let mut next_t = phase;
        for &y in filtered {
            let pos = msk.n as f64;
            msk.push(y, bits, Some(soft), None);
            if pos >= next_t {
                msk.boundary(next_t);
                next_t += SAMPLES_PER_BIT as f64;
            }
        }
    }
}

impl Default for MskDemod {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Deterministic Gaussian generator (Box-Muller over xorshift) — no rand dep.
    struct Gauss(u64);
    impl Gauss {
        fn u(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            ((self.0 >> 11) as f64 + 1.0) / ((1u64 << 53) as f64 + 2.0)
        }
        fn z(&mut self) -> f32 {
            let (u1, u2) = (self.u(), self.u());
            ((-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()) as f32
        }
    }

    // The noise-floor estimate over pure complex AWGN must converge to the
    // analytic envelope power 2·sigma^2 (independent ground truth — NOT a
    // demod loopback), and scale correctly in dB when sigma changes.
    #[test]
    fn noise_floor_tracks_known_awgn_power() {
        let floor_dbfs = |sigma: f32| -> f32 {
            let mut g = Gauss(0xC0FF_EE12_3456_789B);
            let input: Vec<Complex<f32>> =
                (0..80_000).map(|_| Complex::new(g.z() * sigma, g.z() * sigma)).collect();
            let mut d = MskDemod::new();
            let mut bits = Vec::new();
            d.process(&input, &mut bits);
            d.noise_dbfs()
        };

        let sigma = 0.03f32;
        let expected = 10.0 * (2.0 * sigma * sigma).log10();
        let got = floor_dbfs(sigma);
        assert!((got - expected).abs() < 1.0, "floor {got} dBFS vs analytic {expected} dBFS");

        // Doubling sigma raises the measured floor by 10·log10(4) ≈ 6.02 dB.
        let louder = floor_dbfs(sigma * 2.0);
        assert!((louder - got - 6.02).abs() < 1.0, "Δ {} dB vs 6.02", louder - got);
    }
}
