//! Benchmark helper for `bench/fpv`.
//!
//! ```text
//! fpv_bench sim <out.cf32> <rate> <seconds> <seed> [emitter ...]
//!     vtx:<offset_hz>:<cnr_db>:<pal|ntsc>[:<deviation_hz>[:<picture_noise>]]
//!     ofdm:<offset_hz>:<cnr_db>:<bandwidth_hz>:<burst_s>:<period_s>
//!     cw:<offset_hz>:<cnr_db>
//!     hop:<offset_hz>:<cnr_db>:<span_hz>:<hops>:<dwell_s>
//! fpv_bench run <in.cf32> <rate> <center_hz> [confirmed-only]
//! ```
//!
//! `sim` writes a synthetic scene (noise of unit power plus the emitters).
//! `run` feeds a cf32 file to the detector and prints one JSON line per
//! event, then a summary line with the CPU time.

use num_complex::Complex;
use std::io::{BufWriter, Read, Write};
use std::time::Instant;
use xng_mode_fpv::modulate::{generate, Interferer, InterfererKind, Scene, Vtx};
use xng_mode_fpv::video::Standard;
use xng_mode_fpv::{Config, FpvDetector};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    match a.get(1).map(String::as_str) {
        Some("sim") if a.len() >= 6 => sim(&a[2..]),
        Some("run") if a.len() >= 5 => run(&a[2..]),
        _ => {
            eprintln!("usage: fpv_bench sim <out.cf32> <rate> <seconds> <seed> [emitter ...]");
            eprintln!("       fpv_bench run <in.cf32> <rate> <center_hz> [confirmed-only]");
            std::process::exit(2);
        }
    }
}

fn num(s: &str) -> f64 {
    s.parse().unwrap_or_else(|_| {
        eprintln!("not a number: {s}");
        std::process::exit(2)
    })
}

fn sim(a: &[String]) {
    let mut scene = Scene {
        sample_rate: num(&a[1]),
        duration_s: num(&a[2]),
        seed: num(&a[3]) as u64,
        ..Default::default()
    };
    for spec in &a[4..] {
        let p: Vec<&str> = spec.split(':').collect();
        match (p[0], p.len()) {
            ("vtx", 4..=6) => scene.vtx.push(Vtx {
                offset_hz: num(p[1]),
                cnr_db: num(p[2]),
                standard: if p[3] == "ntsc" { Standard::Ntsc } else { Standard::Pal },
                deviation_hz: p.get(4).map(|s| num(s)).unwrap_or(4.0e6),
                picture_noise: p.get(5).map(|s| num(s)).unwrap_or(0.1),
                ..Default::default()
            }),
            ("ofdm", 6) => scene.interferers.push(Interferer {
                offset_hz: num(p[1]),
                cnr_db: num(p[2]),
                kind: InterfererKind::Ofdm { bandwidth_hz: num(p[3]), burst_s: num(p[4]), period_s: num(p[5]) },
            }),
            ("cw", 3) => scene.interferers.push(Interferer {
                offset_hz: num(p[1]),
                cnr_db: num(p[2]),
                kind: InterfererKind::Carrier,
            }),
            ("hop", 6) => scene.interferers.push(Interferer {
                offset_hz: num(p[1]),
                cnr_db: num(p[2]),
                kind: InterfererKind::Hopper { span_hz: num(p[3]), hops: num(p[4]) as usize, dwell_s: num(p[5]) },
            }),
            _ => {
                eprintln!("bad emitter: {spec}");
                std::process::exit(2);
            }
        }
    }
    let iq = generate(&scene);
    let mut f = BufWriter::new(std::fs::File::create(&a[0]).expect("create output"));
    for s in &iq {
        f.write_all(&s.re.to_le_bytes()).unwrap();
        f.write_all(&s.im.to_le_bytes()).unwrap();
    }
}

fn run(a: &[String]) {
    let rate = num(&a[1]);
    let center = num(&a[2]) as u64;
    let cfg = Config { video_required: a.get(3).map(String::as_str) == Some("confirmed-only"), ..Default::default() };
    let mut det = FpvDetector::new(rate, center, cfg).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2)
    });
    let mut f = std::fs::File::open(&a[0]).expect("open input");
    let mut raw = vec![0u8; 8 * 262_144];
    let mut iq: Vec<Complex<f32>> = Vec::with_capacity(262_144);
    let mut events = Vec::new();
    let mut samples = 0u64;
    let t0 = Instant::now();
    loop {
        let mut got = 0;
        while got < raw.len() {
            match f.read(&mut raw[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) => panic!("read: {e}"),
            }
        }
        if got < 8 {
            break;
        }
        iq.clear();
        for c in raw[..got - got % 8].chunks_exact(8) {
            iq.push(Complex::new(
                f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
            ));
        }
        samples += iq.len() as u64;
        events.extend(det.process(&iq));
    }
    events.extend(det.finish());
    let cpu = t0.elapsed().as_secs_f64();
    let out = std::io::stdout();
    let mut out = out.lock();
    for e in &events {
        let mut v = serde_json::to_value(&e.report).unwrap();
        v["kind"] = serde_json::json!(e.kind.as_str());
        writeln!(out, "{v}").unwrap();
    }
    let seconds = samples as f64 / rate;
    writeln!(
        out,
        "{}",
        serde_json::json!({ "kind": "summary", "samples": samples, "seconds": seconds, "cpu_s": cpu,
            "realtime_x": if cpu > 0.0 { seconds / cpu } else { 0.0 } })
    )
    .unwrap();
}
