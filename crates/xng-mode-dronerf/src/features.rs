//! Per-burst measurements taken from the burst's own IQ.
//!
//! The burst is mixed to its centre and decimated to about 2.5x its
//! bandwidth; everything below is measured on that baseband copy.

use crate::segment::Burst;
use num_complex::Complex;
use rustfft::FftPlanner;
use serde::Serialize;
use xng_dsp::{lowpass_taps, Fir};

/// Coarse modulation class of a burst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modulation {
    /// Multicarrier: noise-like envelope, cyclic-prefix correlation.
    Ofdm,
    /// Linear chirps (LoRa-style chirp spread spectrum).
    Chirp,
    /// Constant envelope, frequency keyed (FSK, GFSK, MSK, FSK-based DSSS).
    Fsk,
    /// Noise-like envelope with no cyclic prefix found, or too weak to tell.
    Other,
}

impl Modulation {
    pub fn as_str(&self) -> &'static str {
        match self {
            Modulation::Ofdm => "ofdm",
            Modulation::Chirp => "chirp",
            Modulation::Fsk => "fsk",
            Modulation::Other => "other",
        }
    }
}

/// What one burst looks like.
#[derive(Debug, Clone, Serialize)]
pub struct BurstFeatures {
    pub t_start_s: f64,
    pub duration_s: f64,
    /// Refined centre relative to the capture centre, Hz.
    pub center_offset_hz: f64,
    /// Refined occupied bandwidth (98 % of the burst's power), Hz.
    pub bandwidth_hz: f64,
    pub power_db: f32,
    pub snr_db: f32,
    pub truncated: bool,
    pub modulation: Modulation,
    /// Standard deviation over mean of the envelope inside the burst: about
    /// 0.52 for OFDM or noise, near 0 for a constant envelope.
    pub env_cv: f32,
    /// RMS deviation of the instantaneous frequency, Hz.
    pub freq_dev_hz: f32,
    /// Chirp rate, Hz/s (signed), when the burst is a chirp.
    pub chirp_rate_hz_s: Option<f64>,
    /// Symbol rate from the frequency-transition line, Bd, for FSK bursts.
    pub baud: Option<f64>,
    /// OFDM useful symbol time, µs (1 / subcarrier spacing).
    pub ofdm_symbol_us: Option<f64>,
    /// Height of the cyclic-prefix correlation peak (0..1).
    pub cp_corr: Option<f32>,
    /// 10 % to 90 % turn-on time of the envelope, µs.
    pub rise_us: Option<f32>,
    /// Power change from the first to the last quarter of the burst, dB.
    pub droop_db: f32,
}

/// Longest stretch of a burst that is analysed, s.
const MAX_ANALYSIS_S: f64 = 0.004;
/// Lead-in before the burst kept for the turn-on measurement, s.
pub const PRE_ROLL_S: f64 = 100e-6;
const OVERSAMPLE: f64 = 2.5;

