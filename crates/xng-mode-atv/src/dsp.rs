//! Small real-valued DSP helpers: windowed-sinc low-pass design, a
//! streaming decimating FIR and block convolution.

/// Hamming-windowed sinc low-pass, `cutoff` as a fraction of the sample
/// rate (0..0.5), unity gain at DC. `num_taps` is made odd.
pub fn lowpass(cutoff: f64, num_taps: usize) -> Vec<f32> {
    let n = num_taps.max(3) | 1;
    let mid = (n / 2) as f64;
    let fc = cutoff.clamp(1e-4, 0.5);
    let mut taps: Vec<f64> = (0..n)
        .map(|i| {
            let x = i as f64 - mid;
            let sinc = if x == 0.0 {
                2.0 * fc
            } else {
                (2.0 * std::f64::consts::PI * fc * x).sin() / (std::f64::consts::PI * x)
            };
            let w = 0.54 - 0.46 * (2.0 * std::f64::consts::PI * i as f64 / (n - 1) as f64).cos();
            sinc * w
        })
        .collect();
    let sum: f64 = taps.iter().sum();
    for t in &mut taps {
        *t /= sum;
    }
    taps.into_iter().map(|t| t as f32).collect()
}

/// Number of taps for a Hamming low-pass with the given transition width
/// (both as fractions of the sample rate).
pub fn taps_for_transition(transition: f64) -> usize {
    ((3.3 / transition.max(1e-3)).ceil() as usize).clamp(7, 255) | 1
}

/// `out[j] = Σ taps[k] · input[j + k]` for every `j` with a full window:
/// `out.len() == input.len() - taps.len() + 1`. With symmetric taps of
/// length `2h + 1`, `out[j]` is the zero-phase filtered value of
/// `input[j + h]`.
pub fn convolve_valid(input: &[f32], taps: &[f32], out: &mut Vec<f32>) {
    out.clear();
    if input.len() < taps.len() {
        return;
    }
    let n = input.len() - taps.len() + 1;
    out.resize(n, 0.0);
    // Tap by tap, so the inner loop is a plain scaled add that vectorizes.
    for (k, t) in taps.iter().enumerate() {
        for (o, x) in out.iter_mut().zip(&input[k..k + n]) {
            *o += t * x;
        }
    }
}

