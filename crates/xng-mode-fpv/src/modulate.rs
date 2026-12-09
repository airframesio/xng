//! Synthetic 5.8 GHz scenes for tests and the benchmark: analog FM video
//! transmitters (PAL or NTSC composite with sync, blanking, colour burst and
//! a moving test picture, optional 6.5 MHz sound subcarrier), and the things
//! a detector must not mistake for them: bursty and continuous OFDM-like
//! carriers, bare carriers and noise.
//!
//! The composite waveform follows the published line structure (ITU-R
//! BT.470/BT.1700: 64 µs lines with 4.7 µs sync for 625-line systems,
//! 63.556 µs for 525-line; 2.5- or 3-line field sync with equalizing
//! pulses). It is a detector target, not a broadcast-grade encoder: there is
//! no pre-emphasis and the chroma is a burst plus a little subcarrier.

use crate::video::Standard;
use num_complex::Complex;

/// Deterministic generator (xorshift), so tests and benchmark files repeat.
#[derive(Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Uniform in (0, 1].
    pub fn uniform(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64 + 1.0) / (1u64 << 53) as f64
    }

    /// Complex Gaussian with unit power.
    pub fn cgauss(&mut self) -> Complex<f32> {
        let r = (-self.uniform().ln()).sqrt();
        let a = 2.0 * std::f64::consts::PI * self.uniform();
        Complex::new((r * a.cos()) as f32, (r * a.sin()) as f32)
    }
}

/// One analog video transmitter.
#[derive(Debug, Clone)]
pub struct Vtx {
    /// Carrier offset from the capture centre, Hz.
    pub offset_hz: f64,
    /// Carrier power over the noise in [`REF_BW_HZ`], dB.
    pub cnr_db: f64,
    pub standard: Standard,
    /// Frequency swing for sync tip to peak white, Hz.
    pub deviation_hz: f64,
    /// FM sound subcarrier (6.0 or 6.5 MHz), if any.
    pub audio_subcarrier_hz: Option<f64>,
    /// On-air window, seconds from the start of the scene.
    pub on_s: f64,
    pub off_s: f64,
    /// Line-rate error of the camera, parts per million.
    pub line_ppm: f64,
    /// 0 = test picture, 1 = snow (a camera in the dark at full gain).
    pub picture_noise: f64,
}

impl Default for Vtx {
    fn default() -> Self {
        Self {
            offset_hz: 0.0,
            cnr_db: 20.0,
            standard: Standard::Pal,
            deviation_hz: 4.0e6,
            audio_subcarrier_hz: None,
            on_s: 0.0,
            off_s: f64::MAX,
            line_ppm: 0.0,
            picture_noise: 0.1,
        }
    }
}

/// A carrier that is not analog video.
#[derive(Debug, Clone)]
pub struct Interferer {
    pub offset_hz: f64,
    pub cnr_db: f64,
    pub kind: InterfererKind,
}

#[derive(Debug, Clone)]
pub enum InterfererKind {
    /// Noise-like flat carrier `bandwidth_hz` wide (OFDM as a detector sees
    /// it), on for `burst_s` out of every `period_s` (`burst_s >= period_s`
    /// is continuous, like a digital video downlink).
    Ofdm { bandwidth_hz: f64, burst_s: f64, period_s: f64 },
    /// Unmodulated carrier (a VTX with no camera, or a spur).
    Carrier,
    /// Constant-envelope frequency hopper: `dwell_s` on each of `hops`
    /// frequencies across `span_hz` (a control link).
    Hopper { span_hz: f64, hops: usize, dwell_s: f64 },
}

/// Bandwidth the carrier-to-noise ratios refer to.
pub const REF_BW_HZ: f64 = 10.0e6;

#[derive(Debug, Clone)]
pub struct Scene {
    pub sample_rate: f64,
    pub duration_s: f64,
    pub vtx: Vec<Vtx>,
    pub interferers: Vec<Interferer>,
    pub seed: u64,
}

impl Default for Scene {
    fn default() -> Self {
        Self { sample_rate: 20e6, duration_s: 0.2, vtx: Vec::new(), interferers: Vec::new(), seed: 1 }
    }
}

