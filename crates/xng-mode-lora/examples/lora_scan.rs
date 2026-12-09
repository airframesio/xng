//! Print every LoRa frame in a capture, whatever its sync word, as JSON
//! lines. For checking the physical layer on recordings of non-mesh LoRa
//! (LoRaWAN, test transmitters, public datasets), which `xng decode` drops.
//!
//!   cargo run -p xng-mode-lora --release --example lora_scan -- \
//!       FILE FORMAT RATE OFFSET_HZ BW_HZ SF[,SF...] [CARRIER_HZ]
//!
//! FORMAT is cu8, cs8, cs16 or cf32 (interleaved I/Q). OFFSET_HZ is the
//! channel's offset from the capture center. Frames whose sync word is a
//! mesh network are decoded too. A summary goes to stderr.

use num_complex::Complex;
use serde_json::json;
use std::io::Read;
use xng_dsp::Ddc;
use xng_mode_lora::demod::{Demodulator, RxParams, OVERSAMPLE};
use xng_mode_lora::{LoraChannelDecoder, Preset};
use xng_types::Mode;

fn read_samples(path: &str, fmt: &str) -> Vec<Complex<f32>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .expect("open capture")
        .read_to_end(&mut bytes)
        .expect("read capture");
    match fmt {
        "cu8" => bytes
            .chunks_exact(2)
            .map(|c| Complex::new((c[0] as f32 - 127.5) / 128.0, (c[1] as f32 - 127.5) / 128.0))
            .collect(),
        "cs8" => bytes
            .chunks_exact(2)
            .map(|c| Complex::new(c[0] as i8 as f32 / 128.0, c[1] as i8 as f32 / 128.0))
            .collect(),
        "cs16" => bytes
            .chunks_exact(4)
            .map(|c| {
                Complex::new(
                    i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0,
                    i16::from_le_bytes([c[2], c[3]]) as f32 / 32768.0,
                )
            })
            .collect(),
        "cf32" => bytes
            .chunks_exact(8)
            .map(|c| {
                Complex::new(
                    f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                    f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                )
            })
            .collect(),
        _ => panic!("format must be cu8, cs8, cs16 or cf32"),
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 7 {
        eprintln!("usage: lora_scan FILE FORMAT RATE OFFSET_HZ BW_HZ SF[,SF...] [CARRIER_HZ]");
        std::process::exit(2);
    }
    let rate: f64 = a[3].parse().expect("rate");
    let offset: f64 = a[4].parse().expect("offset");
    let bw: f64 = a[5].parse().expect("bw");
    let sfs: Vec<u8> = a[6].split(',').map(|s| s.parse().expect("sf")).collect();
    let carrier: f64 = a
        .get(7)
        .map(|s| s.parse().expect("carrier"))
        .unwrap_or(906.875e6);
    let input = read_samples(&a[1], &a[2]);
    let ch_rate = bw * OVERSAMPLE as f64;
    let channel = if (rate - ch_rate).abs() < 1e-6 && offset.abs() < 1e-6 {
        input
    } else {
        let mut ddc = Ddc::new(rate, ch_rate, offset, bw * 0.55).expect("ddc");
        let mut out = Vec::new();
        for chunk in input.chunks(1 << 16) {
            ddc.process(chunk, &mut out);
        }
        out
    };
    // Only used to run the mesh packet decoders on matching sync words.
    let mesh = LoraChannelDecoder::with_preset(
        Mode::Meshtastic,
        ch_rate,
        0.0,
        carrier,
        Preset {
            name: "scan".into(),
            sfs: sfs.clone(),
            bw_hz: bw,
        },
        &xng_mode_lora::config(),
    )
    .expect("decoder");
    let (mut total, mut good, mut bad, mut mesh_ok) = (0, 0, 0, 0);
    for &sf in &sfs {
        let mut d = Demodulator::new(RxParams {
            sf,
            bw_hz: bw,
            carrier_hz: carrier,
            ldro: None,
        });
        let mut frames = Vec::new();
        for chunk in channel.chunks(1 << 15) {
            frames.extend(d.process(chunk));
        }
        // Flush: a frame ending at the file's end needs a little more input.
        frames.extend(d.process(&vec![Complex::new(0.0, 0.0); (4 << sf) * OVERSAMPLE]));
        for f in frames {
            total += 1;
            match f.crc_ok {
                Some(true) => good += 1,
                Some(false) => bad += 1,
                None => {}
            }
            let decoded = if f.crc_ok != Some(false) {
                mesh.decode_payload(f.clone()).map(|m| {
                    mesh_ok += 1;
                    json!({"mode": format!("{:?}", m.mode), "kind": m.kind, "details": m.details})
                })
            } else {
                None
            };
            let hex: String = f.payload.iter().map(|b| format!("{b:02x}")).collect();
            println!(
                "{}",
                json!({
                    "sf": f.sf, "cr": f.cr, "ldro": f.ldro,
                    "sync_word": format!("0x{:02x}", f.sync_word),
                    "len": f.payload.len(), "crc_ok": f.crc_ok,
                    "snr_db": (f.snr_db * 10.0).round() / 10.0,
                    "cfo_hz": f.cfo_hz.round(), "corrected_bits": f.corrected_bits,
                    "payload": hex, "decoded": decoded,
                })
            );
        }
    }
    eprintln!("frames {total}: crc ok {good}, crc bad {bad}, mesh decoded {mesh_ok}");
}