/// `atan2(y, x)` to about 1e-4 rad (polynomial; the discriminator runs it
/// on every capture sample).
#[inline]
pub fn fast_atan2(y: f32, x: f32) -> f32 {
    let (ax, ay) = (x.abs(), y.abs());
    let (lo, hi) = if ax < ay { (ax, ay) } else { (ay, ax) };
    if hi == 0.0 {
        return 0.0;
    }
    let a = lo / hi;
    let s = a * a;
    let mut r = ((-0.046_496_475 * s + 0.159_314_22) * s - 0.327_622_76) * s * a + a;
    if ay > ax {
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

/// Linear interpolation of a complex sequence at fractional index `x`
/// (clamped).
#[inline]
pub fn lerp_c(y: &[num_complex::Complex<f32>], x: f64) -> num_complex::Complex<f32> {
    let x = x.clamp(0.0, (y.len() - 1) as f64);
    let i = x as usize;
    let f = (x - i as f64) as f32;
    if i + 1 < y.len() {
        y[i] + (y[i + 1] - y[i]) * f
    } else {
        y[i]
    }
}

/// Streaming FIR that keeps every `decim`-th output.
pub struct DecimFir {
    taps: Vec<f32>,
    decim: usize,
    hist: Vec<f32>,
    /// Input samples still to skip before the next output.
    phase: usize,
}

impl DecimFir {
    pub fn new(taps: Vec<f32>, decim: usize) -> Self {
        Self {
            taps,
            decim: decim.max(1),
            hist: Vec::new(),
            phase: 0,
        }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.hist.extend_from_slice(input);
        let n = self.taps.len();
        let mut pos = self.phase;
        while pos + n <= self.hist.len() {
            let w = &self.hist[pos..pos + n];
            // Four partial sums so the compiler can vectorize the dot product.
            let mut acc = [0.0f32; 4];
            let (wc, tc) = (w.chunks_exact(4), self.taps.chunks_exact(4));
            let (wr, tr) = (wc.remainder(), tc.remainder());
            for (a, b) in wc.zip(tc) {
                for k in 0..4 {
                    acc[k] += a[k] * b[k];
                }
            }
            let mut sum = acc[0] + acc[1] + acc[2] + acc[3];
            for (a, b) in wr.iter().zip(tr) {
                sum += a * b;
            }
            out.push(sum);
            pos += self.decim;
        }
        // Keep the unconsumed tail; `pos` may point past it.
        let drop = pos.min(self.hist.len());
        self.hist.drain(..drop);
        self.phase = pos - drop;
    }
}

/// Linear interpolation of `y` at fractional index `x` (clamped).
#[inline]
pub fn lerp(y: &[f32], x: f64) -> f32 {
    if y.is_empty() {
        return 0.0;
    }
    let x = x.clamp(0.0, (y.len() - 1) as f64);
    // `x` is not negative, so the cast truncates like `floor`.
    let i = x as usize;
    let f = (x - i as f64) as f32;
    if i + 1 < y.len() {
        y[i] + (y[i + 1] - y[i]) * f
    } else {
        y[i]
    }
}

/// Mean of `y` over the fractional index range `[a, b)` (sampled at whole
/// indices; falls back to the midpoint for ranges shorter than a sample).
#[inline]
pub fn mean(y: &[f32], a: f64, b: f64) -> f32 {
    let lo = a.ceil().max(0.0) as usize;
    let hi = (b.floor().max(0.0) as usize).min(y.len());
    if hi > lo {
        y[lo..hi].iter().sum::<f32>() / (hi - lo) as f32
    } else {
        lerp(y, 0.5 * (a + b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowpass_passes_dc_and_stops_high() {
        let taps = lowpass(0.1, 41);
        assert!((taps.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        let resp = |f: f64| -> f64 {
            let (mut re, mut im) = (0.0, 0.0);
            for (k, t) in taps.iter().enumerate() {
                let p = 2.0 * std::f64::consts::PI * f * k as f64;
                re += *t as f64 * p.cos();
                im -= *t as f64 * p.sin();
            }
            (re * re + im * im).sqrt()
        };
        assert!(resp(0.03) > 0.95);
        assert!(resp(0.25) < 0.01);
    }

    #[test]
    fn decim_fir_matches_block_convolution_across_chunks() {
        let taps = lowpass(0.2, 9);
        let input: Vec<f32> = (0..200).map(|i| ((i * 37 % 17) as f32) - 8.0).collect();
        let mut full = Vec::new();
        convolve_valid(&input, &taps, &mut full);
        let want: Vec<f32> = full.iter().step_by(3).copied().collect();
        let mut fir = DecimFir::new(taps, 3);
        let mut got = Vec::new();
        for chunk in input.chunks(7) {
            fir.process(chunk, &mut got);
        }
        assert_eq!(got.len(), want.len());
        for (a, b) in got.iter().zip(&want) {
            assert!((a - b).abs() < 1e-5);
        }
    }

    #[test]
    fn fast_atan2_is_close() {
        for i in 0..2000 {
            let a = (i as f32 / 2000.0 - 0.5) * 2.0 * std::f32::consts::PI * 0.999;
            let (y, x) = (a.sin() * 3.0, a.cos() * 3.0);
            assert!((fast_atan2(y, x) - y.atan2(x)).abs() < 2e-4, "{a}");
        }
        assert_eq!(fast_atan2(0.0, 0.0), 0.0);
    }

    #[test]
    fn mean_and_lerp() {
        let y = [0.0, 1.0, 2.0, 3.0];
        assert_eq!(lerp(&y, 1.5), 1.5);
        assert_eq!(mean(&y, 1.0, 3.0), 1.5);
        assert_eq!(mean(&y, 1.2, 1.4), lerp(&y, 1.3));
    }
}
