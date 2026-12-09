//! Decode DJI DroneID bursts from a raw IQ recording and print one JSON
//! object per burst.
//!
//!   cargo run --release -p xng-mode-droneid --example droneid_decode -- \
//!       <file> <sample-rate-hz> [offset-hz|auto] [cf32|cs16|cs8|cu8]
//!
//! `offset` is where the DroneID channel sits relative to the recording's
//! center; `auto` (the default) looks for it.

use num_complex::Complex;
use serde_json::json;
use xng_mode_droneid::frame::Transport;
use xng_mode_droneid::{scan, DroneIdDecoder};

type C32 = Complex<f32>;

fn load(path: &str, format: &str) -> Result<Vec<C32>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    Ok(match format {
        "cf32" => bytes
            .chunks_exact(8)
            .map(|c| {
                C32::new(
                    f32::from_le_bytes(c[..4].try_into().unwrap()),
                    f32::from_le_bytes(c[4..].try_into().unwrap()),
                )
            })
            .collect(),
        "cs16" => bytes
            .chunks_exact(4)
            .map(|c| {
                C32::new(
                    i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0,
                    i16::from_le_bytes([c[2], c[3]]) as f32 / 32768.0,
                )
            })
            .collect(),
        "cs8" => bytes
            .chunks_exact(2)
            .map(|c| C32::new(c[0] as i8 as f32 / 128.0, c[1] as i8 as f32 / 128.0))
            .collect(),
        "cu8" => bytes
            .chunks_exact(2)
            .map(|c| C32::new((c[0] as f32 - 127.5) / 127.5, (c[1] as f32 - 127.5) / 127.5))
            .collect(),
        other => return Err(format!("unknown sample format {other}")),
    })
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        return Err(
            "usage: droneid_decode <file> <sample-rate-hz> [offset-hz|auto] [cf32|cs16|cs8|cu8]"
                .into(),
        );
    }
    let rate: f64 = args[1].parse().map_err(|_| "bad sample rate")?;
    let offset = args.get(2).map(String::as_str).unwrap_or("auto");
    let format = args.get(3).map(String::as_str).unwrap_or("cf32");
    let iq = load(&args[0], format)?;
    let offsets = if offset == "auto" {
        let mut found = scan::find_offsets(&iq, rate, 4);
        if found.is_empty() {
            found.push(0.0);
        }
        found
    } else {
        vec![offset.parse().map_err(|_| "bad offset")?]
    };
    let mut total = 0;
    for off in offsets {
        // A candidate too near the band edge cannot hold a whole burst.
        let Ok(mut dec) = DroneIdDecoder::new(rate, off) else {
            continue;
        };
        let mut bursts = Vec::new();
        for chunk in iq.chunks(1 << 18) {
            bursts.extend(dec.process(chunk));
        }
        bursts.extend(dec.flush());
        for b in &bursts {
            let hex: String = b.frame.iter().map(|v| format!("{v:02x}")).collect();
            let line = json!({
                "offset_hz": off.round(),
                "time_s": b.sample_index as f64 / xng_mode_droneid::ofdm::SAMPLE_RATE,
                "decoded": b.decoded(),
                "snr_db": (b.snr_db as f64 * 10.0).round() / 10.0,
                "rssi_dbfs": (b.rssi_dbfs as f64 * 10.0).round() / 10.0,
                "cfo_hz": b.cfo_hz.round(),
                "corrected_bits": b.corrected_bits,
                "frame": hex,
                "error": b.frame_error.as_ref().map(|e| e.to_string()),
                "kind": b.record.as_ref().map(|r| r.kind()),
                "record": b.record.as_ref().map(|r| r.to_json(Transport::OcuSync)),
            });
            println!("{line}");
        }
        total += bursts.iter().filter(|b| b.decoded()).count();
    }
    eprintln!("{total} DroneID record(s) decoded");
    Ok(())
}
