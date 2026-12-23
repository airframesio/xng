//! Real ADC samples to complex baseband: the RX-888 has no tuner on its HF
//! path, so "tuning" is arithmetic done here.
//!
//! The ADC's real 16-bit samples at `Fs` are mixed to the wanted centre
//! frequency and halved in rate by a chain of half-band filters until the
//! rate is `Fs / 2^k`. Each half-band is only as long as it needs to be to
//! keep aliases out of the middle 80 % of the *final* output band, so the
//! stages that run at the highest rates are the shortest; the outer 10 % at
//! each edge of the output rolls off, as behind any radio's analog filter.
//!
//! The first stage is where the samples are fastest (64 to 130 million a
//! second), so it does the least per sample: the oscillator there only
//! takes frequencies whose cycle repeats every [`GRID`] samples, which lets
//! it be folded into the filter's taps ahead of time. One pass over the real
//! samples then mixes, filters and halves the rate. What is left of the
//! wanted frequency (under `Fs / 512`) is taken out by a second, exact
//! oscillator a few stages later, where the rate is a fraction of the ADC's.
//!
//! Original code; the filters are Kaiser-windowed half-bands designed at
//! start-up.

use num_complex::Complex;

type C = Complex<f32>;

/// The share of the output rate the filters keep clean: +/-0.4 of it.
pub const USABLE: f64 = 0.8;
/// Stop-band attenuation the half-bands are designed for, dB.
const STOP_DB: f64 = 70.0;
/// The first oscillator's cycle, input samples: it takes multiples of
/// `Fs / GRID`.
pub const GRID: usize = 256;
/// Samples of the second oscillator per exact phase computation.
const NCO_BLOCK: usize = 64;
/// The second oscillator runs after at most this many halvings.
const MAX_PRE: usize = 3;

/// Zeroth-order modified Bessel function of the first kind (Kaiser window).
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, q) = (1.0, 1.0, x * x / 4.0);
    for k in 1..64 {
        term *= q / (k * k) as f64;
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

/// The odd-offset taps of a half-band low-pass whose pass band ends at
/// `pass` (cycles per input sample, below 0.25) and whose stop band starts
/// at `0.5 - pass`: `taps[j]` multiplies the samples `2j + 1` either side of
/// the centre; the even offsets are zero. Scaled for unity gain at DC, so
/// the centre tap is `1 - 2 * sum(taps)` (very nearly one half).
fn halfband_taps(pass: f64) -> Vec<f64> {
    let transition = 0.5 - 2.0 * pass;
    let n = ((STOP_DB - 7.95) / (14.36 * transition)).ceil() as usize;
    // Lengths 4m + 3 put a non-zero tap at each end.
    let m = n.saturating_sub(3).div_ceil(4).max(1);
    let half = (2 * m + 1) as f64; // offset of the outermost tap
    let beta = 0.1102 * (STOP_DB - 8.7);
    let taps: Vec<f64> = (0..=m)
        .map(|j| {
            let k = (2 * j + 1) as f64;
            let sinc = (std::f64::consts::FRAC_PI_2 * k).sin() / (std::f64::consts::PI * k);
            // The window runs to one sample past the last tap.
            let w = bessel_i0(beta * (1.0 - (k / (half + 1.0)).powi(2)).sqrt()) / bessel_i0(beta);
            sinc * w
        })
        .collect();
    let dc = 0.5 + 2.0 * taps.iter().sum::<f64>();
    taps.iter().map(|t| t / dc).collect()
}

fn centre_tap(taps: &[f64]) -> f64 {
    1.0 - 2.0 * taps.iter().sum::<f64>()
}

/// Which build of the inner loops to run (as the Airspy converter does).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kernel {
    /// Vectorised for the build's baseline target (SSE2 on x86-64, NEON on
    /// aarch64).
    Generic,
    /// The same loops compiled for AVX2 with fused multiply-add.
    #[cfg(target_arch = "x86_64")]
    Avx2Fma,
}