/// Analyse one burst. `iq` holds the capture from sample `iq_start`.
pub fn analyse(burst: &Burst, iq: &[Complex<f32>], iq_start: u64, fs: f64) -> Option<BurstFeatures> {
    let s0 = (burst.t_start_s * fs) as i64 - iq_start as i64;
    let pre = (PRE_ROLL_S * fs) as i64;
    let a = (s0 - pre).max(0) as usize;
    let len = (burst.duration_s.min(MAX_ANALYSIS_S) * fs) as usize;
    let b = ((s0.max(0) as usize) + len + pre as usize).min(iq.len());
    if s0 + (len as i64) <= 0 || b <= a + 64 {
        return None;
    }
    let x = &iq[a..b];
    let lead = (s0 - a as i64).max(0) as usize;

    // Mix to the burst centre and decimate; then once more on the refined
    // centre and width when the box was much wider than the signal.
    let mut centre = burst.center_offset_hz;
    let mut bw = burst.bandwidth_hz.max(fs / 2000.0);
    // Noise density (power per Hz) under the burst, from the segmenter's
    // floor: the box held signal plus noise at `snr` over the noise.
    let snr_box = 10f64.powf(burst.snr_db as f64 / 10.0);
    let noise_hz = 10f64.powf(burst.power_db as f64 / 10.0) / (snr_box + 1.0) / burst.bandwidth_hz.max(1.0);
    let mut pass = 0;
    // Centre the last mixer ran at: the frequency trace is relative to it.
    let mut mixed_at;
    let (y, fs_b, lead_b, bw_fine) = loop {
        let d = ((fs / (OVERSAMPLE * bw)).floor() as usize).clamp(1, 512);
        let fs_b = fs / d as f64;
        let y = downconvert(x, centre, fs, d, bw);
        mixed_at = centre;
        let lead_b = lead / d;
        if y.len() < lead_b + 32 {
            return None;
        }
        let body = &y[lead_b..];
        let n = body.len();
        let (dc, bw_fine) = occupied(&body[n / 10..n - n / 10], fs_b, noise_hz * fs_b).unwrap_or((0.0, bw));
        centre += dc;
        pass += 1;
        if pass >= 3 || (bw_fine > 0.7 * bw && dc.abs() < 0.1 * bw) {
            break (y, fs_b, lead_b, bw_fine);
        }
        bw = bw_fine.max(fs / 2000.0);
    };
    let body = &y[lead_b..];
    let n = body.len();
    let inner = &body[n / 10..n - n / 10];

    // Envelope.
    let mag: Vec<f32> = inner.iter().map(|v| v.norm()).collect();
    let mean = mag.iter().sum::<f32>() / mag.len() as f32;
    let var = mag.iter().map(|m| (m - mean) * (m - mean)).sum::<f32>() / mag.len() as f32;
    let env_cv = if mean > 0.0 { var.sqrt() / mean } else { 0.0 };
    let q = inner.len() / 4;
    let p = |s: &[Complex<f32>]| s.iter().map(|v| v.norm_sqr()).sum::<f32>() / s.len().max(1) as f32;
    let droop_db = 10.0 * (p(&inner[inner.len() - q.max(1)..]) / p(&inner[..q.max(1)]).max(1e-30)).max(1e-30).log10();

    // Instantaneous frequency.
    let fd: Vec<f32> = inner
        .windows(2)
        .map(|w| (w[1] * w[0].conj()).arg() * (fs_b / (2.0 * std::f64::consts::PI)) as f32)
        .collect();
    let fmean = fd.iter().sum::<f32>() / fd.len().max(1) as f32;
    let freq_dev_hz = (fd.iter().map(|f| (f - fmean) * (f - fmean)).sum::<f32>() / fd.len().max(1) as f32).sqrt();

    // Noise inside the analysis filter (1.5 x bandwidth) adds 1/(2 SNR)
    // to the squared envelope spread; take it off before the test.
    //
    // A constant-envelope signal in noise has a Rician envelope, whose
    // spread grows towards the Rayleigh value (0.523) as the SNR falls; a
    // Gaussian-like signal (OFDM) sits at 0.523 whatever the SNR. The test
    // sits 30 % of the way up from the Rician value, and is undecided once
    // the two are too close.
    let snr_f = ((10f64.powf(burst.snr_db as f64 / 10.0)) * burst.bandwidth_hz / (1.5 * bw_fine).max(burst.bandwidth_hz))
        .max(0.05);
    const RAYLEIGH_CV2: f64 = 0.2732;
    let rician_cv2 = 1.0 / (2.0 * snr_f + 1.0 / RAYLEIGH_CV2 - 2.2 * snr_f / (1.0 + snr_f));
    let cv2 = (env_cv as f64) * (env_cv as f64);
    let decided = RAYLEIGH_CV2 - rician_cv2 > 0.06;
    let constant = decided && cv2 < rician_cv2 + 0.3 * (RAYLEIGH_CV2 - rician_cv2);
    let snr_lin = snr_f as f32;
    let (ofdm_symbol_us, cp_corr) = if !constant && bw_fine > 1.0e6 {
        match cp_peak(inner, fs_b, bw_fine, snr_lin) {
            Some((t, c)) => (Some(t * 1e6), Some(c)),
            None => (None, None),
        }
    } else {
        (None, None)
    };
    // Undecided envelope: a chirp line may still say so, unless the cyclic
    // prefix already did.
    let chirp = if constant || (!decided && ofdm_symbol_us.is_none()) { chirp_rate(inner, fs_b, bw_fine) } else { None };
    let constant = constant || chirp.is_some();
    let modulation = if chirp.is_some() {
        Modulation::Chirp
    } else if constant {
        Modulation::Fsk
    } else if ofdm_symbol_us.is_some() {
        Modulation::Ofdm
    } else {
        Modulation::Other
    };
    let baud = if modulation == Modulation::Fsk { symbol_rate(&fd, fs_b, bw_fine) } else { None };
    let rise_us = if constant && lead_b >= 4 { rise_time(&y, lead_b, mean, fs_b) } else { None };

    // A constant-envelope burst's centre is its mean frequency, which is
    // far finer than the band edges.
    let centre = if constant && chirp.is_none() { mixed_at + fmean as f64 } else { centre };
    Some(BurstFeatures {
        t_start_s: burst.t_start_s,
        duration_s: burst.duration_s,
        center_offset_hz: centre,
        bandwidth_hz: bw_fine,
        power_db: burst.power_db,
        snr_db: burst.snr_db,
        truncated: burst.truncated,
        modulation,
        env_cv,
        freq_dev_hz,
        chirp_rate_hz_s: chirp,
        baud,
        ofdm_symbol_us,
        cp_corr,
        rise_us,
        droop_db,
    })
}