/// Composite video level at time `t`: 0 = sync tip, 0.3 = blanking,
/// 1.0 = peak white.
struct Composite {
    line_s: f64,
    lines: usize,
    burst_hz: f64,
    vsync_lines: f64,
    noise: f64,
    rng: Rng,
    /// Picture noise is held for one 0.15 µs pixel.
    held: (i64, f64),
}

impl Composite {
    fn new(standard: Standard, line_ppm: f64, noise: f64, seed: u64) -> Self {
        let (lines, burst_hz, vsync_lines) = match standard {
            Standard::Pal => (625, 4_433_618.75, 2.5),
            Standard::Ntsc => (525, 3_579_545.0, 3.0),
        };
        Self {
            line_s: standard.line_s() * (1.0 + line_ppm * 1e-6),
            lines,
            burst_hz,
            vsync_lines,
            noise,
            rng: Rng::new(seed ^ 0x5eed),
            held: (-1, 0.0),
        }
    }

    fn level(&mut self, t: f64) -> f64 {
        const SYNC: f64 = 0.0;
        const BLANK: f64 = 0.3;
        let field_s = self.line_s * self.lines as f64 / 2.0;
        let tf = t % field_s;
        let line = tf / self.line_s;
        let half = self.line_s / 2.0;
        let th = tf % half;
        // Field sync: equalizing pulses, broad pulses, equalizing pulses,
        // all at twice line rate.
        if line < self.vsync_lines {
            return if th < 2.35e-6 { SYNC } else { BLANK };
        }
        if line < 2.0 * self.vsync_lines {
            return if th < half - 4.7e-6 { SYNC } else { BLANK };
        }
        if line < 3.0 * self.vsync_lines {
            return if th < 2.35e-6 { SYNC } else { BLANK };
        }
        let tl = tf % self.line_s;
        if tl < 4.7e-6 {
            return SYNC;
        }
        // Blank lines after field sync.
        if line < 3.0 * self.vsync_lines + 14.0 {
            return BLANK;
        }
        // Back porch with colour burst.
        if tl < 10.5e-6 {
            if tl > 5.6e-6 && tl < 5.6e-6 + 10.0 / self.burst_hz {
                return BLANK + 0.15 * (2.0 * std::f64::consts::PI * self.burst_hz * t).sin();
            }
            return BLANK;
        }
        let active = self.line_s - 10.5e-6 - 1.5e-6;
        let x = (tl - 10.5e-6) / active;
        if x >= 1.0 {
            return BLANK; // front porch
        }
        // Picture: eight grey bars over a slow vertical ramp that drifts
        // from field to field, with a little chroma and camera noise.
        let field = (t / field_s).floor();
        let y = (line - 3.0 * self.vsync_lines - 14.0) / (self.lines as f64 / 2.0);
        let bar = 1.0 - (x * 8.0).floor() / 8.0;
        let ramp = ((y + field * 0.01) % 1.0 - 0.5) * 0.25;
        let chroma = 0.08 * (2.0 * std::f64::consts::PI * self.burst_hz * t + bar * 5.0).sin();
        let pix = (t / 0.15e-6) as i64;
        if pix != self.held.0 {
            self.held = (pix, self.rng.uniform() - 0.5);
        }
        let clean = 0.35 + 0.55 * (bar + ramp).clamp(0.0, 1.0) + chroma;
        let v = clean * (1.0 - self.noise) + (0.65 + self.held.1 * 0.7) * self.noise;
        v.clamp(BLANK, 1.0)
    }
}

/// Render the scene: noise of unit power per sample plus every emitter.
pub fn generate(scene: &Scene) -> Vec<Complex<f32>> {
    generate_at(scene, 0.0)
}