impl Kernel {
    fn detect() -> Self {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma") {
            return Kernel::Avx2Fma;
        }
        Kernel::Generic
    }
}

/// `acc += x * t`, both halves of a complex tap on real samples.
#[inline(always)]
fn real_taps<const FMA: bool>(acc_re: &mut [f32], acc_im: &mut [f32], x: &[f32], tr: &[f32], ti: &[f32]) {
    let n = acc_re.len();
    let (acc_im, x, tr, ti) = (&mut acc_im[..n], &x[..n], &tr[..n], &ti[..n]);
    for i in 0..n {
        if FMA {
            acc_re[i] = x[i].mul_add(tr[i], acc_re[i]);
            acc_im[i] = x[i].mul_add(ti[i], acc_im[i]);
        } else {
            acc_re[i] += x[i] * tr[i];
            acc_im[i] += x[i] * ti[i];
        }
    }
}

/// # Safety
///
/// The CPU must support AVX2 and FMA.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn real_taps_avx2(acc_re: &mut [f32], acc_im: &mut [f32], x: &[f32], tr: &[f32], ti: &[f32]) {
    real_taps::<true>(acc_re, acc_im, x, tr, ti);
}

/// `acc += (below + above) * t`: one symmetric pair of a half-band's taps.
#[inline(always)]
fn pair_tap(acc: &mut [C], below: &[C], above: &[C], t: f32) {
    let n = acc.len();
    let (below, above) = (&below[..n], &above[..n]);
    for i in 0..n {
        acc[i] += (below[i] + above[i]) * t;
    }
}

/// # Safety
///
/// The CPU must support AVX2 and FMA.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn pair_tap_avx2(acc: &mut [C], below: &[C], above: &[C], t: f32) {
    pair_tap(acc, below, above, t);
}

/// The first stage: real samples in, mixed by an on-grid oscillator,
/// half-band filtered and halved in rate, complex out.
///
/// With the input split into its even and odd samples, a half-band of
/// length `4m + 3` is `2m + 2` taps on the even ones and the centre tap on
/// one odd one. The oscillator's value at each of those samples depends
/// only on the output's position in the oscillator's cycle, so each of the
/// `GRID / 2` positions gets its own ready-multiplied complex taps.
struct First {
    /// Taps on the even stream: for each of the `width` taps, its value at
    /// each of the `GRID / 2` positions. Laid out so that a run of outputs
    /// reads one tap's row and the samples side by side.
    re: Vec<f32>,
    im: Vec<f32>,
    /// The centre tap, per position.
    centre_re: Vec<f32>,
    centre_im: Vec<f32>,
    /// Even-stream taps per output: `2m + 2`.
    width: usize,
    even: Vec<f32>,
    odd: Vec<f32>,
    /// An input sample waiting for its pair.
    carry: Option<f32>,
    /// The next output's position in the oscillator's cycle.
    pos: usize,
    kernel: Kernel,
}

impl First {
    /// `cycles` is the oscillator's frequency in cycles per [`GRID`]
    /// samples; `scale` multiplies the output.
    fn new(pass: f64, cycles: i64, scale: f64) -> Self {
        let taps = halfband_taps(pass);
        let (m, width) = (taps.len() - 1, 2 * taps.len());
        let c = 2 * m + 1;
        let osc = |n: usize| {
            let turns = (cycles * n as i64).rem_euclid(GRID as i64) as f64 / GRID as f64;
            let a = -std::f64::consts::TAU * turns;
            (a.cos() * scale, a.sin() * scale)
        };
        const H: usize = GRID / 2;
        let (mut re, mut im) = (vec![0.0; width * H], vec![0.0; width * H]);
        let (mut centre_re, mut centre_im) = (vec![0.0; H], vec![0.0; H]);
        for pos in 0..H {
            for e in 0..width {
                // Input sample 2 pos + 2e, |2e - c| from the centre.
                let h = taps[((2 * e).abs_diff(c) - 1) / 2];
                let (cos, sin) = osc(2 * pos + 2 * e);
                re[e * H + pos] = (h * cos) as f32;
                im[e * H + pos] = (h * sin) as f32;
            }
            let (cos, sin) = osc(2 * pos + c);
            let h = centre_tap(&taps);
            centre_re[pos] = (h * cos) as f32;
            centre_im[pos] = (h * sin) as f32;
        }
        let kernel = Kernel::detect();
        Self { re, im, centre_re, centre_im, width, even: Vec::new(), odd: Vec::new(), carry: None, pos: 0, kernel }
    }