fn downconvert(x: &[Complex<f32>], f_hz: f64, fs: f64, d: usize, bw: f64) -> Vec<Complex<f32>> {
    let step = -2.0 * std::f64::consts::PI * f_hz / fs;
    // Phase kept in f64 and wrapped: bursts are short, but 100 MS/s is not.
    let mut ph = 0f64;
    let mixed: Vec<Complex<f32>> = x
        .iter()
        .map(|&v| {
            let (s, c) = ph.sin_cos();
            ph += step;
            if ph > std::f64::consts::PI {
                ph -= 2.0 * std::f64::consts::PI;
            } else if ph < -std::f64::consts::PI {
                ph += 2.0 * std::f64::consts::PI;
            }
            v * Complex::new(c as f32, s as f32)
        })
        .collect();
    if d == 1 {
        return mixed;
    }
    // Pass 0.75 x bandwidth each side: room for the coarse centre's error.
    let cutoff = (0.75 * bw / fs).min(0.45);
    let ntaps = (6 * d + 1).min(1537) | 1;
    let mut fir = Fir::with_decimation(lowpass_taps(cutoff, ntaps), d);
    let mut out = Vec::with_capacity(mixed.len() / d + 1);
    fir.process(&mixed, &mut out);
    // Drop the filter's group delay so index 0 lines up with the input.
    let delay = (ntaps / 2) / d;
    if out.len() > delay {
        out.drain(..delay);
    }
    out
}

/// Centre (relative to 0) and width of the occupied band, from an averaged
/// periodogram: the band holding 98 % of the power above the noise floor.
///
/// `noise_var` is the noise power per sample at this rate. The floor taken
/// off each bin is that noise plus two standard deviations of its estimate,
/// so that at low SNR the noise in the analysis filter's skirts is not
/// counted as signal.
fn occupied(y: &[Complex<f32>], fs_b: f64, noise_var: f64) -> Option<(f64, f64)> {
    let nfft = 256usize;
    if y.len() < nfft {
        return None;
    }
    let fft = FftPlanner::<f32>::new().plan_fft_forward(nfft);
    let mut psd = vec![0f32; nfft];
    let mut buf = vec![Complex::new(0.0, 0.0); nfft];
    let mut frames = 0;
    for c in y.chunks_exact(nfft).take(256) {
        for (i, (b, &v)) in buf.iter_mut().zip(c).enumerate() {
            let w = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / nfft as f32).cos();
            *b = v * w;
        }
        fft.process(&mut buf);
        for (i, b) in buf.iter().enumerate() {
            psd[(i + nfft / 2) % nfft] += b.norm_sqr();
        }
        frames += 1;
    }
    if frames == 0 {
        return None;
    }
    // The band that holds 98 % of the power above the noise floor: this
    // does not depend on how peaky the spectrum is (FSK tones, preambles).
    let mut sorted = psd.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    // Hann window: sum of w² is 3/8 of the length.
    let expected = (frames as f64 * noise_var * 0.375 * nfft as f64 * (1.0 + 2.0 / (frames as f64).sqrt())) as f32;
    let floor = sorted[nfft / 8].max(expected);
    let clean: Vec<f64> = psd.iter().map(|&v| (v - floor).max(0.0) as f64).collect();
    let total: f64 = clean.iter().sum();
    if total <= 0.0 {
        return None;
    }
    let mut acc = 0.0;
    let mut lo = 0;
    for (i, v) in clean.iter().enumerate() {
        acc += v;
        if acc >= 0.01 * total {
            lo = i;
            break;
        }
    }
    acc = 0.0;
    let mut hi = nfft - 1;
    for (i, v) in clean.iter().enumerate().rev() {
        acc += v;
        if acc >= 0.01 * total {
            hi = i;
            break;
        }
    }
    if hi < lo {
        return None;
    }
    let binw = fs_b / nfft as f64;
    let width = (hi - lo + 1) as f64 * binw;
    // Bin `nfft / 2` is DC after the shift.
    let centre = ((lo + hi) as f64 / 2.0 - nfft as f64 / 2.0) * binw;
    Some((centre, width))
}