/// As [`generate`], for a capture centred `shift_hz` above the scene's own
/// centre (every emitter moves down by that much; those outside the capture
/// are left out). Lets a test hop a simulated radio across a band.
pub fn generate_at(scene: &Scene, shift_hz: f64) -> Vec<Complex<f32>> {
    let fs = scene.sample_rate;
    let n = (scene.duration_s * fs).round() as usize;
    let mut rng = Rng::new(scene.seed);
    let mut out: Vec<Complex<f32>> = (0..n).map(|_| rng.cgauss()).collect();
    // Noise power per sample is 1 in `fs`, so `REF_BW_HZ` holds REF/fs.
    let ref_noise = REF_BW_HZ / fs;
    let two_pi = 2.0 * std::f64::consts::PI;

    for (vi, v) in scene.vtx.iter().enumerate() {
        let off = v.offset_hz - shift_hz;
        if off.abs() > fs * 0.75 {
            continue;
        }
        let amp = (ref_noise * 10f64.powf(v.cnr_db / 10.0)).sqrt() as f32;
        let mut comp = Composite::new(v.standard, v.line_ppm, v.picture_noise, scene.seed + vi as u64);
        let mut ph = rng.uniform() * two_pi;
        let mut aph = 0.0f64;
        // One-pole video low-pass (about 5 MHz), as a camera and VTX input have.
        let alpha = 1.0 - (-two_pi * 5.0e6 / fs).exp();
        let mut lp = 0.3;
        for (i, s) in out.iter_mut().enumerate() {
            let t = i as f64 / fs;
            let mut level = comp.level(t);
            if let Some(sc) = v.audio_subcarrier_hz {
                aph += two_pi * (sc + 25e3 * (two_pi * 1000.0 * t).sin()) / fs;
                level += 0.05 * aph.cos();
            }
            lp += alpha * (level - lp);
            // Rest frequency at mid-grey.
            ph += two_pi * (off + v.deviation_hz * (lp - 0.5)) / fs;
            if ph > two_pi {
                ph -= two_pi;
            }
            if t >= v.on_s && t < v.off_s {
                *s += Complex::new(ph.cos() as f32, ph.sin() as f32) * amp;
            }
        }
    }

    for it in &scene.interferers {
        let off = it.offset_hz - shift_hz;
        if off.abs() > fs * 0.75 {
            continue;
        }
        let amp = (ref_noise * 10f64.powf(it.cnr_db / 10.0)).sqrt() as f32;
        match &it.kind {
            InterfererKind::Carrier => {
                let mut ph = 0.0f64;
                for s in out.iter_mut() {
                    ph += two_pi * off / fs;
                    *s += Complex::new(ph.cos() as f32, ph.sin() as f32) * amp;
                }
            }
            InterfererKind::Hopper { span_hz, hops, dwell_s } => {
                let mut ph = 0.0f64;
                let mut f = off;
                let per = (dwell_s * fs).max(1.0) as usize;
                for (i, s) in out.iter_mut().enumerate() {
                    if i % per == 0 {
                        let k = rng.next_u64() as usize % (*hops).max(1);
                        f = off - span_hz / 2.0 + span_hz * k as f64 / (*hops).max(1) as f64;
                    }
                    ph += two_pi * f / fs;
                    *s += Complex::new(ph.cos() as f32, ph.sin() as f32) * amp;
                }
            }
            InterfererKind::Ofdm { bandwidth_hz, burst_s, period_s } => {
                // Band-limited Gaussian noise: windowed-sinc low-pass of
                // white noise, shifted to the carrier's offset.
                let cutoff = (bandwidth_hz / 2.0 / fs).min(0.49);
                let taps = 129usize;
                let m = (taps - 1) as f64;
                let h: Vec<f32> = (0..taps)
                    .map(|i| {
                        let x = i as f64 - m / 2.0;
                        let s = if x == 0.0 { 2.0 * cutoff } else { (two_pi * cutoff * x).sin() / (std::f64::consts::PI * x) };
                        (s * (0.54 - 0.46 * (two_pi * i as f64 / m).cos())) as f32
                    })
                    .collect();
                let gain = h.iter().map(|v| (*v as f64).powi(2)).sum::<f64>().sqrt() as f32;
                let white: Vec<Complex<f32>> = (0..n + taps).map(|_| rng.cgauss()).collect();
                let mut ph = 0.0f64;
                for (i, s) in out.iter_mut().enumerate() {
                    ph += two_pi * off / fs;
                    let t = i as f64 / fs;
                    if (t % period_s) >= *burst_s {
                        continue;
                    }
                    let mut acc = Complex::new(0.0f32, 0.0);
                    for (k, c) in h.iter().enumerate() {
                        acc += white[i + k] * *c;
                    }
                    *s += acc / gain * Complex::new(ph.cos() as f32, ph.sin() as f32) * amp;
                }
            }
        }
    }
    out
}
