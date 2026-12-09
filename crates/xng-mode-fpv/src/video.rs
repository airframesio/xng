//! Is this carrier analog video?
//!
//! Composite video repeats every line: 64 µs (PAL, 15 625 Hz) or 63.556 µs
//! (NTSC, 15 734 Hz), with the same sync pulse at the same place and nearly
//! the same picture as the line before. FM-discriminate the carrier and its
//! output correlates strongly with itself one, two, three and four lines
//! later, and not in between. Nothing else in these bands does that: Wi-Fi,
//! OFDM video links and frequency hoppers give no line-rate correlation. So
//! the check needs no sync lock and no picture, only a few milliseconds of
//! samples.
//!
//! The same periodicity shows in the envelope when the capture holds only a
//! slice of the carrier (a narrow radio turns the frequency swing into
//! amplitude), so both are tried and the stronger one is reported.

use num_complex::Complex;
use serde::Serialize;

pub const PAL_LINE_S: f64 = 64.0e-6;
/// 1 / (4.5 MHz / 286).
pub const NTSC_LINE_S: f64 = 286.0 / 4.5e6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Standard {
    Pal,
    Ntsc,
}

impl Standard {
    pub fn as_str(&self) -> &'static str {
        match self {
            Standard::Pal => "pal",
            Standard::Ntsc => "ntsc",
        }
    }

    pub fn line_s(&self) -> f64 {
        match self {
            Standard::Pal => PAL_LINE_S,
            Standard::Ntsc => NTSC_LINE_S,
        }
    }

    pub fn line_hz(&self) -> f64 {
        1.0 / self.line_s()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Method {
    /// FM discriminator output.
    Fm,
    /// Envelope (a slice of the carrier).
    Envelope,
}

/// Result of the line-rate check on one carrier.
#[derive(Debug, Clone, Copy)]
pub struct VideoCheck {
    /// Line-rate correlation: the lowest of the correlations 1–4 lines apart
    /// minus the correlation between lines. 0 for anything that is not
    /// video, up to about 0.95 for a clean picture.
    pub line_corr: f32,
    /// PAL or NTSC line timing, when the long lags separate them.
    pub standard: Option<Standard>,
    pub method: Method,
    /// Envelope variance over its squared mean after the channel filter:
    /// 0 for a constant-envelope (FM) carrier, 1 for noise or OFDM.
    pub envelope_cv2: f32,
}

/// Line correlation needed to call a carrier video. Noise and OFDM measure
/// under 0.02 on 20 ms.
pub const CONFIRM_CORR: f32 = 0.10;

fn lowpass(cutoff: f64, taps: usize) -> Vec<f32> {
    // Hamming-windowed sinc; `cutoff` is a fraction of the sample rate.
    let m = (taps - 1) as f64;
    let mut h: Vec<f64> = (0..taps)
        .map(|i| {
            let x = i as f64 - m / 2.0;
            let s = if x == 0.0 { 2.0 * cutoff } else { (2.0 * std::f64::consts::PI * cutoff * x).sin() / (std::f64::consts::PI * x) };
            s * (0.54 - 0.46 * (2.0 * std::f64::consts::PI * i as f64 / m).cos())
        })
        .collect();
    let sum: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= sum);
    h.into_iter().map(|v| v as f32).collect()
}

/// Normalized autocorrelation of zero-mean `y` at a fractional `lag`
/// (linear interpolation).
fn rho(y: &[f32], energy: f64, lag: f64) -> f32 {
    let i = lag.floor() as usize;
    let fr = (lag - i as f64) as f32;
    if y.len() < i + 2 || energy <= 0.0 {
        return 0.0;
    }
    let n = y.len() - i - 1;
    let mut acc = 0.0f64;
    for k in 0..n {
        acc += (y[k] * (y[k + i] * (1.0 - fr) + y[k + i + 1] * fr)) as f64;
    }
    // Scale to the full-length energy so short overlaps are not flattered.
    (acc / energy * (y.len() as f64 / n as f64)) as f32
}

