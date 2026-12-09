//! Synthetic analog video transmitter for loopback tests and the benchmark
//! in `bench/atv`.
//!
//! Builds a PAL or NTSC composite signal from a picture (line and field
//! sync with equalizing and broad pulses, interlace, color burst and
//! quadrature chroma) and frequency-modulates it the way an analog FPV
//! video transmitter does, at any sample rate, with a carrier offset,
//! either sync polarity and white noise.
//!
//! Units: the composite signal has blanking at 0 and peak white at 1; the
//! sync tip is at `-Standard::sync_depth()`. `deviation_hz` is the carrier
//! swing from sync tip to peak white.
//!
//! CNR convention: carrier power over the noise power in the whole sampled
//! band (`sample_rate` wide).

use crate::dsp;
use crate::standard::Standard;
use num_complex::Complex;

/// An RGB picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    /// `width * height * 3` bytes, row-major RGB.
    pub rgb: Vec<u8>,
}

impl Image {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            rgb: vec![0; width * height * 3],
        }
    }

    #[inline]
    pub fn put(&mut self, x: usize, y: usize, c: [u8; 3]) {
        let i = (y * self.width + x) * 3;
        self.rgb[i..i + 3].copy_from_slice(&c);
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> [u8; 3] {
        let i = (y * self.width + x) * 3;
        [self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]]
    }

    /// Luma (BT.601 weights), 0..1.
    pub fn luma(&self) -> Vec<f32> {
        self.rgb
            .chunks_exact(3)
            .map(|p| (0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32) / 255.0)
            .collect()
    }
}

/// A test card sized for `standard`: 75 % color bars, a gray ramp, a row of
/// frequency gratings and a row of blocks, with a white diagonal and a
/// border so that geometry and sync errors show.
pub fn test_pattern(standard: Standard) -> Image {
    let (w, h) = standard.picture_size();
    let mut img = Image::new(w, h);
    let bars: [[u8; 3]; 8] = [
        [191, 191, 191],
        [191, 191, 0],
        [0, 191, 191],
        [0, 191, 0],
        [191, 0, 191],
        [191, 0, 0],
        [0, 0, 191],
        [16, 16, 16],
    ];
    for y in 0..h {
        for x in 0..w {
            let fy = y as f64 / h as f64;
            let fx = x as f64 / w as f64;
            let c = if fy < 0.5 {
                bars[(fx * 8.0) as usize % 8]
            } else if fy < 0.65 {
                let v = (fx * 255.0) as u8;
                [v, v, v]
            } else if fy < 0.8 {
                // Gratings: 0.5, 1, 2 and 3 MHz worth of cycles per line.
                let band = (fx * 4.0) as usize % 4;
                let cycles = [26.0, 52.0, 104.0, 156.0][band];
                let v = (127.5 + 100.0 * (2.0 * std::f64::consts::PI * cycles * fx).sin()) as u8;
                [v, v, v]
            } else {
                let bx = (fx * 12.0) as usize;
                let by = ((fy - 0.8) * 20.0) as usize;
                if (bx + by) % 2 == 0 {
                    [230, 230, 230]
                } else {
                    [40, 60, 120]
                }
            };
            img.put(x, y, c);
        }
    }
    // Diagonal and border.
    for y in 0..h {
        let x = y * w / h;
        for dx in 0..3 {
            if x + dx < w {
                img.put(x + dx, y, [255, 255, 255]);
            }
        }
    }
    for x in 0..w {
        for t in 0..4 {
            img.put(x, t, [255, 255, 255]);
            img.put(x, h - 1 - t, [255, 255, 255]);
        }
    }
    for y in 0..h {
        for t in 0..4 {
            img.put(t, y, [255, 255, 255]);
            img.put(w - 1 - t, y, [255, 255, 255]);
        }
    }
    img
}

