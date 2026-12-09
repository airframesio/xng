//! Coherent A-BPSK (MSK) demodulator for the 600/1200 bps P-channel,
//! ported from JAERO `mskdemodulator.cpp` (MIT, see PROVENANCE.md).
//!
//! MSK is OQPSK with half-sine pulses: the I and Q rails each carry one
//! symbol every two bit periods, offset by one bit. This demodulator treats
//! it that way instead of measuring the instantaneous frequency (the
//! discriminator in [`crate::demod`]), which recovers the ~2 dB the
//! non-coherent detector loses:
//!
//! - half-sine matched filter (2 bit periods), AGC over one second, clip;
//! - non-data-aided symbol timing: |I(t) + j·Q(t−Tb)| has a line at fb/2,
//!   picked out by a narrow resonator and compared against a timing
//!   oscillator, strobing once per symbol pair;
//! - carrier tracked by JAERO's tanh cross-product discriminator on the
//!   de-offset point (phase and frequency corrections per strobe), with a
//!   slow moving-average bias rotation;
//! - coarse CFO acquisition while unlocked: squaring MSK gives spectral
//!   lines at 2f0 ± fb/2; a two-line matched search over the smoothed
//!   spectrum of the squared, band-limited signal locates 2f0 (JAERO
//!   `CoarseFreqEstimate`);
//! - soft differential decoding of the rail decisions back to the
//!   deviation bits the framer expects (JAERO `DiffDecode::UpdateSoft`).
//!
//! JAERO runs at 48 kHz real audio; here the input is the 24 kHz complex
//! channel from the DDC (carrier near 0 Hz). Per-sample loop gains are
//! scaled by 48 000 / fs and the timing resonator is designed for the same
//! bandwidth in Hz, so the loops behave as JAERO's do.

use num_complex::Complex;
use std::sync::Arc;

/// MSE of the de-offset constellation below this counts as lock (JAERO
/// `signalthreshold` for MSK).
const LOCK_MSE: f32 = 0.5;
/// Strobe point within the fb/2 timing-oscillator cycle (JAERO `ee`).
const STROBE_POINT: f64 = 0.025;
/// Clip level after AGC (JAERO).
const CLIP: f32 = 2.84;
/// Coarse-CFO FFT resolution target in Hz/bin (JAERO: 48 kHz / 2^14).
const ACQ_HZ_PER_BIN: f64 = 48_000.0 / 16_384.0;

/// |z| without `hypot`'s overflow guards (values here are O(1)).
#[inline]
pub(crate) fn mag(z: Complex<f32>) -> f32 {
    z.norm_sqr().sqrt()
}

/// atan2 to ~0.01 rad, for the timing loop's phase detector.
#[inline]
pub(crate) fn fast_arg(z: Complex<f32>) -> f32 {
    let (x, y) = (z.re, z.im);
    let ax = x.abs();
    let ay = y.abs();
    if ax == 0.0 && ay == 0.0 {
        return 0.0;
    }
    let (a, swap) = if ay > ax { (ax / ay, true) } else { (ay / ax, false) };
    let s = a * a;
    let mut r = ((-0.046_496_475 * s + 0.159_314_22) * s - 0.327_622_76) * s * a + a;
    if swap {
        r = std::f32::consts::FRAC_PI_2 - r;
    }
    if x < 0.0 {
        r = std::f32::consts::PI - r;
    }
    if y < 0.0 {
        -r
    } else {
        r
    }
}

/// tanh to ~2% (Padé), for the timing-loop weight.
#[inline]
fn fast_tanh(x: f32) -> f32 {
    let x = x.clamp(-3.0, 3.0);
    let x2 = x * x;
    x * (27.0 + x2) / (27.0 + 9.0 * x2)
}

