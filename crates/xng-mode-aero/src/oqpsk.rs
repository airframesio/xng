//! 10.5 kbps A-QPSK (OQPSK) P-channel support (ported from JAERO
//! `oqpskdemodulator.cpp` / `aerol.cpp` OQPSK framing).
//!
//! OQPSK at 5250 symbols/s: I and Q rails each carry 5250 bps with the Q
//! rail offset half a symbol; the combined bit stream is 10500 bps with
//! bits alternating rails. Frames: 64-bit unique word (the 32-bit UW
//! 0xE15AE893 carried on *each* rail, bits interleaved), 16-bit header,
//! 178 dummy bits, then 4992 coded bits (one 64×78 interleaver block).
//!
//! Rail conventions (which rail is "even", per-rail polarity) are
//! resolved by the UW search over all hypotheses, so transmitter
//! conventions self-correct.

use crate::frame::{self, FrameDecoder};
use crate::su;
use num_complex::Complex;
use xng_dsp::Fir;

pub const BIT_RATE: u32 = 10_500;
pub const SYMBOL_RATE: f64 = 5_250.0;
pub const CHANNEL_RATE_HR: f64 = 48_000.0;
const UW32: u32 = frame::UW;
/// Header + dummy section between the UW and the coded block.
pub const HR_SKIP_BITS: usize = 16 + 178;
pub const HR_CODED_BITS: usize = 64 * 78;

/// Strobe point within the 10.5 kHz timing-oscillator cycle (JAERO `ee`).
const STROBE_POINT: f64 = 0.65;
/// MSE below this counts as carrier lock (JAERO `signalthreshold`).
const LOCK_MSE: f32 = 0.5;
/// |E[u⁴]| needed to declare lock (stationary constellation).
const LOCK_QUAD: f32 = 0.4;
/// Weaker |E[u⁴]| that still acquires once the coarse spectral estimate
/// agrees the carrier is on frequency (weak signals never reach
/// [`LOCK_QUAD`]).
const LOCK_QUAD_WEAK: f32 = 0.2;
/// Lock is held until the constellation error passes this …
const LOCK_MSE_HOLD: f32 = 0.65;
/// … or the 4th-power statistic falls to what a spinning constellation
/// gives (EMA of random unit phasors over ~400 points: ≈0.05).
const LOCK_QUAD_HOLD: f32 = 0.1;
/// A held lock whose coarse estimate is further off than this is false.
const LOCK_CFO_HZ: f64 = 4.0;
/// The coarse search covers this far to either side of the channel, 2.3 ppm at
/// 1545 MHz. Further off, the channel filter starts to cut into the signal.
const MAX_CFO_HZ: f64 = 3_500.0;
/// FFT length for coarse-CFO acquisition while unlocked (JAERO's coarse
/// estimator also works on a 2^14 baseband spectrum).
const ACQ_FFT: usize = 16_384;

/// Direct-form-II-transposed biquad (JAERO `IIR` with 3 a/b points).
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    fn new(b: [f32; 3], a: [f32; 2]) -> Self {
        Self { b, a, z: [0.0; 2] }
    }
    fn run(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
    fn reset(&mut self) {
        self.z = [0.0; 2];
    }
}

/// Fixed fractional delay with linear interpolation (JAERO `Delay`).
struct FracDelay {
    buf: Vec<f32>,
    pos: usize,
    delay: f64,
}

impl FracDelay {
    fn new(delay: f64) -> Self {
        Self { buf: vec![0.0; delay.ceil() as usize + 2], pos: 0, delay }
    }
    fn run(&mut self, x: f32) -> f32 {
        let n = self.buf.len();
        self.buf[self.pos] = x;
        let i = self.delay.floor() as usize;
        let f = (self.delay - i as f64) as f32;
        let a = self.buf[(self.pos + n - i) % n];
        let b = self.buf[(self.pos + n - i - 1) % n];
        self.pos = (self.pos + 1) % n;
        a * (1.0 - f) + b * f
    }
}

/// Windowed moving average (JAERO `MovingAverage`).
struct MovingAvg {
    buf: Vec<f32>,
    pos: usize,
    sum: f64,
}

impl MovingAvg {
    fn new(len: usize) -> Self {
        Self { buf: vec![0.0; len], pos: 0, sum: 0.0 }
    }
    fn run(&mut self, x: f32) -> f32 {
        self.sum += (x - self.buf[self.pos]) as f64;
        self.buf[self.pos] = x;
        self.pos = (self.pos + 1) % self.buf.len();
        (self.sum / self.buf.len() as f64) as f32
    }
    fn reset(&mut self) {
        self.buf.iter_mut().for_each(|v| *v = 0.0);
        self.sum = 0.0;
    }
}

