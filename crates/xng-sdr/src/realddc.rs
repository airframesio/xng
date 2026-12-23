//! Digital down-converter for a real-sampled input: one ADC channel in,
//! complex baseband out at an integer fraction of the ADC rate.
//!
//! This is what turns a direct-sampling HF input (the whole of 0 .. fs/2 as
//! one real signal) into the IQ capture the rest of xng expects: `decim`
//! times slower, centred on any frequency in the first Nyquist zone.
//!
//! One step does the mixing, the low-pass and the decimation. Output `m`
//! is `sum_i x[mD + i] h[i] e^{-jw(mD + i)}`, which factors into a dot
//! product of the real input with fixed complex taps `h[i] e^{-jwi}` and one
//! phasor `e^{-jwmD}` per output. So nothing runs at the ADC rate except
//! that dot product, a real-times-real loop that compilers vectorize, and a
//! retune is new taps: no hardware is touched.
//!
//! The low-pass is a Kaiser-windowed sinc of [`TAPS_PER_DECIM`] taps per
//! unit of decimation: flat over the middle 80% of the output, and what
//! folds into that 80% from outside is down by about 65 dB.

use num_complex::Complex;

/// Filter length per unit of decimation.
pub const TAPS_PER_DECIM: usize = 20;
/// Kaiser window shape for about 65 dB of stopband.
const KAISER_BETA: f64 = 6.2;
/// Samples per vector step of the dot product.
const LANES: usize = 8;

/// Zeroth-order modified Bessel function of the first kind.
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > sum * 1e-17 {
        term *= (x / (2.0 * k)).powi(2);
        sum += term;
        k += 1.0;
    }
    sum
}

/// Low-pass prototype for decimating by `decim`: cut-off at the output's
/// Nyquist frequency (the middle of the transition band), unity gain at DC.
fn lowpass(decim: usize) -> Vec<f64> {
    let n = decim * TAPS_PER_DECIM;
    let mid = (n - 1) as f64 / 2.0;
    let cutoff = 0.5 / decim as f64; // cycles per input sample
    let mut h: Vec<f64> = (0..n)
        .map(|i| {
            let t = i as f64 - mid;
            let sinc = if t == 0.0 {
                2.0 * cutoff
            } else {
                (std::f64::consts::TAU * cutoff * t).sin() / (std::f64::consts::PI * t)
            };
            let r = t / mid;
            sinc * bessel_i0(KAISER_BETA * (1.0 - r * r).max(0.0).sqrt()) / bessel_i0(KAISER_BETA)
        })
        .collect();
    let sum: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= sum);
    h
}

/// A real-to-complex down-converter; see the module text.
pub struct RealDdc {
    decim: usize,
    input_rate: f64,
    proto: Vec<f64>,
    /// `2 h[i] cos(wi)` and `-2 h[i] sin(wi)`: the factor 2 gives a real
    /// carrier of amplitude A a complex output of amplitude A.
    taps_re: Vec<f32>,
    taps_im: Vec<f32>,
    /// `e^{-jwD}`: how far the output phasor turns per output sample.
    step: Complex<f64>,
    phasor: Complex<f64>,
    center_hz: f64,
    /// Input not yet consumed: the filter's history, then new samples.
    buf: Vec<f32>,
    /// Outputs since the phasor was last brought back to unit length.
    since_norm: u32,
}

impl RealDdc {
    /// Convert a real input at `input_rate` to complex baseband at
    /// `input_rate / decim`, centred on `center_hz`.
    pub fn new(input_rate: f64, decim: usize, center_hz: f64) -> Self {
        assert!(decim >= 1 && input_rate > 0.0);
        let proto = lowpass(decim);
        let n = proto.len();
        let mut d = Self {
            decim,
            input_rate,
            proto,
            taps_re: vec![0.0; n],
            taps_im: vec![0.0; n],
            step: Complex::new(1.0, 0.0),
            phasor: Complex::new(1.0, 0.0),
            center_hz: f64::NAN,
            // Start as if silence came before: the first output is ready
            // after `decim` samples, not after a whole filter length.
            buf: vec![0.0; n - decim],
            since_norm: 0,
        };
        d.set_center(center_hz);
        d
    }

