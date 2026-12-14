//! Write a 12 kHz 16-bit WAV holding one generated FT8 or FT4 transmission
//! in white noise at a chosen SNR (2500 Hz reference bandwidth).
//!
//! `ft8_synth [--ft4] BITS77 FREQ_HZ DT_S SNR_DB SEED OUT.wav`

use xng_mode_ft8::protocol::{synth, Protocol, SAMPLE_RATE};

fn main() {
    let mut a: Vec<String> = std::env::args().skip(1).collect();
    let protocol = if a.first().map(|s| s == "--ft4").unwrap_or(false) {
        a.remove(0);
        Protocol::Ft4
    } else {
        Protocol::Ft8
    };
    let bits = a[0]
        .bytes()
        .fold(0u128, |v, b| (v << 1) | (b - b'0') as u128);
    let (f0, dt, snr, seed): (f64, f64, f64, u64) = (
        a[1].parse().unwrap(),
        a[2].parse().unwrap(),
        a[3].parse().unwrap(),
        a[4].parse().unwrap(),
    );
    // Noise of unit variance has power density 1/6000 per Hz.
    let sigma = 0.05f32;
    let noise_2500 = (sigma * sigma) as f64 * 2500.0 / (SAMPLE_RATE / 2.0);
    let amp = (2.0 * noise_2500 * 10f64.powf(snr / 10.0)).sqrt() as f32;
    let mut x = synth(protocol, bits, f0, dt, amp);
    let mut s = seed.max(1);
    let mut rnd = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        ((s >> 11) as f64 / (1u64 << 53) as f64) as f32
    };
    for v in &mut x {
        let g = (-2.0 * rnd().max(1e-12).ln()).sqrt() * (std::f32::consts::TAU * rnd()).cos();
        *v += sigma * g;
    }
    let mut out = Vec::with_capacity(44 + x.len() * 2);
    let n = (x.len() * 2) as u32;
    out.extend(b"RIFF");
    out.extend((36 + n).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(12000u32.to_le_bytes());
    out.extend(24000u32.to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(n.to_le_bytes());
    for v in &x {
        out.extend(((v * 32767.0).clamp(-32767.0, 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(&a[5], out).unwrap();
}