/// Root-raised-cosine taps (unit energy), `sps` samples per symbol.
pub fn rrc_taps(sps: f64, num_taps: usize, beta: f64) -> Vec<f32> {
    let mid = (num_taps - 1) as f64 / 2.0;
    let mut taps: Vec<f64> = (0..num_taps)
        .map(|n| {
            let t = (n as f64 - mid) / sps; // in symbols
            if t.abs() < 1e-9 {
                1.0 - beta + 4.0 * beta / std::f64::consts::PI
            } else if (t.abs() - 1.0 / (4.0 * beta)).abs() < 1e-9 {
                (beta / std::f64::consts::SQRT_2)
                    * ((1.0 + 2.0 / std::f64::consts::PI)
                        * (std::f64::consts::PI / (4.0 * beta)).sin()
                        + (1.0 - 2.0 / std::f64::consts::PI)
                            * (std::f64::consts::PI / (4.0 * beta)).cos())
            } else {
                let pt = std::f64::consts::PI * t;
                ((pt * (1.0 - beta)).sin() + 4.0 * beta * t * (pt * (1.0 + beta)).cos())
                    / (pt * (1.0 - (4.0 * beta * t).powi(2)))
            }
        })
        .collect();
    let energy: f64 = taps.iter().map(|h| h * h).sum::<f64>().sqrt();
    taps.iter_mut().for_each(|h| *h /= energy);
    taps.into_iter().map(|h| h as f32).collect()
}

/// Coherent OQPSK demod, ported from JAERO `oqpskdemodulator.cpp` (MIT,
/// see PROVENANCE.md): RRC(β=1) matched filter; non-data-aided square-law
/// symbol timing (delay-difference detector → narrow 10.5 kHz resonator →
/// strobed timing oscillator), so the clock acquires independently of the
/// carrier; strobes alternate rails at 10 500/s and consecutive strobes
/// pair into de-offset QPSK points; carrier tracked by the tanh
/// cross-product discriminator `tanh(I_d)·Q_d − tanh(Q)·I` through a
/// 2nd-order loop filter; residual constellation bias removed by a slow
/// moving-average rotation. Coarse CFO (JAERO's FFT estimator) is replaced
/// by a delay-conjugate frequency centroid applied while unlocked.
///
/// The timing resonator and carrier loop-filter coefficients are JAERO's,
/// designed at 48 kHz; `HrChain` always feeds this demod at 48 kHz.
pub struct OqpskDemod {
    fs: f64,
    bit_rate: f64,
    rrc: Fir,
    filtered: Vec<Complex<f32>>,
    // carrier NCO (estimated offset, Hz, plus a phase trim in radians)
    nco_freq_hz: f64,
    nco_phase: f64,
    phase_trim: f32,
    agc: f32,
    // square-law symbol timing
    d_pow: FracDelay,
    d_t41: FracDelay,
    d_t42: FracDelay,
    d_t8: FracDelay,
    resonator: Biquad,
    st_phase: f64,   // fraction of a 10.5 kHz cycle
    st_freq_hz: f64, // clamped to ±0.1 Hz around nominal
    sig_last: Complex<f32>,
    // strobe pairing + carrier loop
    pair_toggle: bool,
    pt_d: Complex<f32>,
    ct_filter: Biquad,
    bias: MovingAvg,
    mse: f32,
    /// EMA of the 4th power of the unit-normalized pair point: ≈ −1 when
    /// truly locked, ≈ 0 when the constellation is spinning (a spinning
    /// constellation still yields a deceptively low MSE).
    quad: Complex<f32>,
    strobe_point: f64,
    /// Lock state with hysteresis (see [`Self::locked`]).
    is_locked: bool,
    /// Consecutive coarse estimates disagreeing with a held lock.
    cfo_strikes: u32,
    /// The latest coarse estimate put the carrier within [`LOCK_CFO_HZ`].
    cfo_ok: bool,
    // coarse CFO acquisition (squared-signal two-tone spectrum)
    acq_buf: Vec<Complex<f32>>,
    acq_fft: std::sync::Arc<dyn rustfft::Fft<f32>>,
    acq_spec: Vec<f32>,
    acq_blocks: u32,
    level: f32,
}

