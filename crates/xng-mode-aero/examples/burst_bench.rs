//! C-band burst harness: mono s16le PCM → `AeroBurstDecoder`; prints one
//! `ISU` line per reassembled user-data unit, one `SU` line per named
//! signalling SU, and a summary with the decode wall time.
//!
//!   cargo run --release -p xng-mode-aero --example burst_bench -- file.s16 48000 1850

use num_complex::Complex;
use std::time::Instant;
use xng_mode_aero::{AeroBurstDecoder, AeroChannel};

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: burst_bench <s16le file> <rate> <center_hz>");
    let rate: f64 = args.next().expect("rate").parse().expect("rate");
    let center: f64 = args.next().expect("center_hz").parse().expect("center_hz");
    let raw = std::fs::read(&path).expect("read capture");
    let samples: Vec<Complex<f32>> = raw
        .chunks_exact(2)
        .map(|b| Complex::new(i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0, 0.0))
        .collect();
    let mut dec = AeroBurstDecoder::new(rate, center).expect("decoder");
    let t = Instant::now();
    let (mut r, mut tch, mut acars) = (0usize, 0usize, 0usize);
    let mut feed = |events: Vec<xng_mode_aero::AeroEvent>| {
        for e in events {
            let ch = if e.channel == AeroChannel::RChannel { "R" } else { "T" };
            if e.channel == AeroChannel::RChannel { r += 1 } else { tch += 1 }
            if let Some(a) = &e.su_event {
                println!("SU\t{ch}\t{}\t{}", e.bit_rate, a);
                continue;
            }
            let hex: String = e.user.data.iter().map(|b| format!("{b:02X}")).collect();
            println!("ISU\t{}\t{}\t{ch}\t{}", e.user.aes_id, hex, e.bit_rate);
            if let Some(b) = &e.acars {
                if b.crc_ok {
                    acars += 1;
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
    };
    for chunk in samples.chunks(4_800) {
        feed(dec.process(chunk));
    }
    // Flush the gate with silence so a burst at the very end completes.
    feed(dec.process(&vec![Complex::new(0.0, 0.0); rate as usize]));
    eprintln!(
        "r_events={r} t_events={tch} valid_acars={acars} elapsed_ms={} audio_s={:.1}",
        t.elapsed().as_millis(),
        samples.len() as f64 / rate
    );
}