    fn process(&mut self, raw: &[i16], out: &mut Vec<C>) {
        let mut raw = raw;
        if let (Some(e), Some((&o, rest))) = (self.carry, raw.split_first()) {
            self.even.push(e);
            self.odd.push(o as f32);
            self.carry = None;
            raw = rest;
        }
        let (pairs, last) = raw.as_chunks::<2>();
        self.even.extend(pairs.iter().map(|p| p[0] as f32));
        self.odd.extend(pairs.iter().map(|p| p[1] as f32));
        if let [x] = last {
            self.carry = Some(*x as f32);
        }
        let (w, m) = (self.width, self.width / 2 - 1);
        let n = (self.even.len() + 1).saturating_sub(w);
        out.reserve(n);
        const H: usize = GRID / 2;
        let mut k = 0;
        while k < n {
            // A run of outputs up to the end of the oscillator's cycle: tap
            // by tap, each a plain multiply-add over neighbouring samples.
            let (pos, run) = (self.pos, (n - k).min(H - self.pos));
            let (mut acc_re, mut acc_im) = ([0.0f32; H], [0.0f32; H]);
            let (acc_re, acc_im) = (&mut acc_re[..run], &mut acc_im[..run]);
            let rows = [(&self.odd[k + m..k + m + run], &self.centre_re[pos..pos + run], &self.centre_im[pos..pos + run])];
            let taps = (0..w).map(|e| {
                let at = e * H + pos;
                (&self.even[k + e..k + e + run], &self.re[at..at + run], &self.im[at..at + run])
            });
            for (x, tr, ti) in rows.into_iter().chain(taps) {
                match self.kernel {
                    Kernel::Generic => real_taps::<false>(acc_re, acc_im, x, tr, ti),
                    #[cfg(target_arch = "x86_64")]
                    // SAFETY: detect() found AVX2 and FMA on this CPU.
                    Kernel::Avx2Fma => unsafe { real_taps_avx2(acc_re, acc_im, x, tr, ti) },
                }
            }
            out.extend(acc_re.iter().zip(acc_im.iter()).map(|(&re, &im)| C::new(re, im)));
            self.pos = (pos + run) % H;
            k += run;
        }
        self.even.drain(..n);
        self.odd.drain(..n);
    }
}

/// A later halve-the-rate stage, complex in and out.
struct Halfband {
    taps: Vec<f32>,
    centre: f32,
    even: Vec<C>,
    odd: Vec<C>,
    carry: Option<C>,
    kernel: Kernel,
}

impl Halfband {
    fn new(pass: f64) -> Self {
        let taps = halfband_taps(pass);
        Self {
            centre: centre_tap(&taps) as f32,
            taps: taps.iter().map(|&t| t as f32).collect(),
            even: Vec::new(),
            odd: Vec::new(),
            carry: None,
            kernel: Kernel::detect(),
        }
    }

    /// Filter length in samples.
    #[cfg(test)]
    fn len(&self) -> usize {
        4 * self.taps.len() - 1
    }