/// Score one real stream sampled at `fd`: (line correlation, standard).
fn score(y: &mut [f32], fd: f64) -> (f32, Option<Standard>) {
    if y.len() < (10.0 * PAL_LINE_S * fd) as usize {
        return (0.0, None);
    }
    let mean = y.iter().map(|v| *v as f64).sum::<f64>() / y.len() as f64;
    y.iter_mut().for_each(|v| *v -= mean as f32);
    let energy: f64 = y.iter().map(|v| (*v as f64) * (*v as f64)).sum();
    let mut best = (f32::MIN, Standard::Pal, 0.0f32);
    for std in [Standard::Pal, Standard::Ntsc] {
        let t = std.line_s() * fd;
        let near = (1..=4).map(|k| rho(y, energy, k as f64 * t)).fold(f32::MAX, f32::min);
        // Between lines: what a slowly varying picture correlates anyway.
        let null = [1.37, 2.61, 3.43].iter().map(|k| rho(y, energy, k * t)).fold(0.0f32, f32::max);
        // Long lags: the two line rates are 7 µs apart after 16 lines.
        let lines_avail = y.len() as f64 / t;
        let far: Vec<f32> = [8.0, 16.0, 32.0]
            .iter()
            .filter(|k| lines_avail > **k * 3.0)
            .map(|k| rho(y, energy, k * t))
            .collect();
        let far = if far.is_empty() { near } else { far.iter().sum::<f32>() / far.len() as f32 };
        let s = near - null;
        // Rank the standards by the long lags, where they differ.
        if far + 0.25 * s > best.0 {
            best = (far + 0.25 * s, std, s);
        }
    }
    // Decide the standard only when the other one is clearly worse.
    let other = match best.1 {
        Standard::Pal => Standard::Ntsc,
        Standard::Ntsc => Standard::Pal,
    };
    let far = |std: Standard| {
        let t = std.line_s() * fd;
        let lines_avail = y.len() as f64 / t;
        let v: Vec<f32> =
            [8.0, 16.0, 32.0].iter().filter(|k| lines_avail > **k * 3.0).map(|k| rho(y, energy, k * t)).collect();
        if v.is_empty() { None } else { Some(v.iter().sum::<f32>() / v.len() as f32) }
    };
    let standard = match (far(best.1), far(other)) {
        (Some(a), Some(b)) if a - b > 0.04 && a > 0.05 => Some(best.1),
        _ => None,
    };
    (best.2.max(0.0), standard)
}

/// Check the carrier at `offset_hz` (from the capture centre) of about
/// `bandwidth_hz` in `iq`, sampled at `sample_rate`.
pub fn check(iq: &[Complex<f32>], sample_rate: f64, offset_hz: f64, bandwidth_hz: f64) -> VideoCheck {
    // Channel filter: the carrier's own width, at most ±4 MHz (the sync and
    // most of the picture energy sit near the rest frequency) and what the
    // capture holds on that side.
    let room = (sample_rate * 0.47 - offset_hz.abs()).max(sample_rate * 0.05);
    let half = (bandwidth_hz / 2.0 + 0.3e6).clamp(0.4e6, 4.0e6).min(room);
    let d1 = ((sample_rate / (2.2 * half)).floor() as usize).max(1);
    let fd1 = sample_rate / d1 as f64;
    let taps = lowpass(half / sample_rate, (4 * d1 + 1).clamp(17, 65) | 1);
    let nt = taps.len();

    // Mix down, filter and decimate in one pass.
    let step = -2.0 * std::f64::consts::PI * offset_hz / sample_rate;
    let rot = Complex::new(step.cos() as f32, step.sin() as f32);
    let mut lo = Complex::new(1.0f32, 0.0);
    let mut mixed: Vec<Complex<f32>> = Vec::with_capacity(iq.len());
    for (i, s) in iq.iter().enumerate() {
        mixed.push(*s * lo);
        lo *= rot;
        if i & 1023 == 0 {
            lo /= lo.norm();
        }
    }
    let mut ch: Vec<Complex<f32>> = Vec::with_capacity(iq.len() / d1 + 1);
    let mut i = 0;
    while i + nt <= mixed.len() {
        let mut acc = Complex::new(0.0f32, 0.0);
        for (k, t) in taps.iter().enumerate() {
            acc += mixed[i + k] * *t;
        }
        ch.push(acc);
        i += d1;
    }
    if ch.len() < 64 {
        return VideoCheck { line_corr: 0.0, standard: None, method: Method::Fm, envelope_cv2: 1.0 };
    }

    // Envelope statistics.
    let env: Vec<f32> = ch.iter().map(|c| c.norm_sqr()).collect();
    let em = env.iter().map(|v| *v as f64).sum::<f64>() / env.len() as f64;
    let ev = env.iter().map(|v| (*v as f64 - em).powi(2)).sum::<f64>() / env.len() as f64;
    let envelope_cv2 = if em > 0.0 { (ev / (em * em)) as f32 } else { 1.0 };

    // Discriminator, then both streams averaged down to about 1.5 MS/s.
    let d2 = ((fd1 / 1.5e6).round() as usize).max(1);
    let fd2 = fd1 / d2 as f64;
    let n2 = (ch.len() - 1) / d2;
    let mut fm = Vec::with_capacity(n2);
    let mut am = Vec::with_capacity(n2);
    for b in 0..n2 {
        let (mut f, mut a) = (0.0f32, 0.0f32);
        for k in 0..d2 {
            let j = b * d2 + k + 1;
            let p = ch[j] * ch[j - 1].conj();
            f += p.im.atan2(p.re);
            a += env[j];
        }
        fm.push(f / d2 as f32);
        am.push(a / d2 as f32);
    }
    let (fc, fs) = score(&mut fm, fd2);
    let (ac, as_) = score(&mut am, fd2);
    if ac > fc {
        VideoCheck { line_corr: ac, standard: as_, method: Method::Envelope, envelope_cv2 }
    } else {
        VideoCheck { line_corr: fc, standard: fs, method: Method::Fm, envelope_cv2 }
    }
}