impl OqpskDemod {
    // JAERO's filter coefficients are kept verbatim (f64 precision) for
    // traceability even though they truncate to f32.
    #[allow(clippy::excessive_precision)]
    pub fn new(channel_rate: f64) -> Self {
        Self::new_with_rate(channel_rate, BIT_RATE as f64)
    }

    /// 8 400 bps variant (Aero C-channel): RRC β=0.6 and JAERO's
    /// 8 400-specific timing-resonator coefficients; everything else is
    /// the same demodulator.
    pub fn new_c_channel(channel_rate: f64) -> Self {
        Self::new_with_rate(channel_rate, 8_400.0)
    }

    fn new_with_rate(channel_rate: f64, bit_rate: f64) -> Self {
        debug_assert!(
            (channel_rate - CHANNEL_RATE_HR).abs() < 1e-6,
            "OQPSK IIR coefficients are designed for 48 kHz"
        );
        let c8400 = (bit_rate - 8_400.0).abs() < 1e-6;
        let symbol_rate = bit_rate / 2.0;
        let rrc_beta = if c8400 { 0.6 } else { 1.0 };
        // Timing resonators at 48 kHz on the bit rate: JAERO's 10.5 kHz
        // set, or the ~10 Hz-bandwidth 8.4 kHz set.
        let resonator = if c8400 {
            Biquad::new(
                [0.001_284_585_786_447_078_9, 0.0, -0.001_284_585_786_447_078_9],
                [-0.906_814_619_992_798_89, 0.997_430_828_427_105_84],
            )
        } else {
            Biquad::new(
                [0.000_327_142_189_395_890_35, 0.0, 0.000_327_142_189_395_890_35],
                [-0.390_052_999_482_108_03, 0.999_345_715_621_208_22],
            )
        };
        let t = channel_rate / symbol_rate; // samples per symbol
        Self {
            fs: channel_rate,
            bit_rate,
            rrc: Fir::new(rrc_taps(t, 55, rrc_beta)),
            filtered: Vec::new(),
            nco_freq_hz: 0.0,
            nco_phase: 0.0,
            phase_trim: 0.0,
            agc: 1.0,
            d_pow: FracDelay::new(1.0),
            d_t41: FracDelay::new(t / 4.0),
            d_t42: FracDelay::new(t / 4.0),
            d_t8: FracDelay::new(t / 8.0),
            resonator,
            st_phase: 0.0,
            st_freq_hz: bit_rate,
            sig_last: Complex::new(0.0, 0.0),
            pair_toggle: false,
            pt_d: Complex::new(0.0, 0.0),
            // Carrier loop filter at 48 kHz (JAERO ct_iir_loopfilter).
            ct_filter: Biquad::new(
                [0.001_027_561_065_367_206_4, 0.002_055_122_130_734_412_8, 0.001_027_561_065_367_206_4],
                [-1.920_738_681_557_713_9, 0.925_092_473_103_063_31],
            ),
            bias: MovingAvg::new(800),
            mse: 100.0,
            quad: Complex::new(0.0, 0.0),
            strobe_point: STROBE_POINT,
            is_locked: false,
            cfo_strikes: 0,
            cfo_ok: false,
            acq_buf: Vec::with_capacity(ACQ_FFT),
            acq_fft: rustfft::FftPlanner::new().plan_fft_forward(ACQ_FFT),
            acq_spec: vec![0.0; ACQ_FFT],
            acq_blocks: 0,
            level: 0.0,
        }
    }