/// Two-pole resonator `b = [g, 0, −g]`, `a = [1, −2r·cos w, r²]`.
struct Resonator {
    b0: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Resonator {
    /// Centre `f0` Hz, bandwidth `bw` Hz at sample rate `fs`.
    fn new(f0: f64, bw: f64, fs: f64) -> Self {
        let r = (-std::f64::consts::PI * bw / fs).exp();
        let w = std::f64::consts::TAU * f0 / fs;
        Self {
            b0: ((1.0 - r * r) / 2.0) as f32,
            a1: (-2.0 * r * w.cos()) as f32,
            a2: (r * r) as f32,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }
    fn run(&mut self, x: f32) -> f32 {
        let y = self.b0 * (x - self.x2) - self.a1 * self.y1 - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// Fractional delay with linear interpolation (JAERO `Delay`).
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

/// Windowed moving average.
struct MovingAvg {
    buf: Vec<f32>,
    pos: usize,
    sum: f64,
}

impl MovingAvg {
    fn new(len: usize) -> Self {
        Self::filled(len, 0.0)
    }
    fn filled(len: usize, v: f32) -> Self {
        let len = len.max(1);
        Self { buf: vec![v; len], pos: 0, sum: v as f64 * len as f64 }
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

/// Coherent MSK demodulator (see module docs).
pub struct CoherentMsk {
    fs: f64,
    fb: f64,
    /// Half-sine matched filter taps (2 bit periods) and delay line.
    mf: Vec<f32>,
    mf_line: Vec<Complex<f32>>,
    mf_pos: usize,
    // AGC: moving mean of |y| over one second.
    agc: MovingAvg,
    // Carrier NCO: frequency, and the phasor advanced by `nco_step`.
    nco_freq_hz: f64,
    nco: Complex<f32>,
    nco_step: Complex<f32>,
    // Q rail delayed by one bit.
    bit_delay: Vec<Complex<f32>>,
    bit_delay_pos: usize,
    // Symbol timing.
    resonator: Resonator,
    d_quarter: FracDelay,
    st_phase: f64,
    st_gain_scale: f64,
    // Carrier loop.
    aggression: f64,
    bias: MovingAvg,
    mse_avg: MovingAvg,
    mse: f32,
    // Differential decoder state (one shared across both rails).
    last_soft: f32,
    /// Framer says it is seeing unique words (JAERO `dcd`): slower loops.
    dcd: bool,
    // Coarse CFO acquisition.
    acq_n: usize,
    acq_buf: Vec<Complex<f32>>,
    acq_pos: usize,
    acq_since: usize,
    acq_hop: usize,
    acq_fwd: Arc<dyn rustfft::Fft<f32>>,
    acq_inv: Arc<dyn rustfft::Fft<f32>>,
    acq_work: Vec<Complex<f32>>,
    acq_scratch: Vec<Complex<f32>>,
    acq_y: Vec<f32>,
    acq_settle: u32,
    level: f32,
}

impl CoherentMsk {
    pub fn new(channel_rate: f64, bit_rate: f64) -> Self {
        let fs = channel_rate;
        let sps = fs / bit_rate;
        let mf_len = (2.0 * sps).round() as usize;
        let mf: Vec<f32> = (0..mf_len)
            .map(|i| {
                ((std::f64::consts::PI * i as f64 / mf_len as f64).sin() / mf_len as f64) as f32
            })
            .collect();
        // JAERO: ~2 Hz resonator at 600 bps, ~4 Hz at 1200 bps.
        let res_bw = if bit_rate >= 1200.0 { 4.0 } else { 2.0 };
        let acq_n = (fs / ACQ_HZ_PER_BIN).round().max(256.0) as usize;
        let acq_n = acq_n.next_power_of_two();
        let mut planner = rustfft::FftPlanner::new();
        let acq_fwd = planner.plan_fft_forward(acq_n);
        let acq_inv = planner.plan_fft_inverse(acq_n);
        let scratch_len = acq_fwd
            .get_inplace_scratch_len()
            .max(acq_inv.get_inplace_scratch_len());
        // JAERO's 48 kHz bias window is one symbol's samples, counted in strobes.
        let bias_len = (48_000.0 / bit_rate).round() as usize;
        Self {
            fs,
            fb: bit_rate,
            mf,
            mf_line: vec![Complex::new(0.0, 0.0); 2 * mf_len],
            mf_pos: 0,
            agc: MovingAvg::new(fs as usize),
            nco_freq_hz: 0.0,
            nco: Complex::new(1.0, 0.0),
            nco_step: Complex::new(1.0, 0.0),
            bit_delay: vec![Complex::new(0.0, 0.0); sps.round() as usize + 1],
            bit_delay_pos: 0,
            resonator: Resonator::new(bit_rate / 2.0, res_bw, fs),
            d_quarter: FracDelay::new(sps / 2.0),
            st_phase: 0.0,
            st_gain_scale: 48_000.0 / fs,
            aggression: if bit_rate >= 1200.0 { 0.6 } else { 1.0 },
            bias: MovingAvg::new(bias_len),
            // Starts unlocked (an all-zero window would read as a perfect lock
            // and hold off the coarse CFO search).
            mse_avg: MovingAvg::filled(600, 10.0),
            mse: 10.0,
            last_soft: 0.0,
            dcd: false,
            acq_n,
            acq_buf: vec![Complex::new(0.0, 0.0); acq_n],
            acq_pos: 0,
            acq_since: 0,
            acq_hop: acq_n / 4,
            acq_fwd,
            acq_inv,
            acq_work: vec![Complex::new(0.0, 0.0); acq_n],
            acq_scratch: vec![Complex::new(0.0, 0.0); scratch_len],
            acq_y: vec![20.0; acq_n],
            acq_settle: 1,
            level: 0.0,
        }
    }

    fn set_freq(&mut self, hz: f64) {
        self.nco_freq_hz = hz;
        self.nco_step = Complex::from_polar(1.0, (std::f64::consts::TAU * hz / self.fs) as f32);
    }

    /// Tell the demod whether the framer is finding unique words.
    pub fn set_dcd(&mut self, dcd: bool) {
        self.dcd = dcd;
    }

    pub fn locked(&self) -> bool {
        self.mse < LOCK_MSE
    }

    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }

    /// Soft differential decode: the bit is 1 when consecutive rail
    /// decisions differ (JAERO `DiffDecode::UpdateSoft`). JAERO keeps the
    /// earlier decision's magnitude as the confidence; the XOR of two soft
    /// decisions is only as reliable as the weaker one, so this uses the
    /// smaller magnitude (the min-sum rule), which gives the Viterbi better
    /// reliabilities at low SNR.
    fn diff_soft(&mut self, soft: f32) -> f32 {
        let last = self.last_soft;
        self.last_soft = soft;
        let mag = soft.abs().min(last.abs());
        if (soft < 0.0) == (last < 0.0) {
            -mag
        } else {
            mag
        }
    }

    /// Coarse CFO estimate from the buffered baseband (JAERO
    /// `CoarseFreqEstimate::ProcessBasebandData`), applied while unlocked.
    fn coarse_cfo(&mut self) {
        let n = self.acq_n;
        let hz = self.fs / n as f64;
        let lockbw = 1.5 * self.fb;
        // Oldest-first copy of the ring.
        for i in 0..n {
            self.acq_work[i] = self.acq_buf[(self.acq_pos + i) % n];
        }
        self.acq_fwd.process_with_scratch(&mut self.acq_work, &mut self.acq_scratch);
        // Boxcar band-limit to ±lockbw.
        let start = ((lockbw / hz).round() as usize).max(1);
        for v in self.acq_work[start..=n - start].iter_mut() {
            *v = Complex::new(0.0, 0.0);
        }
        self.acq_inv.process_with_scratch(&mut self.acq_work, &mut self.acq_scratch);
        for v in self.acq_work.iter_mut() {
            *v = *v * *v;
        }
        self.acq_fwd.process_with_scratch(&mut self.acq_work, &mut self.acq_scratch);
        let peak = (self.fb / (2.0 * hz)).round() as i64;
        let range = (lockbw / hz).round() as i64;
        let idx = |k: i64| k.rem_euclid(n as i64) as usize;
        // Smoothed log spectrum (natural bin order), only over the bins the
        // search below reads.
        let reach = range + peak + 2;
        for k in -reach..=reach {
            let i = idx(k);
            let p = self.acq_work[i].norm_sqr().max(1.0);
            self.acq_y[i] = 0.9 * self.acq_y[i] + 0.1 * 5.0 * p.log10();
        }
        let mut best = (f32::MIN, 0i64);
        for k in -range..range {
            let mut s = 0.0f32;
            for j in -1..=1 {
                s += self.acq_y[idx(k - peak - j)] + self.acq_y[idx(k + peak + j)];
            }
            if s > best.0 {
                best = (s, k);
            }
        }
        if self.acq_settle > 0 {
            self.acq_settle -= 1;
            return;
        }
        // Lines at 2·f0 ± fb/2: f0 is half the matched centre.
        let est = best.1 as f64 * hz * 0.5;
        if !self.locked() && (est - self.nco_freq_hz).abs() > 0.0 {
            self.set_freq(est);
        }
    }

    /// Feed CFO-near-zero channel IQ; append (soft −1..1, hard 0/1) bits.
    pub fn process(&mut self, input: &[Complex<f32>], out: &mut Vec<(f32, u8)>) {
        let tau = std::f64::consts::TAU;
        for &raw in input {
            self.level += 0.001 * (raw.norm_sqr() - self.level);

            // Coarse CFO buffer (raw channel, before the carrier NCO). Run
            // with 75% overlap while unlocked, once per buffer when locked.
            self.acq_buf[self.acq_pos] = raw;
            self.acq_pos = (self.acq_pos + 1) % self.acq_n;
            self.acq_since += 1;
            let hop = if self.locked() { self.acq_n } else { self.acq_hop };
            if self.acq_since >= hop {
                self.acq_since = 0;
                self.coarse_cfo();
            }

            // Mix by the carrier estimate (unit phasor, renormalized each
            // sample), half-sine matched filter over a doubled delay line
            // so the taps meet one contiguous window.
            let x = raw * self.nco.conj();
            self.nco *= self.nco_step;
            self.nco *= 1.5 - 0.5 * self.nco.norm_sqr();
            let m = self.mf.len();
            self.mf_line[self.mf_pos] = x;
            self.mf_line[self.mf_pos + m] = x;
            self.mf_pos = (self.mf_pos + 1) % m;
            let window = &self.mf_line[self.mf_pos..self.mf_pos + m];
            let (mut re, mut im) = (0.0f32, 0.0f32);
            for (v, &h) in window.iter().zip(&self.mf) {
                re += v.re * h;
                im += v.im * h;
            }
            let mut sig = Complex::new(re, im);

            // AGC to mean |sig| = √2, clip.
            let ab = mag(sig);
            let mean = self.agc.run(ab).max(1e-9);
            sig *= std::f32::consts::SQRT_2 / mean;
            let ab = mag(sig);
            if ab > CLIP {
                sig *= CLIP / ab;
            }

            // Q rail one bit later.
            let nd = self.bit_delay.len();
            self.bit_delay[self.bit_delay_pos] = sig;
            self.bit_delay_pos = (self.bit_delay_pos + 1) % nd;
            let pt_d = self.bit_delay[self.bit_delay_pos];
            let pt = Complex::new(sig.re, pt_d.im);

            // Symbol timing: fb/2 line of |pt| against the timing oscillator.
            let eta = self.resonator.run(mag(pt));
            let m1 = Complex::new(eta, -self.d_quarter.run(eta));
            let osc = Complex::from_polar(1.0, (tau * self.st_phase) as f32);
            let err32 = fast_arg(osc * m1);
            let weight = fast_tanh(err32).abs() as f64;
            let err = err32 as f64;
            let gain = if self.dcd { 0.003 } else { 0.05 } / 360.0 * self.st_gain_scale;
            let prev = self.st_phase;
            self.st_phase += self.fb / 2.0 / self.fs - (1.0 - weight) * err * gain;
            let a = (prev - STROBE_POINT).rem_euclid(1.0);
            let b = (self.st_phase - STROBE_POINT).rem_euclid(1.0);
            self.st_phase = self.st_phase.rem_euclid(1.0);
            if !(a > 0.75 && b < 0.25) {
                continue;
            }

            // Carrier: tanh cross-product discriminator.
            let ec = ((pt_d.re.tanh() * pt_d.im) - (sig.im.tanh() * sig.re))
                .clamp(-std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2)
                as f64;
            let aggr = if self.dcd { 8.0 } else { 12.0 } * self.aggression;
            self.nco *= Complex::from_polar(1.0, -(aggr * ec).to_radians() as f32);
            self.set_freq(self.nco_freq_hz - aggr * 0.01 * ec);

            // Remove the remaining bias, lock metric.
            let rot = self.bias.run((ec / 2.0) as f32);
            let p = pt * Complex::from_polar(1.0, rot);
            let ta = p.re.abs() * 0.75 - 1.0;
            let tb = p.im.abs() * 0.75 - 1.0;
            self.mse = self.mse_avg.run(ta * ta + tb * tb);

            // Soft differential decode back to deviation bits (Q first,
            // then I), in JAERO's order. JAERO hands AeroL the negated Q
            // bit and the I bit as-is; with the 0 ↔ 1 convention the framer
            // uses (bit 1 = +90° deviation) both signs flip.
            let s1 = (-self.diff_soft(p.im) * 0.75).clamp(-1.0, 1.0);
            out.push((s1, (s1 > 0.0) as u8));
            let s2 = (self.diff_soft(p.re) * 0.75).clamp(-1.0, 1.0);
            out.push((s2, (s2 > 0.0) as u8));
        }
    }

    /// Reset the coarse estimator after a large retune (JAERO `bigchange`).
    #[allow(dead_code)]
    fn big_change(&mut self) {
        self.acq_settle = 4;
        self.acq_y.iter_mut().for_each(|y| *y = 20.0);
        self.bias.reset();
    }
}
