//! Send a real RS92-SGP recording again the way RS92-NGP transmits, and
//! decode it on the 1680 MHz channel.
//!
//! There is no public RS92-NGP recording. RS92-NGP sends the RS92-SGP
//! frame at 1680 MHz with a wider deviation, so this reads the recording's
//! frequency (an FM discriminator, its noise included), widens it by
//! `--scale`, and modulates it again at the 1680 MHz channel rate, off the
//! channel center by `--offset` Hz, with optional added noise (`--snr`, dB
//! over the whole 192 kHz channel).
//!
//! ```text
//! cargo run --release -p xng-mode-sonde --example rs92_ngp_resend -- \
//!     rs92_96k_float.bin [--rate 96000] [--scale 4] [--offset 25000] [--snr 10]
//! ```

use num_complex::Complex;
use std::f64::consts::TAU;
use xng_mode_sonde::{SondeChannelDecoder, SondeFrame, LBAND_RATE};

fn read_cf32(path: &str) -> Vec<Complex<f32>> {
    let raw = std::fs::read(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    raw.chunks_exact(8)
        .map(|c| {
            Complex::new(
                f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
            )
        })
        .collect()
}

fn count(frames: Vec<SondeFrame>, subtype: &str) -> (usize, usize) {
    let mut n = 0;
    let mut ok = 0;
    for f in frames {
        if let SondeFrame::Report(r) = f {
            if r.kind == "rs92" && r.subtype.as_deref() == Some(subtype) {
                n += 1;
                ok += r.crc_ok as usize;
            }
        }
    }
    (n, ok)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().expect("recording path");
    let arg = |name: &str, default: f64| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .map_or(default, |v| v.parse().expect("number"))
    };
    let rate = arg("--rate", 96_000.0);
    let scale = arg("--scale", 4.0);
    let offset = arg("--offset", 25_000.0);
    let snr = arg("--snr", f64::INFINITY);

    let x = read_cf32(path);
    // As recorded, on the 400 MHz channel.
    let mut d = SondeChannelDecoder::new(rate, 0.0).unwrap();
    let mut frames: Vec<SondeFrame> = x.chunks(8192).flat_map(|c| d.process_frames(c)).collect();
    frames.extend(d.finish());
    let (sgp, sgp_ok) = count(frames, "RS92");

    // Its frequency, centered and widened.
    let mut freq: Vec<f64> = x
        .windows(2)
        .map(|w| (w[1] * w[0].conj()).arg() as f64 * rate / TAU)
        .collect();
    let mean = freq.iter().sum::<f64>() / freq.len() as f64;
    for f in &mut freq {
        *f = (*f - mean) * scale;
    }
    // Modulated again at the 1680 MHz channel rate.
    let up = LBAND_RATE / rate;
    let n = (freq.len() as f64 * up) as usize;
    let mut state = 12345u64;
    let mut uniform = move || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((state >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    };
    let sigma = (10f64.powf(-snr / 10.0) / 2.0).sqrt();
    let mut phase = 0.0f64;
    let y: Vec<Complex<f32>> = (0..n)
        .map(|i| {
            let t = i as f64 / up;
            let k = (t as usize).min(freq.len() - 2);
            let a = t - k as f64;
            let f = freq[k] * (1.0 - a) + freq[k + 1] * a;
            phase += TAU * (offset + f) / LBAND_RATE;
            let mut v = Complex::from_polar(1.0, phase);
            if sigma > 0.0 {
                let r = sigma * (-2.0 * uniform().ln()).sqrt();
                v += Complex::from_polar(r, TAU * uniform());
            }
            Complex::new(v.re as f32, v.im as f32)
        })
        .collect();
    let mut d = SondeChannelDecoder::new_l_band(LBAND_RATE, 0.0).unwrap();
    let mut frames: Vec<SondeFrame> = y.chunks(8192).flat_map(|c| d.process_frames(c)).collect();
    frames.extend(d.finish());
    let (ngp, ngp_ok) = count(frames, "RS92-NGP");
    println!(
        "RS92-SGP as recorded: {sgp} frames ({sgp_ok} whole); \
         sent again as RS92-NGP (x{scale}, {offset} Hz, SNR {snr} dB): {ngp} frames ({ngp_ok} whole)"
    );
}