    /// Feed channel IQ; append (soft, hard) bits at 10 500 bps,
    /// alternating rails (Q of the de-offset pair first, then I,
    /// matching JAERO's soft-bit order).
    pub fn process(&mut self, input: &[Complex<f32>], out: &mut Vec<(f32, u8)>) {
        for &raw in input {
            self.level += 0.001 * (raw.norm_sqr() - self.level);

            // Mix down by the tracked carrier estimate.
            let rot = Complex::from_polar(1.0, -self.nco_phase as f32 + self.phase_trim);
            self.nco_phase += std::f64::consts::TAU * self.nco_freq_hz / self.fs;
            if self.nco_phase > std::f64::consts::TAU {
                self.nco_phase -= std::f64::consts::TAU;
            }
            self.filtered.clear();
            self.rrc.process(&[raw * rot], &mut self.filtered);
            let Some(&y0) = self.filtered.first() else { continue };

            // Coarse CFO acquisition (JAERO CoarseFreqEstimate): squaring
            // OQPSK produces spectral lines at 2f0 ± the symbol rate; a
            // two-tone matched search over the smoothed squared-signal
            // spectrum locates 2f0 to bin resolution. Measured on the
            // signal mixed by the frequency estimate alone (the carrier
            // loop's phase-trim FM would smear the lines).
            let za = raw * Complex::from_polar(1.0, -self.nco_phase as f32);
            self.acq_buf.push(za);
            if self.acq_buf.len() >= ACQ_FFT {
                {
                    let mut sq: Vec<Complex<f32>> =
                        self.acq_buf.iter().map(|z| z * z).collect();
                    self.acq_fft.process(&mut sq);
                    for (s, v) in self.acq_spec.iter_mut().zip(&sq) {
                        *s = 0.5 * *s + 0.5 * v.norm_sqr();
                    }
                    self.acq_blocks += 1;
                    if self.acq_blocks >= 2 {
                        let res = self.fs / ACQ_FFT as f64;
                        let tone = (self.bit_rate / 2.0 / res).round() as i64;
                        // The whole window around the channel, wherever the
                        // estimate is now: noise can't walk it away.
                        let range = (2.0 * MAX_CFO_HZ / res) as i64;
                        let at = (2.0 * self.nco_freq_hz / res).round() as i64;
                        let idx = |k: i64| k.rem_euclid(ACQ_FFT as i64) as usize;
                        let mut best = (f32::MIN, 0i64);
                        for k in -range - at..=range - at {
                            let mut s = 0.0f32;
                            for j in -1..=1 {
                                s += self.acq_spec[idx(k - tone + j)]
                                    + self.acq_spec[idx(k + tone + j)];
                            }
                            if s > best.0 {
                                best = (s, k);
                            }
                        }
                        let df = best.1 as f64 * res / 2.0;
                        // While locked the estimate is only a sanity check:
                        // the lock statistics can be fooled by a slowly
                        // spinning constellation, the spectral lines cannot.
                        // Two estimates in a row far from the carrier loop's
                        // frequency drop the lock and retune.
                        self.cfo_ok = df.abs() <= LOCK_CFO_HZ;
                        if self.is_locked {
                            if df.abs() > LOCK_CFO_HZ {
                                self.cfo_strikes += 1;
                                if self.cfo_strikes >= 2 {
                                    self.is_locked = false;
                                }
                            } else {
                                self.cfo_strikes = 0;
                            }
                        }
                        if !self.is_locked && df.abs() > 1.0 {
                            self.nco_freq_hz += df;
                            self.ct_filter.reset();
                            self.bias.reset();
                            self.phase_trim = 0.0;
                            self.acq_spec.iter_mut().for_each(|s| *s = 0.0);
                            self.acq_blocks = 0;
                            self.cfo_strikes = 0;
                            self.cfo_ok = false;
                        }
                    }
                }
                self.acq_buf.clear();
            }

            // AGC to ~unit magnitude, clip (JAERO 2.84).
            self.agc += 0.001 * (y0.norm_sqr().sqrt() - self.agc);
            let mut y = y0 / self.agc.max(1e-9);
            let mag = y.norm_sqr().sqrt();
            if mag > 2.84 {
                y *= 2.84 / mag;
            }

            // Square-law timing detector → resonator → timing oscillator.
            let p = y.norm_sqr();
            let diff = self.d_pow.run(p) - p;
            let d1 = self.d_t41.run(diff);
            let d2 = self.d_t42.run(d1);
            let eta = self.resonator.run((d2 - diff) * d1);
            let m1 = Complex::new(eta, -self.d_t8.run(eta));
            let st_rot = Complex::from_polar(
                1.0,
                (std::f64::consts::TAU * self.st_phase) as f32,
            );
            let st_err = crate::msk::fast_arg(st_rot * m1);
            self.st_freq_hz = (self.st_freq_hz - st_err as f64 * 1e-8)
                .clamp(self.bit_rate - 0.1, self.bit_rate + 0.1);
            let prev_phase = self.st_phase;
            self.st_phase += self.st_freq_hz / self.fs - st_err as f64 * 0.01 / 360.0;
            // Strobe when the oscillator passes STROBE_POINT (with wrap).
            let passed = {
                let a = prev_phase.rem_euclid(1.0);
                let b = self.st_phase.rem_euclid(1.0);
                if a <= b {
                    a < self.strobe_point && self.strobe_point <= b
                } else {
                    a < self.strobe_point || self.strobe_point <= b
                }
            };
            self.st_phase = self.st_phase.rem_euclid(1.0);
            if passed {
                // Interpolate back to the strobe instant.
                let step = self.st_freq_hz / self.fs;
                let frac = (((self.st_phase - self.strobe_point).rem_euclid(1.0)) / step)
                    .clamp(0.0, 1.0) as f32;
                let pt = y * (1.0 - frac) + self.sig_last * frac;
                self.pair_toggle = !self.pair_toggle;
                if self.pair_toggle {
                    self.pt_d = pt;
                } else {
                    // De-offset pair: current strobe's I with the previous
                    // strobe's Q.
                    let mut pt_qpsk = Complex::new(pt.re, self.pt_d.im);

                    // tanh cross-product carrier discriminator.
                    let ct = (self.pt_d.re.tanh() * self.pt_d.im
                        - pt.im.tanh() * pt.re)
                        .clamp(-std::f32::consts::PI, std::f32::consts::PI);
                    let ec = self
                        .ct_filter
                        .run(ct)
                        .clamp(-std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2);
                    // Averaged over the data, the discriminator slope is
                    // negative w.r.t. constellation rotation (the off-rail
                    // component at each strobe is transitional, not a
                    // symbol), so corrections apply with these signs.
                    self.phase_trim += ec.to_radians();
                    self.nco_freq_hz -= 0.01 * ec as f64;

                    // Slow bias removal + lock metric.
                    let b = self.bias.run(ec);
                    pt_qpsk *= Complex::from_polar(1.0, b);
                    let ideal = Complex::new(
                        std::f32::consts::FRAC_1_SQRT_2.copysign(pt_qpsk.re),
                        std::f32::consts::FRAC_1_SQRT_2.copysign(pt_qpsk.im),
                    );
                    self.mse += 0.0025 * ((pt_qpsk - ideal).norm_sqr() - self.mse);
                    let u = pt_qpsk / pt_qpsk.norm().max(1e-9);
                    let u4 = (u * u) * (u * u);
                    self.quad += 0.0025 * (u4 - self.quad);
                    // Lock with hysteresis: acquire on a clean, stationary
                    // constellation; hold while it stays stationary. Noise
                    // shrinks |E[u⁴]| (≈0.25 at the SNR where frames still
                    // decode), so a fixed acquisition threshold would
                    // declare a good weak lock lost and let the coarse
                    // search retune the carrier every few hundred ms. A
                    // spinning constellation averages |E[u⁴]| to ≈0.
                    if self.is_locked {
                        if self.mse > LOCK_MSE_HOLD || self.quad.norm() < LOCK_QUAD_HOLD {
                            self.is_locked = false;
                            self.cfo_strikes = 0;
                        }
                    } else if self.mse < LOCK_MSE
                        && (self.quad.norm() > LOCK_QUAD
                            || (self.cfo_ok && self.quad.norm() > LOCK_QUAD_WEAK))
                    {
                        self.is_locked = true;
                    }

                    // Soft values scaled and clipped as JAERO hands them to
                    // its Viterbi: a noise spike must not outweigh a run of
                    // ordinary symbols in the correlation metric.
                    let si = (pt_qpsk.im * 0.75).clamp(-1.0, 1.0);
                    let sr = (pt_qpsk.re * 0.75).clamp(-1.0, 1.0);
                    out.push((si, (si > 0.0) as u8));
                    out.push((sr, (sr > 0.0) as u8));
                }
            }
            self.sig_last = y;
        }
    }

    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }

    /// Carrier-lock quality (mean squared constellation error; < 0.5 ≈ locked).
    pub fn mse(&self) -> f32 {
        self.mse
    }

    /// True carrier lock: low constellation error *and* a stationary
    /// (non-spinning) constellation per the 4th-power statistic.
    pub fn locked(&self) -> bool {
        self.is_locked
    }
}

