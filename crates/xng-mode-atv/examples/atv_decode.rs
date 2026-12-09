//! Decode an IQ file of an analog video transmitter and write the pictures.
//!
//! ```text
//! cargo run --release -p xng-mode-atv --example atv_decode -- \
//!     capture.cf32 --rate 10e6 [--format cf32|cs16|cs8|cu8] [--am] [--mono] \
//!     [--out dir] [--json]
//! ```
//!
//! Prints one line per event (lock, status, lost) and, with `--out`, writes
//! every picture as `frame_NNNN.ppm` plus `last.ppm`. `--json` prints the
//! reports as JSON lines instead (used by `bench/atv`).

use num_complex::Complex;
use std::io::Read;
use xng_mode_atv::{AtvConfig, AtvDecoder, AtvEvent, Demod};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut path = None;
    let mut rate = 10.0e6f64;
    let mut format = String::from("cf32");
    let mut out: Option<String> = None;
    let mut cfg = AtvConfig::default();
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--rate" => {
                i += 1;
                rate = args[i].parse().expect("--rate");
            }
            "--format" => {
                i += 1;
                format = args[i].clone();
            }
            "--out" => {
                i += 1;
                out = Some(args[i].clone());
            }
            "--am" => cfg.demod = Demod::Am,
            "--mono" => cfg.color = false,
            "--json" => json = true,
            other => path = Some(other.to_string()),
        }
        i += 1;
    }
    let path = path.expect("usage: atv_decode <file> --rate <Hz> [--format cf32|cs16|cs8|cu8] [--out dir]");
    let mut bytes = Vec::new();
    std::fs::File::open(&path).expect("open").read_to_end(&mut bytes).expect("read");
    let iq: Vec<Complex<f32>> = match format.as_str() {
        "cf32" => bytes
            .chunks_exact(8)
            .map(|b| {
                Complex::new(
                    f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                    f32::from_le_bytes([b[4], b[5], b[6], b[7]]),
                )
            })
            .collect(),
        "cs16" => bytes
            .chunks_exact(4)
            .map(|b| {
                Complex::new(
                    i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
                    i16::from_le_bytes([b[2], b[3]]) as f32 / 32768.0,
                )
            })
            .collect(),
        "cs8" => bytes
            .chunks_exact(2)
            .map(|b| Complex::new(b[0] as i8 as f32 / 128.0, b[1] as i8 as f32 / 128.0))
            .collect(),
        "cu8" => bytes
            .chunks_exact(2)
            .map(|b| Complex::new((b[0] as f32 - 127.5) / 127.5, (b[1] as f32 - 127.5) / 127.5))
            .collect(),
        other => panic!("unknown format {other}"),
    };
    if let Some(dir) = &out {
        std::fs::create_dir_all(dir).expect("create output directory");
    }
    let mut dec = AtvDecoder::with_config(rate, cfg).expect("decoder");
    let started = std::time::Instant::now();
    let mut frames = 0u64;
    for chunk in iq.chunks(65536) {
        for ev in dec.process(chunk) {
            match ev {
                AtvEvent::Frame(f) => {
                    frames += 1;
                    if let Some(dir) = &out {
                        let mut ppm = format!("P6\n{} {}\n255\n", f.width, f.height).into_bytes();
                        ppm.extend_from_slice(&f.rgb);
                        std::fs::write(format!("{dir}/frame_{:04}.ppm", f.seq), &ppm).expect("write");
                        std::fs::write(format!("{dir}/last.ppm"), &ppm).expect("write");
                    }
                }
                AtvEvent::Lock(r) | AtvEvent::Status(r) | AtvEvent::Lost(r) if json => {
                    println!("{}", serde_json::to_string(&r).unwrap());
                }
                AtvEvent::Lock(r) => println!("lock   {}", line(&r)),
                AtvEvent::Status(r) => println!("status {}", line(&r)),
                AtvEvent::Lost(r) => println!("lost   {}", line(&r)),
            }
        }
    }
    if frames == 0 {
        // A capture shorter than a frame: write what was assembled.
        if let (Some(f), Some(dir)) = (dec.snapshot(), &out) {
            frames += 1;
            let mut ppm = format!("P6\n{} {}\n255\n", f.width, f.height).into_bytes();
            ppm.extend_from_slice(&f.rgb);
            std::fs::write(format!("{dir}/last.ppm"), &ppm).expect("write");
        }
    }
    let secs = iq.len() as f64 / rate;
    if json {
        if let Some(r) = dec.report() {
            println!("{}", serde_json::to_string(&r).unwrap());
        }
    } else {
        if let Some(r) = dec.report() {
            println!("end    {}", line(&r));
        }
        eprintln!(
            "{frames} pictures from {secs:.3} s of signal in {:.3} s ({:.1}x real time)",
            started.elapsed().as_secs_f64(),
            secs / started.elapsed().as_secs_f64()
        );
    }
}

fn line(r: &xng_mode_atv::VideoReport) -> String {
    format!(
        "{} {} line {:.2} Hz field {} lines {} {} color {} lock {:.2} snr {:.1} dB deviation {} offset {} frames {}",
        r.standard,
        r.demod.as_str(),
        r.line_hz,
        r.field_hz.map_or("?".into(), |f| format!("{f:.3} Hz")),
        r.field_lines.map_or("?".into(), |f| format!("{f}")),
        match r.interlaced {
            Some(true) => "interlaced",
            Some(false) => "progressive",
            None => "?",
        },
        r.color,
        r.lock,
        r.snr_db,
        r.deviation_hz.map_or("-".into(), |d| format!("{:.2} MHz", d / 1e6)),
        r.carrier_offset_hz.map_or("-".into(), |d| format!("{:+.2} MHz", d / 1e6)),
        r.frames
    )
}
