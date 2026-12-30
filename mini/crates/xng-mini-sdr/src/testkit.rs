//! Turns a recording of one channel into what a dongle would deliver: moved to
//! its place in the capture, brought to the capture rate, rounded to 8 bits.

use crate::modes::Iq;
use std::f64::consts::PI;

/// Reads a recording; the extension names the sample format, as in xng's bench.
pub fn read(path: &str) -> std::io::Result<Vec<Iq>> {
    let b = std::fs::read(path)?;
    let i16s = |c: &[u8]| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0;
    let f32s = |c: &[u8]| f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
    Ok(match path.rsplit('.').next().unwrap_or("") {
        "cf32" => b.as_chunks::<8>().0.iter().map(|c| Iq::new(f32s(&c[..4]), f32s(&c[4..]))).collect(),
        "cs8" => b.as_chunks::<2>().0.iter().map(|c| Iq::new(c[0] as i8 as f32 / 128.0, c[1] as i8 as f32 / 128.0)).collect(),
        "cu8" => b.as_chunks::<2>().0.iter().map(|c| Iq::new((c[0] as f32 - 127.5) / 127.5, (c[1] as f32 - 127.5) / 127.5)).collect(),
        _ => b.as_chunks::<4>().0.iter().map(|c| Iq::new(i16s(&c[..2]), i16s(&c[2..]))).collect(),
    })
}

/// Puts a recording of a radio's FM audio back on a carrier, at its own rate.
pub fn read_fm_wav(path: &str, deviation_hz: f64) -> std::io::Result<(Vec<Iq>, f64)> {
    let b = std::fs::read(path)?;
    let u16s = |at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
    let rate = u32::from_le_bytes([b[24], b[25], b[26], b[27]]) as f64;
    let pcm: Vec<f64> = match u16s(34) {
        8 => b[44..].iter().map(|&x| (x as f64 - 128.0) / 128.0).collect(),
        _ => b[44..].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes([c[0], c[1]]) as f64 / 32768.0).collect(),
    };
    let peak = pcm.iter().fold(1e-9f64, |m, x| m.max(x.abs()));
    // Four samples for each, so that the signal fits below half the rate.
    let mut phase = 0.0;
    let mut out = Vec::with_capacity(pcm.len() * 4);
    for w in pcm.windows(2) {
        for k in 0..4 {
            let x = w[0] + (w[1] - w[0]) * k as f64 / 4.0;
            phase = (phase + 2.0 * PI * deviation_hz * x / peak / (4.0 * rate)) % (2.0 * PI);
            out.push(Iq::new(phase.cos() as f32, phase.sin() as f32));
        }
    }
    Ok((out, 4.0 * rate))
}

/// `level` is the peak in ADC steps (127 is full scale); `noise` the added
/// noise per component, also in steps.
pub fn as_dongle(iq: &[Iq], from: f64, to: f64, offset_hz: f64, level: f32, noise: f32) -> Vec<u8> {
    let peak = iq.iter().map(|x| x.re.abs().max(x.im.abs())).fold(1e-9, f32::max);
    let gain = level / peak;
    const HALF: isize = 12;
    const PHASES: usize = 256;
    // Windowed sinc, passing what the recording holds.
    let table: Vec<[f32; 2 * HALF as usize]> = (0..PHASES)
        .map(|p| {
            let frac = p as f64 / PHASES as f64;
            std::array::from_fn(|k| {
                let t = k as f64 - (HALF as f64 - 1.0) - frac;
                let s = if t.abs() < 1e-9 { 1.0 } else { (PI * t).sin() / (PI * t) };
                let w = 0.5 + 0.5 * (PI * t / HALF as f64).cos();
                (s * w) as f32
            })
        })
        .collect();
    let n = (iq.len() as f64 * to / from) as usize;
    let mut out = Vec::with_capacity(2 * n);
    let step = Iq::from_polar(1.0, (2.0 * PI * offset_hz / to) as f32);
    let mut rot = Iq::new(1.0, 0.0);
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    let mut gauss = || {
        let mut sum = 0i32;
        for _ in 0..2 {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            sum += rng.to_le_bytes().iter().map(|&b| b as i32).sum::<i32>();
        }
        // Sixteen bytes: variance 16 * (256^2 - 1) / 12.
        (sum - 2040) as f32 / 295.6
    };
    for i in 0..n {
        let t = i as f64 * from / to;
        let (base, p) = (t.floor() as isize, ((t.fract() * PHASES as f64) as usize).min(PHASES - 1));
        let mut v = Iq::new(0.0, 0.0);
        for (k, w) in table[p].iter().enumerate() {
            if let Some(x) = usize::try_from(base + k as isize - (HALF - 1)).ok().and_then(|j| iq.get(j)) {
                v += x * w;
            }
        }
        v = v * rot * gain;
        rot *= step;
        if i % 1024 == 0 {
            rot = Iq::from_polar(1.0, (2.0 * PI * (offset_hz * i as f64 / to).fract()) as f32) * step;
        }
        for c in [v.re, v.im] {
            out.push((c + noise * gauss() + 127.5).round().clamp(0.0, 255.0) as u8);
        }
    }
    out
}