/// Dual-rail UW hunt + frame assembly for the 10.5k P channel.
pub struct HrFramer {
    decoder: FrameDecoder,
    /// Rolling 64-bit window of hard bits.
    shift: u64,
    /// Only contiguous bits can form a unique word after suspension.
    shift_bits: u8,
    /// When collecting: (soft bits after UW, rail inversion masks).
    collecting: Option<(Vec<f32>, [f32; 2])>,
    pub reasm: su::Reassembler,
    /// Channel lists for logged-on aircraft, sent in two units.
    channel_lists: su::ChannelLists,
    /// The spot-beam map, sent in parts.
    beam_map: su::SpotBeamMap,
    /// Structured (non-user-data) P-channel SUs decoded this push, drained
    /// per chunk (see [`su::parse_p_su`]).
    pub su_events: Vec<serde_json::Value>,
    /// Parsed header of the most recently assembled frame (AERO-4).
    pub last_header: Option<frame::FrameHeader>,
    /// FEC-corrected coded-bit count of the most recently decoded frame
    /// (AERO-6), latched so events from that frame carry it.
    pub last_fec_corrected: Option<u32>,
    /// Self-configuring satellite/beam resolver (AERO-2).
    pub resolver: crate::satellite::SatelliteResolver,
    /// Bits since the last UW (flywheel timing).
    bits_since_uw: usize,
    /// CRC-valid SUs decoded so far, fill included (wrapping).
    pub su_ok: u32,
}