    pub fn decim(&self) -> usize {
        self.decim
    }

    pub fn output_rate(&self) -> f64 {
        self.input_rate / self.decim as f64
    }

    pub fn center_hz(&self) -> f64 {
        self.center_hz
    }

    /// Move the output's centre. Takes effect from the next output; the
    /// filter's history is kept, so there is no gap, only a phase step.
    pub fn set_center(&mut self, center_hz: f64) {
        if center_hz == self.center_hz {
            return;
        }
        self.center_hz = center_hz;
        let w = std::f64::consts::TAU * center_hz / self.input_rate;
        for (i, &h) in self.proto.iter().enumerate() {
            let (s, c) = (w * i as f64).sin_cos();
            self.taps_re[i] = (2.0 * h * c) as f32;
            self.taps_im[i] = (-2.0 * h * s) as f32;
        }
        let (s, c) = (w * self.decim as f64).sin_cos();
        self.step = Complex::new(c, -s);
    }

    /// Feed input samples; outputs that become complete are appended to
    /// `out`. Any block sizes give the same output stream.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<Complex<f32>>) {
        self.buf.extend_from_slice(input);
        let n = self.taps_re.len();
        let mut at = 0;
        while at + n <= self.buf.len() {
            let (re, im) = dot(&self.buf[at..at + n], &self.taps_re, &self.taps_im);
            let y = Complex::new(re as f64, im as f64) * self.phasor;
            out.push(Complex::new(y.re as f32, y.im as f32));
            self.phasor *= self.step;
            self.since_norm += 1;
            if self.since_norm == 4096 {
                self.phasor /= self.phasor.norm();
                self.since_norm = 0;
            }
            at += self.decim;
        }
        self.buf.drain(..at);
    }
}

/// `sum x[i] a[i]` and `sum x[i] b[i]`. On x86-64 with AVX2 the same loop
/// is compiled a second time for 8-wide registers and picked at run time:
/// it is nearly all of the down-converter's work, at the ADC rate.
fn dot(x: &[f32], a: &[f32], b: &[f32]) -> (f32, f32) {
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2")]
        unsafe fn dot_avx2(x: &[f32], a: &[f32], b: &[f32]) -> (f32, f32) {
            dot_lanes(x, a, b)
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the CPU has AVX2, just checked.
            return unsafe { dot_avx2(x, a, b) };
        }
    }
    dot_lanes(x, a, b)
}

