//! Benchmark harness: mono s16le PCM (48 kHz) → Aero decoder; prints one
//! line per CRC-valid ACARS block and a summary with the decode CPU time.
//!
//!   cargo run --release -p xng-mode-aero --example bench -- file.s16 48000 1066

use num_complex::Complex;
use std::time::Instant;
use xng_mode_aero::AeroChannelDecoder;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: bench <s16le file> <rate> <center_hz>");
    let rate: f64 = args.next().expect("rate").parse().expect("rate");
    let center: f64 = args.next().expect("center_hz").parse().expect("center_hz");
    let raw = std::fs::read(&path).expect("read capture");
    let samples: Vec<Complex<f32>> = raw
        .chunks_exact(2)
        .map(|b| Complex::new(i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0, 0.0))
        .collect();
    let mut dec = AeroChannelDecoder::new(rate, center).expect("decoder");
    let t = Instant::now();
    let mut ok = 0usize;
    for chunk in samples.chunks(4_800) {
        for e in dec.process(chunk) {
            if e.su_event.is_none() {
                let hex: String = e.user.data.iter().map(|b| format!("{b:02X}")).collect();
                println!("ISU\t{}\t{}", e.user.aes_id, hex);
            }
            if let Some(b) = &e.acars {
                if b.crc_ok {
                    ok += 1;
                    println!(
                        "ACARS\t{}\t{}\t{}\t{}\t{}",
                        e.user.aes_id,
                        b.core.tail.clone().unwrap_or_default(),
                        b.core.label,
                        e.bit_rate,
                        b.core.text.replace('\n', "\\n").replace('\r', "\\r")
                    );
                }
            }
        }
    }
    eprintln!(
        "valid_acars={ok} elapsed_ms={} audio_s={:.1}",
        t.elapsed().as_millis(),
        samples.len() as f64 / rate
    );
}