/// Check a 64-bit window: even-position bits = one rail's 32-bit UW,
/// odd = the other's, each rail independently invertible. Returns the
/// per-rail inversion signs on match.
///
/// `max_errors` bit errors are allowed per rail.
fn check_uw_tol(window: u64, max_errors: u32) -> Option<[f32; 2]> {
    let mut even: u32 = 0;
    let mut odd: u32 = 0;
    for k in 0..32 {
        even |= (((window >> (63 - 2 * k)) & 1) as u32) << (31 - k);
        odd |= (((window >> (63 - (2 * k + 1))) & 1) as u32) << (31 - k);
    }
    let sign = |r: u32| -> Option<f32> {
        if (r ^ UW32).count_ones() <= max_errors {
            Some(1.0)
        } else if (r ^ !UW32).count_ones() <= max_errors {
            Some(-1.0)
        } else {
            None
        }
    };
    Some([sign(even)?, sign(odd)?])
}

/// Bits from one UW to the next (UW + header/dummy + coded block).
const HR_FRAME_BITS: usize = 64 + HR_SKIP_BITS + HR_CODED_BITS;
/// Per-rail UW bit errors accepted where the next UW is due (flywheel).
const HR_FLYWHEEL_ERRORS: u32 = 8;

impl HrFramer {
    pub fn new() -> Self {
        Self {
            decoder: FrameDecoder::new(BIT_RATE),
            shift: 0,
            shift_bits: 0,
            collecting: None,
            reasm: su::Reassembler::new(),
            channel_lists: su::ChannelLists::default(),
            beam_map: su::SpotBeamMap::default(),
            su_events: Vec::new(),
            last_header: None,
            last_fec_corrected: None,
            resolver: crate::satellite::SatelliteResolver::new(),
            bits_since_uw: usize::MAX / 2,
            su_ok: 0,
        }
    }

    /// Drop the half-collected frame and partial messages, made stale by a
    /// gap in the input (the chain was skipped).
    pub fn suspend(&mut self) {
        self.shift_bits = 0;
        self.collecting = None;
        self.reasm = su::Reassembler::new();
        self.channel_lists.suspend();
        self.beam_map.suspend();
        self.bits_since_uw = usize::MAX / 2;
    }

    pub fn push(&mut self, soft: f32, hard: u8, out: &mut Vec<su::AeroUserData>) {
        if let Some((buf, inv)) = &mut self.collecting {
            let k = buf.len();
            buf.push(soft * inv[k % 2]);
            if buf.len() == HR_SKIP_BITS + HR_CODED_BITS {
                // First 16 bits of the skip region are the frame header
                // (AERO-4); the remainder is the 178-bit dummy.
                self.last_header =
                    Some(frame::FrameHeader::from_soft_bits(&buf[..frame::HEADER_BITS]));
                let coded = &buf[HR_SKIP_BITS..];
                let bytes = self.decoder.decode(coded);
                // Genuine FEC-correction count for this frame (AERO-6).
                self.last_fec_corrected = Some(self.decoder.last_fec_corrected());
                for su_bytes in bytes.chunks_exact(su::SU_LEN) {
                    if su::su_crc_ok(su_bytes) {
                        self.su_ok = self.su_ok.wrapping_add(1);
                        if let Some(a) = su::parse_p_su(su_bytes) {
                            self.resolver.observe(&a);
                            self.su_events.push(a);
                        }
                        self.su_events.extend(self.channel_lists.push(su_bytes));
                        self.su_events.extend(self.beam_map.push(su_bytes));
                        if let Some(u) = self.reasm.push(su_bytes) {
                            out.push(u);
                        }
                    }
                }
                self.collecting = None;
            }
        }
        self.shift = (self.shift << 1) | hard as u64;
        self.bits_since_uw = self.bits_since_uw.saturating_add(1);
        self.shift_bits = self.shift_bits.saturating_add(1);
        if self.shift_bits < 64 {
            return;
        }
        if self.collecting.is_none() {
            // Flywheel: where the next UW is due, accept a noisier match.
            // A third of weak frames otherwise miss their UW while the
            // Viterbi would still decode them.
            let max_errors =
                if (HR_FRAME_BITS - 1..=HR_FRAME_BITS + 1).contains(&self.bits_since_uw) {
                    HR_FLYWHEEL_ERRORS
                } else {
                    2
                };
            if let Some(inv) = check_uw_tol(self.shift, max_errors) {
                self.bits_since_uw = 0;
                self.collecting =
                    Some((Vec::with_capacity(HR_SKIP_BITS + HR_CODED_BITS), inv));
            }
        }
    }
}