/// The dot products in [`LANES`] independent partial sums, so the loop
/// becomes vector code (a single running sum cannot: float addition is not
/// reordered for us).
#[inline(always)]
fn dot_lanes(x: &[f32], a: &[f32], b: &[f32]) -> (f32, f32) {
    let (mut sa, mut sb) = ([0.0f32; LANES], [0.0f32; LANES]);
    let (xc, ac, bc) = (x.chunks_exact(LANES), a.chunks_exact(LANES), b.chunks_exact(LANES));
    let (xr, ar, br) = (xc.remainder(), ac.remainder(), bc.remainder());
    for ((x, a), b) in xc.zip(ac).zip(bc) {
        for k in 0..LANES {
            sa[k] += x[k] * a[k];
            sb[k] += x[k] * b[k];
        }
    }
    let (mut ta, mut tb) = (sa.iter().sum::<f32>(), sb.iter().sum::<f32>());
    for k in 0..xr.len() {
        ta += xr[k] * ar[k];
        tb += xr[k] * br[k];
    }
    (ta, tb)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: f64 = 50e6;

    fn tone(freq: f64, amp: f32, n: usize) -> Vec<f32> {
        (0..n).map(|i| amp * (std::f64::consts::TAU * freq / FS * i as f64).cos() as f32).collect()
    }

    /// Amplitude and frequency (Hz, from the phase advance) of the output,
    /// past the filter's start-up.
    fn measure(out: &[Complex<f32>], rate: f64, skip: usize) -> (f64, f64) {
        let o = &out[skip..];
        let amp = (o.iter().map(|x| x.norm_sqr() as f64).sum::<f64>() / o.len() as f64).sqrt();
        let rot: Complex<f64> =
            o.windows(2).map(|w| w[1] * w[0].conj()).map(|c| Complex::new(c.re as f64, c.im as f64)).sum();
        (amp, rot.arg() / std::f64::consts::TAU * rate)
    }

    fn run(decim: usize, center: f64, input: &[f32]) -> Vec<Complex<f32>> {
        let mut d = RealDdc::new(FS, decim, center);
        let mut out = Vec::new();
        d.process(input, &mut out);
        out
    }

    #[test]
    fn a_carrier_comes_out_at_its_offset_with_its_amplitude() {
        // HFDL on 8927 kHz, captured 1 MS/s wide around 8.9 MHz.
        let out = run(50, 8_900_000.0, &tone(8_927_000.0, 0.25, 400_000));
        assert_eq!(out.len(), 400_000 / 50);
        let (amp, f) = measure(&out, 1e6, 100);
        assert!((amp - 0.25).abs() < 0.002, "{amp}");
        assert!((f - 27_000.0).abs() < 1.0, "{f}");
        // Below the centre reads negative.
        let (_, f) = measure(&run(50, 8_900_000.0, &tone(8_600_000.0, 0.25, 400_000)), 1e6, 100);
        assert!((f + 300_000.0).abs() < 1.0, "{f}");
    }

    #[test]
    fn the_passband_is_flat_and_what_would_alias_is_far_down() {
        let level = |f: f64| 20.0 * measure(&run(50, 10e6, &tone(f, 1.0, 300_000)), 1e6, 100).0.log10();
        // Flat to 40% of the output rate either side of the centre.
        for off in [0.0, 150e3, -390e3, 400e3] {
            assert!(level(10e6 + off).abs() < 0.1, "{off}: {} dB", level(10e6 + off));
        }
        // From 60% out, a signal would fold back inside that 80%.
        for off in [600e3, -650e3, 1.0e6, 3.3e6, -7.77e6, 12e6] {
            assert!(level(10e6 + off) < -60.0, "{off}: {} dB", level(10e6 + off));
        }
    }

    #[test]
    fn block_sizes_do_not_change_the_output() {
        let x = tone(5_450_000.0, 0.5, 100_003);
        let whole = run(25, 5.4e6, &x);
        let mut d = RealDdc::new(FS, 25, 5.4e6);
        let mut out = Vec::new();
        let mut rest = &x[..];
        for n in [1usize, 7, 24, 25, 26, 499, 500, 4096, 13, 50_000].iter().cycle() {
            if rest.is_empty() {
                break;
            }
            let n = (*n).min(rest.len());
            d.process(&rest[..n], &mut out);
            rest = &rest[n..];
        }
        assert_eq!(out.len(), whole.len());
        assert!(out.iter().zip(&whole).all(|(a, b)| (a - b).norm() < 1e-6));
    }

    #[test]
    fn a_retune_moves_the_centre_without_a_gap() {
        let x = tone(13_270_000.0, 0.25, 200_000);
        let mut d = RealDdc::new(FS, 100, 13.2e6);
        let (mut a, mut b) = (Vec::new(), Vec::new());
        d.process(&x[..100_000], &mut a);
        d.set_center(13.3e6);
        assert_eq!(d.center_hz(), 13.3e6);
        d.process(&x[100_000..], &mut b);
        assert_eq!(a.len() + b.len(), 2_000);
        assert!((measure(&a, 500e3, 50).1 - 70_000.0).abs() < 1.0);
        let (amp, f) = measure(&b, 500e3, 50);
        assert!((f + 30_000.0).abs() < 1.0 && (amp - 0.25).abs() < 0.002, "{f} {amp}");
    }

    #[test]
    fn low_frequencies_work_down_to_the_bottom_of_the_band() {
        // DCF77 on 77.5 kHz in a 250 kS/s capture centred on 100 kHz.
        let out = run(200, 100_000.0, &tone(77_500.0, 0.1, 2_000_000));
        let (amp, f) = measure(&out, 250e3, 100);
        // The carrier's mirror image (at -77.5 kHz, 177.5 kHz below the
        // centre) is outside the capture, so only the carrier remains.
        assert!((f + 22_500.0).abs() < 1.0 && (amp - 0.1).abs() < 0.001, "{f} {amp}");
        assert_eq!(RealDdc::new(FS, 200, 0.0).output_rate(), 250e3);
    }
}