    fn process(&mut self, input: &[C], out: &mut Vec<C>) {
        let mut input = input;
        if let (Some(e), Some((&o, rest))) = (self.carry, input.split_first()) {
            self.even.push(e);
            self.odd.push(o);
            self.carry = None;
            input = rest;
        }
        let (pairs, last) = input.as_chunks::<2>();
        self.even.extend(pairs.iter().map(|p| p[0]));
        self.odd.extend(pairs.iter().map(|p| p[1]));
        if let [x] = last {
            self.carry = Some(*x);
        }
        let m = self.taps.len() - 1;
        let n = (self.even.len() + 1).saturating_sub(2 * m + 2);
        if n == 0 {
            return;
        }
        let start = out.len();
        // Output k: centre x odd[k + m], and tap j on even[k + m - j] and
        // even[k + m + 1 + j].
        out.extend(self.odd[m..m + n].iter().map(|&o| o * self.centre));
        let acc = &mut out[start..];
        for (j, &t) in self.taps.iter().enumerate() {
            let (below, above) = (&self.even[m - j..m - j + n], &self.even[m + 1 + j..m + 1 + j + n]);
            match self.kernel {
                Kernel::Generic => pair_tap(acc, below, above, t),
                #[cfg(target_arch = "x86_64")]
                // SAFETY: detect() found AVX2 and FMA on this CPU.
                Kernel::Avx2Fma => unsafe { pair_tap_avx2(acc, below, above, t) },
            }
        }
        self.even.drain(..n);
        self.odd.drain(..n);
    }
}

/// The exact oscillator for what the on-grid one leaves.
struct Fine {
    /// Phase, cycles, in [0, 1).
    phase: f64,
    /// Cycles per sample at the rate it runs at.
    step: f64,
    /// `e^(j 2 pi step k)` for `k` in a block.
    rot: [C; NCO_BLOCK],
}

impl Fine {
    fn new(step: f64) -> Self {
        let mut rot = [C::new(1.0, 0.0); NCO_BLOCK];
        for (k, r) in rot.iter_mut().enumerate() {
            let a = std::f64::consts::TAU * step * k as f64;
            *r = C::new(a.cos() as f32, a.sin() as f32);
        }
        Self { phase: 0.0, step, rot }
    }

    fn process(&mut self, samples: &mut [C]) {
        for block in samples.chunks_mut(NCO_BLOCK) {
            let a = std::f64::consts::TAU * self.phase;
            let base = C::new(a.cos() as f32, a.sin() as f32);
            for (x, &r) in block.iter_mut().zip(&self.rot) {
                *x *= base * r;
            }
            self.phase = (self.phase + self.step * block.len() as f64).rem_euclid(1.0);
        }
    }
}

/// Real samples at `Fs` in, complex samples at `Fs / decim` centred on a
/// chosen frequency out.
pub struct Ddc {
    decim: u32,
    first: First,
    /// The stages after the first.
    stages: Vec<Halfband>,
    /// How many halvings come before the second oscillator.
    pre: usize,
    fine: Option<Fine>,
    a: Vec<C>,
    b: Vec<C>,
}

impl Ddc {
    /// `decim` is a power of two, at least 2; `centre_ratio` is the centre
    /// frequency over the ADC rate.
    pub fn new(decim: u32, centre_ratio: f64) -> Self {
        assert!(decim >= 2 && decim.is_power_of_two(), "decimation {decim}");
        let n = decim.trailing_zeros() as usize;
        // The second oscillator needs filtering after it, except when there
        // is only one stage: then it costs the output at most 1/256 of its
        // width at one edge, inside the part that rolls off anyway.
        let pre = (n - 1).clamp(1, MAX_PRE);
        // Stage s's input runs at decim / 2^s times the output rate. Stages
        // before the second oscillator also pass what it has yet to remove:
        // up to half a grid step, Fs / (2 GRID).
        let pass = |s: usize| {
            let wanted = USABLE / 2.0 / (decim >> s) as f64;
            let slack = if s < pre && n > 1 { (1 << s) as f64 / (2 * GRID) as f64 } else { 0.0 };
            (wanted + slack).min(0.24)
        };
        let cycles = (centre_ratio * GRID as f64).round() as i64;
        // Half a real sine's amplitude is in its mirror image, which the
        // filters remove: scale by two to give it back.
        let first = First::new(pass(0), cycles, 2.0 / 32768.0);
        let stages = (1..n).map(|s| Halfband::new(pass(s))).collect();
        let mut d = Self { decim, first, stages, pre, fine: None, a: Vec::new(), b: Vec::new() };
        d.set_fine(centre_ratio, cycles);
        d
    }