impl Default for HrFramer {
    fn default() -> Self {
        Self::new()
    }
}

/// Build the 10.5k frame bit stream (testing): dual-rail UW + header +
/// dummy + interleaved coded bits from a generalized FrameEncoder.
pub fn hr_frame_bits(enc: &mut frame::FrameEncoder, su_bytes: &[u8], counter: u8) -> Vec<u8> {
    let low = enc.encode(su_bytes, counter); // UW32 + header16 + coded
    let coded = &low[48..];
    let mut bits = Vec::with_capacity(64 + HR_SKIP_BITS + HR_CODED_BITS);
    // Dual-rail UW: interleave the same 32 bits onto both rails.
    for k in 0..32 {
        let b = ((UW32 >> (31 - k)) & 1) as u8;
        bits.push(b);
        bits.push(b);
    }
    // Header (16) + dummy (178): reuse the low-rate header bits, pad.
    bits.extend_from_slice(&low[32..48]);
    bits.extend(std::iter::repeat(0).take(HR_SKIP_BITS - 16));
    bits.extend_from_slice(coded);
    bits
}

/// OQPSK modulator (testing): bits alternate rails; each rail is an
/// impulse train at 5250 baud, the Q rail offset half a symbol, shaped
/// with RRC(β=1) — the receiver's matched filter.
pub fn modulate_oqpsk(
    bits: &[u8],
    sample_rate: f64,
    freq_offset_hz: f64,
    amplitude: f32,
) -> Vec<Complex<f32>> {
    modulate_oqpsk_rate(bits, BIT_RATE as f64, 1.0, sample_rate, freq_offset_hz, amplitude)
}

/// OQPSK modulator at an arbitrary bit rate / RRC roll-off (the
/// C-channel is 8 400 bps with β=0.6).
pub fn modulate_oqpsk_rate(
    bits: &[u8],
    bit_rate: f64,
    rrc_beta: f64,
    sample_rate: f64,
    freq_offset_hz: f64,
    amplitude: f32,
) -> Vec<Complex<f32>> {
    let symbol_rate = bit_rate / 2.0;
    let half = sample_rate / symbol_rate / 2.0;
    let total = ((bits.len() + 4) as f64 * half) as usize;
    let mut i_rail = vec![0.0f32; total];
    let mut q_rail = vec![0.0f32; total];
    for (k, &b) in bits.iter().enumerate() {
        let v = if b == 1 { 1.0 } else { -1.0 };
        // Bit k's symbol impulse sits at its strobe instant.
        let at = ((k + 1) as f64 * half) as usize;
        if at < total {
            if k % 2 == 0 {
                i_rail[at] = v;
            } else {
                q_rail[at] = v;
            }
        }
    }
    let taps = rrc_taps(sample_rate / symbol_rate, 129, rrc_beta);
    let mut shape_i = Fir::new(taps.clone());
    let mut shape_q = Fir::new(taps);
    let ic: Vec<Complex<f32>> = i_rail.into_iter().map(|v| Complex::new(v, 0.0)).collect();
    let qc: Vec<Complex<f32>> = q_rail.into_iter().map(|v| Complex::new(v, 0.0)).collect();
    let mut i_s = Vec::new();
    let mut q_s = Vec::new();
    shape_i.process(&ic, &mut i_s);
    shape_q.process(&qc, &mut q_s);

    (0..total)
        .map(|n| {
            let ph = std::f64::consts::TAU * freq_offset_hz * n as f64 / sample_rate;
            let bb = Complex::new(i_s[n].re, q_s[n].re);
            bb * Complex::from_polar(amplitude, ph as f32)
        })
        .collect()
}