/// Chirp rate (Hz/s) of a burst made of linear chirps (LoRa: every symbol
/// sweeps at BW²/2^SF).
///
/// The product of a chirp with a delayed copy of itself is a tone whose
/// frequency is the chirp rate times the delay. Cyclic shifts and symbol
/// boundaries only jump that tone's phase, so an averaged spectrum of the
/// product shows one line; FSK puts its energy at zero instead.
fn chirp_rate(y: &[Complex<f32>], fs_b: f64, bw: f64) -> Option<f64> {
    const LAG: usize = 16;
    const NFFT: usize = 1024;
    if y.len() < LAG + 2 * NFFT {
        return None;
    }
    let z: Vec<Complex<f32>> = y.windows(LAG + 1).map(|w| w[LAG] * w[0].conj()).collect();
    let fft = FftPlanner::<f32>::new().plan_fft_forward(NFFT);
    let mut psd = vec![0f32; NFFT];
    let mut buf = vec![Complex::new(0.0, 0.0); NFFT];
    for c in z.chunks_exact(NFFT).take(64) {
        for (i, (b, &v)) in buf.iter_mut().zip(c).enumerate() {
            let w = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / NFFT as f32).cos();
            *b = v * w;
        }
        fft.process(&mut buf);
        for (p, b) in psd.iter_mut().zip(&buf) {
            *p += b.norm_sqr();
        }
    }
    // Tone frequency f = rate * LAG / fs_b (cycles/s), bin = f / fs_b * NFFT.
    let bin_of = |rate: f64| rate * LAG as f64 / (fs_b * fs_b) * NFFT as f64;
    // SF 5..10 at this bandwidth.
    let lo = bin_of(bw * bw / 1500.0).floor().max(2.0) as usize;
    let hi = (bin_of(bw * bw / 20.0).ceil() as usize).min(NFFT / 2 - 1);
    if hi <= lo {
        return None;
    }
    let mut best = (0usize, 0f32);
    for k in (lo..=hi).chain(NFFT - hi..=NFFT - lo) {
        if psd[k] > best.1 {
            best = (k, psd[k]);
        }
    }
    let mut sorted = psd.clone();
    let mid = NFFT / 2;
    sorted.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    // The line must stand out of the product's own floor and beat the
    // zero-frequency term an FSK burst would put there.
    let dc = psd[0].max(psd[1]).max(psd[NFFT - 1]);
    if best.1 < 30.0 * sorted[mid] || best.1 < 0.5 * dc {
        return None;
    }
    // The line is one symbol wide, so take the centroid of its top half
    // rather than the strongest bin.
    let k = best.0 as isize;
    let at = |i: isize| psd[i.rem_euclid(NFFT as isize) as usize];
    let (mut lo_k, mut hi_k) = (k, k);
    while k - lo_k < 32 && at(lo_k - 1) > 0.5 * best.1 {
        lo_k -= 1;
    }
    while hi_k - k < 32 && at(hi_k + 1) > 0.5 * best.1 {
        hi_k += 1;
    }
    let (mut num, mut den) = (0f64, 0f64);
    for i in lo_k..=hi_k {
        num += i as f64 * at(i) as f64;
        den += at(i) as f64;
    }
    let centre = num / den;
    let signed = if centre > (NFFT / 2) as f64 { centre - NFFT as f64 } else { centre };
    Some(signed / NFFT as f64 * fs_b * fs_b / LAG as f64)
}

