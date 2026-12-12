//! Decode ITC bursts from an IQ file.
//!
//! `cargo run --release -p xng-mode-itc --example itc_file -- <file> <rate> [offset_hz] [format] [conj]`
//! Formats: `cf32` (default), `cs16`, `cu8`, `wav` (16-bit stereo, I left).
//! `conj` flips the spectrum (swapped I and Q).

use num_complex::Complex;
use xng_mode_itc::{details, ItcChannelDecoder};

/// Offset of the samples in a WAV file: walks the RIFF chunks to `data`.
fn wav_data_offset(bytes: &[u8]) -> usize {
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let size = u32::from_le_bytes([bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]])
            as usize;
        if &bytes[at..at + 4] == b"data" {
            return at + 8;
        }
        at += 8 + size + (size & 1);
    }
    44
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let path = a.get(1).expect("file");
    let rate: f64 = a.get(2).expect("sample rate").parse().unwrap();
    let offset: f64 = a.get(3).map_or(0.0, |s| s.parse().unwrap());
    let format = a.get(4).map_or("cf32", |s| s.as_str());
    let conj = a.get(5).is_some_and(|s| s == "conj");
    let bytes = std::fs::read(path).expect("read");
    let mut iq: Vec<Complex<f32>> = match format {
        "cf32" => bytes
            .chunks_exact(8)
            .map(|c| {
                Complex::new(
                    f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                    f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                )
            })
            .collect(),
        "cu8" => bytes
            .chunks_exact(2)
            .map(|c| {
                Complex::new(
                    (f32::from(c[0]) - 127.5) / 128.0,
                    (f32::from(c[1]) - 127.5) / 128.0,
                )
            })
            .collect(),
        "cs16" | "wav" => {
            let skip = if format == "wav" {
                wav_data_offset(&bytes)
            } else {
                0
            };
            bytes[skip..]
                .chunks_exact(4)
                .map(|c| {
                    Complex::new(
                        f32::from(i16::from_le_bytes([c[0], c[1]])) / 32768.0,
                        f32::from(i16::from_le_bytes([c[2], c[3]])) / 32768.0,
                    )
                })
                .collect()
        }
        other => panic!("unknown format {other}"),
    };
    if conj {
        for s in &mut iq {
            *s = s.conj();
        }
    }
    let mut dec = ItcChannelDecoder::new(rate, offset).expect("decoder");
    let (mut seen, mut good) = (0, 0);
    for chunk in iq.chunks(65536) {
        for d in dec.process(chunk) {
            seen += 1;
            if d.crc_ok() {
                good += 1;
            }
            println!("{} {}", if d.crc_ok() { "ok " } else { "bad" }, details(&d));
        }
    }
    eprintln!(
        "{} samples, {seen} bursts with a valid header, {good} with a good CRC",
        iq.len()
    );
}