#[cfg(test)]
mod demod_tests {
    use super::*;

    struct Lcg(u64);
    impl Lcg {
        fn bit(&mut self) -> u8 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) & 1) as u8
        }
    }

    /// Per-rail BER over the back half of the stream, trying bit-stream
    /// lags with independent per-rail polarity — what HrFramer tolerates.
    fn rail_ber(tx: &[u8], rx: &[f32]) -> f64 {
        let mut best = 1.0f64;
        for lag in 0..256.min(rx.len()) {
            let n = tx.len().min(rx.len() - lag);
            if n < 2000 {
                break;
            }
            let mut errs = 0usize;
            let mut total = 0usize;
            for rail in 0..2 {
                let pairs: Vec<(f64, bool)> = (n / 2..n)
                    .filter(|k| k % 2 == rail)
                    .map(|k| (rx[lag + k] as f64, tx[k] == 1))
                    .collect();
                let corr: f64 = pairs.iter().map(|&(s, b)| if b { s } else { -s }).sum();
                let sign = corr.signum();
                errs += pairs.iter().filter(|&&(s, b)| ((s * sign) > 0.0) != b).count();
                total += pairs.len();
            }
            best = best.min(errs as f64 / total as f64);
        }
        best
    }

    #[test]
    fn unique_word_cannot_span_suspension() {
        let mut f = HrFramer::new();
        let mut users = Vec::new();
        for k in (0..32).rev() {
            if k == 15 {
                f.suspend();
            }
            let bit = ((UW32 >> k) & 1) as u8;
            f.push(0.0, bit, &mut users);
            f.push(0.0, bit, &mut users);
        }
        assert!(f.collecting.is_none());
    }

    #[test]
    fn locks_and_demodulates_with_cfo() {
        for &cfo in &[0.0_f64, 120.0, -250.0] {
            let mut rng = Lcg(42);
            let bits: Vec<u8> = (0..40_000).map(|_| rng.bit()).collect();
            let iq = modulate_oqpsk(&bits, CHANNEL_RATE_HR, cfo, 0.5);
            let mut demod = OqpskDemod::new(CHANNEL_RATE_HR);
            let mut out = Vec::new();
            demod.process(&iq, &mut out);
            assert!(demod.locked(), "cfo={cfo}: no carrier lock (mse {})", demod.mse());
            let rx: Vec<f32> = out.iter().map(|&(s, _)| s).collect();
            let ber = rail_ber(&bits, &rx);
            assert!(ber < 0.001, "cfo={cfo}: BER {ber}");
        }
    }

    /// The search never leaves its window, so noise can't walk it away and the
    /// carrier is found again when it comes back.
    #[test]
    fn finds_the_carrier_again_after_a_long_fade() {
        let mut rng = Lcg(7);
        let bits: Vec<u8> = (0..31_500).map(|_| rng.bit()).collect();
        let check = |mut demod: OqpskDemod, cfo: f64, what: &str| {
            demod.process(&modulate_oqpsk(&bits, CHANNEL_RATE_HR, cfo, 0.1), &mut Vec::new());
            assert!(demod.locked() && (demod.nco_freq_hz - cfo).abs() < 5.0, "{what}, {cfo} Hz: at {} Hz", demod.nco_freq_hz);
        };
        for cfo in [-3_400.0, -2_000.0, 2_000.0, 3_400.0] {
            check(OqpskDemod::new(CHANNEL_RATE_HR), cfo, "far off");
        }
        // Half a sample rate off, the squared signal looks as if on frequency.
        for start in [6_000.0, -12_000.0, 24_000.0] {
            let mut demod = OqpskDemod::new(CHANNEL_RATE_HR);
            demod.nco_freq_hz = start;
            check(demod, 30.0, "start");
        }
        let mut demod = OqpskDemod::new(CHANNEL_RATE_HR);
        let mut noise = || (0..12).map(|_| rng.bit() as f32 - 0.5).sum::<f32>() * 0.02;
        for _ in 0..60 {
            let second: Vec<_> = (0..48_000).map(|_| Complex::new(noise(), noise())).collect();
            demod.process(&second, &mut Vec::new());
            assert!(demod.nco_freq_hz.abs() < MAX_CFO_HZ + 50.0);
        }
        check(demod, 30.0, "noise");
    }
}