/// Symbol rate of an FSK burst: frequency transitions put a spectral line
/// at the symbol rate in |d(fd)/dt|.
///
/// The line also shows at multiples of the symbol rate, and data patterns
/// put lines below it, so the search stays between 0.2 and 1.25 times the
/// occupied bandwidth.
fn symbol_rate(fd: &[f32], fs_b: f64, bw: f64) -> Option<f64> {
    let n = fd.len().min(8192);
    if n < 512 {
        return None;
    }
    let nfft = n.next_power_of_two();
    let mut buf: Vec<Complex<f32>> = fd[..n].windows(2).map(|w| Complex::new((w[1] - w[0]).abs(), 0.0)).collect();
    let mean = buf.iter().map(|c| c.re).sum::<f32>() / buf.len() as f32;
    let m = buf.len();
    for (i, b) in buf.iter_mut().enumerate() {
        let w = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / m as f32).cos();
        b.re = (b.re - mean) * w;
    }
    buf.resize(nfft, Complex::new(0.0, 0.0));
    FftPlanner::<f32>::new().plan_fft_forward(nfft).process(&mut buf);
    let mag: Vec<f32> = buf[..nfft / 2].iter().map(|c| c.norm_sqr()).collect();
    let bin = fs_b / nfft as f64;
    let lo = ((0.2 * bw / bin) as usize).max(nfft / 25);
    let hi = ((1.25 * bw / bin) as usize).min(mag.len() - 1);
    if hi <= lo + 2 {
        return None;
    }
    let (pk, &pv) = mag[lo..hi].iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?;
    let pk = pk + lo;
    let mut sorted = mag[lo..].to_vec();
    let mid = sorted.len() / 2;
    sorted.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    // A flat trace has no transitions: every bin is zero.
    if pv <= 0.0 || pv < 25.0 * sorted[mid] || pk + 1 >= mag.len() || pk == 0 {
        return None;
    }
    // Parabolic refinement of the peak.
    let (a, b, c) = (mag[pk - 1].sqrt(), pv.sqrt(), mag[pk + 1].sqrt());
    let den = a - 2.0 * b + c;
    let frac = if den.abs() > 1e-12 { 0.5 * (a - c) / den } else { 0.0 };
    Some((pk as f64 + frac as f64) * fs_b / nfft as f64)
}

/// Cyclic-prefix correlation: the lag (s) and height of the strongest
/// autocorrelation peak between 2 µs and 150 µs.
fn cp_peak(y: &[Complex<f32>], fs_b: f64, bw: f64, snr: f32) -> Option<(f64, f32)> {
    let n = y.len().min(1 << 17);
    let nfft = (2 * n).next_power_of_two();
    let mut planner = FftPlanner::<f32>::new();
    let mut buf: Vec<Complex<f32>> = y[..n].to_vec();
    buf.resize(nfft, Complex::new(0.0, 0.0));
    planner.plan_fft_forward(nfft).process(&mut buf);
    for b in &mut buf {
        *b = Complex::new(b.norm_sqr(), 0.0);
    }
    planner.plan_fft_inverse(nfft).process(&mut buf);
    let r0 = buf[0].re;
    if r0 <= 0.0 {
        return None;
    }
    // Skip the signal's own correlation width (a few / bandwidth).
    let lmin = ((4.0 / bw).max(2e-6) * fs_b).ceil() as usize;
    let lmax = ((150e-6 * fs_b) as usize).min(n / 3);
    if lmax <= lmin + 8 {
        return None;
    }
    // Unbiased: fewer products at longer lags.
    let r: Vec<f32> = (lmin..lmax).map(|l| buf[l].norm() / r0 * n as f32 / (n - l) as f32).collect();
    let (pk, &pv) = r.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?;
    let mut sorted = r.clone();
    let mid = sorted.len() / 2;
    sorted.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    // Noise adds to the zero-lag power only: scale the peak back to what
    // the signal alone would show, so profiles compare across SNR.
    let pc = pv * (1.0 + 1.0 / snr.max(0.05));
    if pc > 0.04 && pv > 6.0 * sorted[mid] {
        Some(((pk + lmin) as f64 / fs_b, pc))
    } else {
        None
    }
}

/// 10 % to 90 % amplitude rise time around the burst start, µs.
fn rise_time(y: &[Complex<f32>], lead: usize, plateau: f32, fs_b: f64) -> Option<f32> {
    let from = lead.saturating_sub(lead.min(64));
    let to = (lead + 256).min(y.len());
    let env: Vec<f32> = y[from..to].iter().map(|v| v.norm()).collect();
    // First sustained crossing of 90 %, then walk back to 10 %.
    let hi = (0..env.len().saturating_sub(2)).find(|&i| env[i] > 0.9 * plateau && env[i + 1] > 0.8 * plateau)?;
    let mut lo = hi;
    while lo > 0 && env[lo] > 0.1 * plateau {
        lo -= 1;
    }
    if lo == 0 {
        return None;
    }
    let cross = |i: usize, level: f32| {
        let (a, b) = (env[i], env[i + 1]);
        i as f32 + if (b - a).abs() > 1e-12 { ((level - a) / (b - a)).clamp(0.0, 1.0) } else { 0.0 }
    };
    let t10 = cross(lo, 0.1 * plateau);
    let t90 = cross(hi.saturating_sub(1).max(lo), 0.9 * plateau);
    Some(((t90 - t10).max(0.0) as f64 / fs_b * 1e6) as f32)
}