/// Simulation settings.
#[derive(Debug, Clone)]
pub struct SimConfig {
    pub standard: Standard,
    /// Output IQ sample rate, Hz.
    pub sample_rate: f64,
    pub duration_s: f64,
    /// Send burst and chroma.
    pub color: bool,
    /// Two interlaced fields per frame; otherwise one repeated field of
    /// 312 (PAL) or 262 (NTSC) lines, as many small cameras and OSDs send.
    pub interlaced: bool,
    /// Carrier swing from sync tip to peak white, Hz.
    pub deviation_hz: f64,
    /// Carrier offset of the blanking level from the capture center, Hz.
    pub carrier_offset_hz: f64,
    /// Sync tip at the higher frequency.
    pub invert: bool,
    /// Carrier-to-noise ratio in the sampled band, dB; `None` = no noise.
    pub cnr_db: Option<f64>,
    pub amplitude: f32,
    /// Line rate error of the camera, parts per million.
    pub line_rate_ppm: f64,
    /// Time of the first sample within the frame, s (so that a capture does
    /// not have to start at line 1).
    pub start_s: f64,
    pub seed: u64,
}

impl SimConfig {
    pub fn new(standard: Standard, sample_rate: f64) -> Self {
        Self {
            standard,
            sample_rate,
            duration_s: 0.2,
            color: true,
            interlaced: true,
            deviation_hz: 4.0e6,
            carrier_offset_hz: 0.0,
            invert: false,
            cnr_db: None,
            amplitude: 0.5,
            line_rate_ppm: 0.0,
            start_s: 0.0123,
            seed: 1,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Pulse {
    Normal,
    Equalizing,
    Broad,
}

/// Sync pulse type of half-line `h` of a field-sync group that starts with
/// the pre-equalizing pulses at half-line `start`.
fn vertical_pulse(h: i64, start: i64, n: i64) -> Option<Pulse> {
    let d = h - start;
    if (0..n).contains(&d) || (2 * n..3 * n).contains(&d) {
        Some(Pulse::Equalizing)
    } else if (n..2 * n).contains(&d) {
        Some(Pulse::Broad)
    } else {
        None
    }
}

/// The composite baseband signal at `rate` Hz (not band-limited).
pub fn composite(cfg: &SimConfig, image: &Image, rate: f64, samples: usize) -> Vec<f32> {
    let std = cfg.standard;
    let h_s = std.line_s() / (1.0 + cfg.line_rate_ppm * 1e-6);
    let half = h_s / 2.0;
    let n = std.broad_pulses() as i64;
    let (frame_halves, field2_broad): (i64, Option<i64>) = if cfg.interlaced {
        let f = std.frame_lines() as i64 * 2;
        (f, Some(std.first_broad_half_line() as i64 + f / 2))
    } else {
        ((std.frame_lines() as i64 / 2) * 2, None)
    };
    let broad1 = std.first_broad_half_line() as i64;
    let (w, hgt) = (image.width, image.height);
    let rows_per_field = (hgt / 2) as i64;
    let first1 = broad1 / 2 + std.picture_offset_lines(false);
    let first2 = field2_broad.map(|b| (b - 1) / 2 + std.picture_offset_lines(true));
    let fsc = std.subcarrier_hz();
    let depth = std.sync_depth() as f32;
    let burst_a = std.burst_amplitude() as f32;
    let two_pi = 2.0 * std::f64::consts::PI;

    let pulse_at = |h: i64| -> Pulse {
        // Groups start `n` half-lines before their first broad pulse; the
        // first field's group may wrap around the frame start.
        let mut p = vertical_pulse(h, broad1 - n, n).or_else(|| vertical_pulse(h - frame_halves, broad1 - n, n));
        if let Some(b2) = field2_broad {
            p = p.or_else(|| vertical_pulse(h, b2 - n, n));
        }
        p.unwrap_or(Pulse::Normal)
    };

    let mut out = Vec::with_capacity(samples);
    for i in 0..samples {
        let t = cfg.start_s + i as f64 / rate;
        let abs_half = (t / half).floor() as i64;
        let tt = t - abs_half as f64 * half;
        let hh = abs_half.rem_euclid(frame_halves);
        let line = hh / 2;
        let abs_line = (t / h_s).floor() as i64;
        let tl = t - abs_line as f64 * h_s;
        let pulse = pulse_at(hh);
        let line_vertical = pulse_at(line * 2) != Pulse::Normal || pulse_at(line * 2 + 1) != Pulse::Normal;

        let mut v = 0.0f32;
        match pulse {
            Pulse::Broad => {
                if tt < std.broad_pulse_s() {
                    v = -depth;
                }
            }
            Pulse::Equalizing => {
                if tt < std.eq_pulse_s() {
                    v = -depth;
                }
            }
            Pulse::Normal => {
                if hh % 2 == 0 && tt < std.hsync_s() {
                    v = -depth;
                }
            }
        }
        if !line_vertical {
            // PAL V switch: alternates every line.
            let sw: f32 = if std == Standard::Pal && abs_line.rem_euclid(2) == 1 { -1.0 } else { 1.0 };
            let ph = two_pi * (fsc * t).fract();
            let (sn, cs) = (ph.sin() as f32, ph.cos() as f32);
            if cfg.color && tl >= std.burst_start_s() && tl < std.burst_start_s() + std.burst_len_s() {
                v += match std {
                    Standard::Ntsc => -burst_a * sn,
                    Standard::Pal => burst_a * std::f32::consts::FRAC_1_SQRT_2 * (-sn + sw * cs),
                };
            }
            let row = if (first1..first1 + rows_per_field).contains(&line) {
                Some(2 * (line - first1))
            } else {
                match first2 {
                    Some(f2) if (f2..f2 + rows_per_field).contains(&line) => Some(2 * (line - f2) + 1),
                    _ => None,
                }
            };
            let ta = tl - std.active_start_s();
            if let (Some(row), true) = (row, ta >= 0.0 && ta < std.active_len_s()) {
                let x = ta / std.active_len_s() * w as f64 - 0.5;
                let x0 = x.floor().clamp(0.0, (w - 1) as f64) as usize;
                let x1 = (x0 + 1).min(w - 1);
                let f = (x - x0 as f64).clamp(0.0, 1.0) as f32;
                let a = image.get(x0, row as usize);
                let b = image.get(x1, row as usize);
                let px = |k: usize| (a[k] as f32 + (b[k] as f32 - a[k] as f32) * f) / 255.0;
                let (r, g, bl) = (px(0), px(1), px(2));
                let y = 0.299 * r + 0.587 * g + 0.114 * bl;
                v += y;
                if cfg.color {
                    let u = 0.492 * (bl - y);
                    let vv = 0.877 * (r - y);
                    v += u * sn + sw * vv * cs;
                }
            }
        }
        out.push(v);
    }
    out
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    fn gauss(&mut self) -> (f64, f64) {
        let r = (-2.0 * self.next().ln()).sqrt();
        let a = 2.0 * std::f64::consts::PI * self.next();
        (r * a.cos(), r * a.sin())
    }
}

/// Add complex white noise for the given carrier-to-noise ratio.
pub fn add_noise(iq: &mut [Complex<f32>], amplitude: f32, cnr_db: f64, seed: u64) {
    let sigma = amplitude as f64 / (2.0 * 10f64.powf(cnr_db / 10.0)).sqrt();
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    for s in iq.iter_mut() {
        let (a, b) = rng.gauss();
        s.re += (a * sigma) as f32;
        s.im += (b * sigma) as f32;
    }
}

/// Generate the IQ a receiver tuned to the transmitter would capture.
///
/// The transmitter runs at a multiple of the output rate (at least
/// 40 MS/s) and the result is low-pass filtered and decimated, so a narrow
/// capture loses the outer FM sidebands as a real one does.
pub fn simulate(cfg: &SimConfig, image: &Image) -> Vec<Complex<f32>> {
    let fs = cfg.sample_rate;
    let os = (40.0e6 / fs).ceil().max(1.0) as usize;
    let rate = fs * os as f64;
    let n_out = (cfg.duration_s * fs) as usize;
    // Extra samples cover the filters' settling.
    let guard = 256 * os;
    let n = n_out * os + 2 * guard;
    let mut shifted = cfg.clone();
    shifted.start_s = cfg.start_s - guard as f64 / rate;
    let comp = composite(&shifted, image, rate, n);

    // Band-limit the video like a camera and transmitter input would.
    let video_bw = 5.5e6f64.min(0.45 * rate);
    let taps = dsp::lowpass(video_bw / rate, dsp::taps_for_transition(1.0e6 / rate));
    let half = taps.len() / 2;
    let mut video = Vec::new();
    dsp::convolve_valid(&comp, &taps, &mut video);

    let k = cfg.deviation_hz / (1.0 + cfg.standard.sync_depth());
    let pol = if cfg.invert { -1.0 } else { 1.0 };
    let mut phase = 0.0f64;
    let two_pi = 2.0 * std::f64::consts::PI;
    let mut tx: Vec<Complex<f32>> = Vec::with_capacity(video.len());
    for v in &video {
        phase += two_pi * (cfg.carrier_offset_hz + pol * k * *v as f64) / rate;
        if phase > std::f64::consts::PI {
            phase -= two_pi;
        } else if phase < -std::f64::consts::PI {
            phase += two_pi;
        }
        tx.push(Complex::new(
            cfg.amplitude * phase.cos() as f32,
            cfg.amplitude * phase.sin() as f32,
        ));
    }

    let mut out: Vec<Complex<f32>> = if os == 1 {
        tx[guard - half..guard - half + n_out].to_vec()
    } else {
        // Receiver anti-alias filter, then decimate.
        let rx = dsp::lowpass(0.45 / os as f64, dsp::taps_for_transition(0.08 / os as f64));
        let rh = rx.len() / 2;
        let start = guard - half;
        (0..n_out)
            .map(|j| {
                let c = start + j * os;
                let mut acc = Complex::new(0.0f32, 0.0);
                for (i, t) in rx.iter().enumerate() {
                    acc += tx[c + i - rh] * *t;
                }
                acc
            })
            .collect()
    };
    if let Some(cnr) = cfg.cnr_db {
        add_noise(&mut out, cfg.amplitude, cnr, cfg.seed);
    }
    out
}

/// Peak signal-to-noise ratio between two luma planes (0..1), dB.
pub fn psnr(a: &[f32], b: &[f32]) -> f64 {
    assert_eq!(a.len(), b.len());
    let mse: f64 = a.iter().zip(b).map(|(x, y)| ((x - y) as f64).powi(2)).sum::<f64>() / a.len().max(1) as f64;
    if mse <= 0.0 {
        99.0
    } else {
        -10.0 * mse.log10()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composite_has_one_sync_per_line_and_broad_pulses() {
        for std in Standard::ALL {
            // A rate that puts no pulse edge exactly on a sample.
            let rate = 27.3e6;
            let mut cfg = SimConfig::new(std, rate);
            cfg.start_s = 0.0;
            cfg.color = false;
            let frame = (std.frame_lines() as f64 * std.line_s() * rate) as usize;
            let c = composite(&cfg, &test_pattern(std), rate, frame);
            let depth = std.sync_depth() as f32;
            let low = c.iter().filter(|v| **v < -0.5 * depth).count() as f64 / rate;
            // Normal lines carry 4.7 µs of sync; each field's vertical group
            // replaces 1.5 n lines with n broad and 2n equalizing pulses.
            let n = std.broad_pulses() as f64;
            let normal_lines = std.frame_lines() as f64 - 3.0 * n;
            let want = normal_lines * std.hsync_s() + 2.0 * n * std.broad_pulse_s() + 4.0 * n * std.eq_pulse_s();
            assert!((low - want).abs() < 30e-6, "{std}: {low} vs {want}");
            assert!(c.iter().cloned().fold(0.0f32, f32::max) <= 1.0 + 1e-3);
        }
    }

    #[test]
    fn simulate_has_constant_envelope_without_noise() {
        let cfg = SimConfig {
            duration_s: 0.002,
            ..SimConfig::new(Standard::Pal, 20.0e6)
        };
        let iq = simulate(&cfg, &test_pattern(Standard::Pal));
        assert_eq!(iq.len(), 40_000);
        let mean: f32 = iq.iter().map(|s| s.norm()).sum::<f32>() / iq.len() as f32;
        assert!((mean - 0.5).abs() < 0.05, "{mean}");
    }
}
