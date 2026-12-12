//! pi/4-DQPSK modulator for tests and examples. This is our own
//! transmitter model (root raised cosine pulses); a loopback through it
//! shows the demodulator and the coding agree with each other, not that
//! they match a real radio.

use num_complex::Complex;
use std::f32::consts::PI;

/// Phase step for a bit pair. The first bit is the sign (1 = negative
/// rotation), the second selects the large step.
pub fn phase_step(b0: u8, b1: u8) -> f32 {
    let mag = if b1 == 1 { 3.0 * PI / 4.0 } else { PI / 4.0 };
    if b0 == 1 {
        -mag
    } else {
        mag
    }
}

/// Root raised cosine taps, `sps` samples per symbol, `span` symbols each
/// side, unit energy.
pub fn rrc_taps(sps: usize, span: usize, beta: f32) -> Vec<f32> {
    let n = 2 * span * sps + 1;
    let mut taps: Vec<f32> = (0..n)
        .map(|i| {
            let t = (i as f32 - (span * sps) as f32) / sps as f32;
            if t.abs() < 1e-6 {
                1.0 - beta + 4.0 * beta / PI
            } else if (t.abs() - 1.0 / (4.0 * beta)).abs() < 1e-4 {
                beta / 2f32.sqrt()
                    * ((1.0 + 2.0 / PI) * (PI / (4.0 * beta)).sin()
                        + (1.0 - 2.0 / PI) * (PI / (4.0 * beta)).cos())
            } else {
                ((PI * t * (1.0 - beta)).sin() + 4.0 * beta * t * (PI * t * (1.0 + beta)).cos())
                    / (PI * t * (1.0 - (4.0 * beta * t).powi(2)))
            }
        })
        .collect();
    let energy: f32 = taps.iter().map(|t| t * t).sum();
    for t in &mut taps {
        *t /= energy.sqrt();
    }
    taps
}

/// Modulates burst bits (two per symbol) to IQ. `sample_rate` must be a
/// whole multiple of `symbol_rate`. A few lead-in symbols give the first
/// unique word symbol its phase reference.
pub fn modulate_iq(
    bits: &[u8],
    symbol_rate: f64,
    sample_rate: f64,
    freq_offset_hz: f64,
    amplitude: f32,
) -> Vec<Complex<f32>> {
    let sps = (sample_rate / symbol_rate).round() as usize;
    let span = 6;
    let taps = rrc_taps(sps, span, crate::demod::ROLLOFF);
    let mut phase = 0f32;
    // Lead-in: alternating small steps, then the burst, then two tail
    // symbols so the last data symbol has its full pulse.
    let mut points = Vec::new();
    for i in 0..8 {
        phase += if i % 2 == 0 { PI / 4.0 } else { -PI / 4.0 };
        points.push(Complex::from_polar(1.0, phase));
    }
    for pair in bits.chunks_exact(2) {
        phase += phase_step(pair[0], pair[1]);
        points.push(Complex::from_polar(1.0, phase));
    }
    for _ in 0..2 {
        phase += PI / 4.0;
        points.push(Complex::from_polar(1.0, phase));
    }
    let n = (points.len() + 2 * span) * sps;
    let mut out = vec![Complex::new(0f32, 0f32); n];
    for (k, p) in points.iter().enumerate() {
        for (j, &t) in taps.iter().enumerate() {
            out[k * sps + j] += p * t;
        }
    }
    // Peak of the pulse is taps[span*sps]; scale so a symbol point is
    // about `amplitude`.
    let scale = amplitude / taps[span * sps] / 1.3;
    let w = 2.0 * std::f64::consts::PI * freq_offset_hz / sample_rate;
    for (i, s) in out.iter_mut().enumerate() {
        let rot = Complex::from_polar(1.0, ((w * i as f64) % std::f64::consts::TAU) as f32);
        *s = *s * scale * rot;
    }
    out
}