    fn set_fine(&mut self, centre_ratio: f64, cycles: i64) {
        let left = centre_ratio - cycles as f64 / GRID as f64;
        // In cycles per sample at the second oscillator's rate.
        let step = -left * (1u64 << self.pre) as f64;
        self.fine = (step.abs() > 1e-13).then(|| Fine::new(step));
    }

    /// Move the centre frequency (over the ADC rate) and forget the filters'
    /// history, which belongs to the old one.
    pub fn set_centre(&mut self, centre_ratio: f64) {
        *self = Self::new(self.decim, centre_ratio);
    }

    /// Convert `raw` and append the output to `out`. A full-scale sine comes
    /// out with magnitude one.
    pub fn process(&mut self, raw: &[i16], out: &mut Vec<C>) {
        // Stage 0 is the first; stages 1..n are the half-bands.
        let n = self.stages.len() + 1;
        if n == 1 && self.fine.is_none() {
            return self.first.process(raw, out);
        }
        self.a.clear();
        self.first.process(raw, &mut self.a);
        for s in 1..n {
            if s == self.pre {
                if let Some(f) = &mut self.fine {
                    f.process(&mut self.a);
                }
            }
            if s == n - 1 {
                return self.stages[s - 1].process(&self.a, out);
            }
            self.b.clear();
            self.stages[s - 1].process(&self.a, &mut self.b);
            std::mem::swap(&mut self.a, &mut self.b);
        }
        // One stage only: the second oscillator is the last step.
        if let Some(f) = &mut self.fine {
            f.process(&mut self.a);
        }
        out.extend_from_slice(&self.a);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real tone at `f` (cycles per sample), `amp` of full scale.
    fn tone(f: f64, amp: f64, n: usize) -> Vec<i16> {
        (0..n).map(|k| (amp * 32767.0 * (std::f64::consts::TAU * f * k as f64).cos()).round() as i16).collect()
    }

    /// Power (dB re a full-scale tone) and frequency (cycles per output
    /// sample) of what comes out, skipping the filters' start-up.
    fn measure(out: &[C]) -> (f64, f64) {
        let s = &out[out.len() / 4..];
        let p = s.iter().map(|z| z.norm_sqr() as f64).sum::<f64>() / s.len() as f64;
        let rot: C = s.windows(2).map(|w| w[1] * w[0].conj()).sum();
        (10.0 * p.log10(), (rot.im as f64).atan2(rot.re as f64) / std::f64::consts::TAU)
    }

    fn run(decim: u32, centre: f64, f: f64) -> (f64, f64) {
        let mut d = Ddc::new(decim, centre);
        let mut out = Vec::new();
        // In uneven pieces, as USB transfers and their leftovers arrive.
        for piece in tone(f, 0.5, 400_000).chunks(4099) {
            d.process(piece, &mut out);
        }
        assert!((out.len() as i64 - 400_000 / decim as i64).abs() < 200, "{}", out.len());
        measure(&out)
    }

    #[test]
    fn a_tone_comes_out_at_its_offset_and_level() {
        // 64 MS/s, centre 10 MHz, decimate by 64: 1 MS/s. A tone 100 kHz up.
        let (fs, fc) = (64e6, 10e6);
        let (db, f) = run(64, fc / fs, (fc + 100e3) / fs);
        assert!((db + 6.02).abs() < 0.1, "half scale in, {db} dB out");
        assert!((f - 0.1).abs() < 1e-4, "{f}");
        // And one below the centre comes out negative.
        let (_, f) = run(64, fc / fs, (fc - 250e3) / fs);
        assert!((f + 0.25).abs() < 1e-4, "{f}");
    }

    #[test]
    fn the_usable_band_is_flat_and_what_would_alias_into_it_is_gone() {
        for decim in [2u32, 4, 8, 64] {
            let centre = 0.25;
            let out_rate = 1.0 / decim as f64;
            // Flat across the usable +/-0.4 of the output rate.
            for off in [-0.39, -0.2, 0.0, 0.2, 0.39] {
                let (db, f) = run(decim, centre, centre + off * out_rate);
                assert!((db + 6.02).abs() < 0.2, "decim {decim}, offset {off}: {db} dB");
                assert!((f - off).abs() < 1e-3, "decim {decim}: {off} came out at {f}");
            }
            // A tone that would fold onto the usable band's edge after the
            // last halving: (1 - 0.39) output rates from the centre. (At
            // decimation 2 that is past the ADC's own Nyquist.)
            if decim == 2 {
                continue;
            }
            let (db, _) = run(decim, centre, centre + 0.61 * out_rate);
            assert!(db < -60.0, "decim {decim}: alias at {db} dB");
            let (db, _) = run(decim, centre, centre - 0.61 * out_rate);
            assert!(db < -60.0, "decim {decim}: alias at {db} dB");
        }
        // Far out of band, at a high decimation.
        let (db, _) = run(64, 0.25, 0.25 + 7.3 / 64.0);
        assert!(db < -60.0, "{db}");
    }

    #[test]
    fn the_tones_own_mirror_image_is_removed() {
        // Low in the band, where the mirror at -f is close: 500 kHz at
        // 64 MS/s, 48 kHz out (decimate by 1024 would be 62.5 kHz; use 512).
        let fs = 64e6;
        let mut d = Ddc::new(512, 500e3 / fs);
        let mut out = Vec::new();
        d.process(&tone(510e3 / fs, 0.5, 2_000_000), &mut out);
        let (db, f) = measure(&out);
        assert!((db + 6.02).abs() < 0.1, "{db}");
        assert!((f - 10e3 / (fs / 512.0)).abs() < 1e-4, "{f}");
    }

    #[test]
    fn retuning_moves_the_centre() {
        let mut d = Ddc::new(16, 0.1);
        let mut out = Vec::new();
        d.process(&tone(0.2, 0.5, 100_000), &mut out);
        assert!(measure(&out).0 < -60.0, "0.2 is out of band at centre 0.1");
        d.set_centre(0.2 - 0.01);
        out.clear();
        d.process(&tone(0.2, 0.5, 100_000), &mut out);
        let (db, f) = measure(&out);
        assert!((db + 6.02).abs() < 0.1, "{db}");
        assert!((f - 0.16).abs() < 1e-3, "{f}");
    }

    #[test]
    fn the_baseline_loops_give_what_the_detected_ones_do() {
        let raw = tone(0.1234, 0.7, 50_000);
        let (mut fast, mut plain) = (Ddc::new(8, 0.12), Ddc::new(8, 0.12));
        plain.first.kernel = Kernel::Generic;
        for s in &mut plain.stages {
            s.kernel = Kernel::Generic;
        }
        let (mut a, mut b) = (Vec::new(), Vec::new());
        fast.process(&raw, &mut a);
        plain.process(&raw, &mut b);
        assert_eq!(a.len(), b.len());
        assert!(a.iter().zip(&b).all(|(x, y)| (x - y).norm() < 1e-5));
    }

    #[test]
    fn early_stages_are_short_and_the_last_is_the_long_one() {
        let d = Ddc::new(64, 0.25);
        assert!(4 * (d.first.width / 2) - 1 <= 11, "{}", d.first.width);
        let lens: Vec<usize> = d.stages.iter().map(Halfband::len).collect();
        assert!(lens[0] <= 15, "{lens:?}");
        assert!(lens.windows(2).all(|w| w[0] <= w[1]), "{lens:?}");
        assert!(*lens.last().unwrap() <= 51, "{lens:?}");
    }
}
