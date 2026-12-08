//! Decode a sonde FM audio recording (discriminator output saved as WAV)
//! with one type's decoder, for types whose public recordings are audio
//! only.
//!
//! `cargo run --release -p xng-mode-sonde --example audio_file -- <file.wav> <type>`
//! where `type` is `srs` (Meteolabor SRS-C50/C34), `wxr` (Weathex WxR-301D)
//! or `wxr-pn9` (its PN9 variant). Set `HEX=1` to print the checked packets
//! instead (fixture dumps). Set `IQ=<out.cf32>` to also write the audio as
//! FM IQ at 96 kS/s (peak deviation `IQ_DEV` Hz, default 3000), so the
//! whole channel chain (and the CLI) can be tested on it.

use num_complex::Complex;
use std::io::Write;
use xng_mode_sonde::srs::SrsDecoder;
use xng_mode_sonde::wxr::{Variant, WxrDecoder};

/// Mono PCM samples (first channel) and the sample rate of a WAV file.
fn read_wav(path: &str) -> (Vec<f32>, f64) {
    let b = std::fs::read(path).unwrap();
    assert!(
        &b[0..4] == b"RIFF" && &b[8..12] == b"WAVE",
        "not a WAV file"
    );
    let (mut pos, mut rate, mut ch, mut bits) = (12, 0u32, 1u16, 16u16);
    loop {
        let id = &b[pos..pos + 4];
        let len = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body = &b[pos + 8..(pos + 8 + len).min(b.len())];
        if id == b"fmt " {
            ch = u16::from_le_bytes([body[2], body[3]]);
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            bits = u16::from_le_bytes([body[14], body[15]]);
        } else if id == b"data" {
            let step = (bits / 8) as usize * ch as usize;
            let s = body
                .chunks_exact(step)
                .map(|c| match bits {
                    8 => (c[0] as f32 - 128.0) / 128.0,
                    16 => i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0,
                    _ => panic!("{bits}-bit WAV"),
                })
                .collect();
            return (s, rate as f64);
        }
        pos += 8 + len + (len & 1);
    }
}

/// Linear resampling (good enough for audio well below Nyquist).
fn resample(x: &[f32], from: f64, to: f64) -> Vec<f32> {
    let n = (x.len() as f64 * to / from) as usize;
    (0..n)
        .map(|i| {
            let t = i as f64 * from / to;
            let k = t as usize;
            let f = (t - k as f64) as f32;
            let a = x[k.min(x.len() - 1)];
            let b = x[(k + 1).min(x.len() - 1)];
            a + f * (b - a)
        })
        .collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).expect("usage: audio_file <file.wav> <type>");
    let kind = args.get(2).map(String::as_str).unwrap_or("srs");
    let hex = std::env::var("HEX").is_ok();
    let (audio, rate) = read_wav(path);
    if let Ok(out) = std::env::var("IQ") {
        let fs = 96_000.0;
        let a = resample(&audio, rate, fs);
        let peak = a.iter().fold(0f32, |m, v| m.max(v.abs())).max(1e-6);
        let dev: f32 = std::env::var("IQ_DEV")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(3000.0);
        let k = std::f32::consts::TAU * dev / fs as f32 / peak;
        let mut ph = 0f32;
        let mut w = std::io::BufWriter::new(std::fs::File::create(out).unwrap());
        for v in a {
            ph = (ph + k * v) % std::f32::consts::TAU;
            let z = Complex::from_polar(0.5, ph);
            w.write_all(&z.re.to_le_bytes()).unwrap();
            w.write_all(&z.im.to_le_bytes()).unwrap();
        }
    }
    let mut n = 0;
    match kind {
        "srs" => {
            let mut d = SrsDecoder::new(rate);
            d.tap = Some(Vec::new());
            for r in d.process(&audio) {
                n += 1;
                if !hex {
                    println!("{} {}", r.kind, r.details());
                }
            }
            let tap = d.tap.take().unwrap();
            if hex {
                for p in &tap {
                    println!(
                        "{}",
                        p.iter().map(|b| format!("{b:02X}")).collect::<String>()
                    );
                }
            }
            eprintln!("{} packets, {n} reports", tap.len());
        }
        "wxr" | "wxr-pn9" => {
            let v = if kind == "wxr" {
                Variant::Plain
            } else {
                Variant::Pn9
            };
            let mut d = WxrDecoder::new(rate, v);
            d.tap = Some(Vec::new());
            for r in d.process(&audio) {
                n += 1;
                if !hex {
                    println!("{} {}", r.kind, r.details());
                }
            }
            let tap = d.tap.take().unwrap();
            if hex {
                for p in &tap {
                    println!(
                        "{}",
                        p.iter().map(|b| format!("{b:02X}")).collect::<String>()
                    );
                }
            }
            eprintln!("{} frames, {n} reports", tap.len());
        }
        _ => panic!("unknown type {kind}"),
    }
}
