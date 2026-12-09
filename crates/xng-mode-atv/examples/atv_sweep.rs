//! Sensitivity sweep on the synthetic transmitter: for each carrier-to-noise
//! ratio, transmit the test card, decode it and report lock and picture
//! quality as JSON lines (used by `bench/atv/run.sh`).
//!
//! ```text
//! cargo run --release -p xng-mode-atv --example atv_sweep -- \
//!     [--standard pal|ntsc] [--rate 20e6] [--cnr 30,20,15,12,10,8,6] \
//!     [--deviation 4e6] [--duration 0.3] [--write-iq prefix] [--out dir]
//! ```
//!
//! `--write-iq prefix` also saves each noisy capture as
//! `<prefix>_<cnr>dB.cf32` so other decoders can be run on the same samples.

use std::io::Write;
use xng_mode_atv::modulate::{psnr, simulate, test_pattern, SimConfig};
use xng_mode_atv::{AtvDecoder, AtvEvent, Standard};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut standard = Standard::Pal;
    let mut rate = 20.0e6;
    let mut cnrs: Vec<Option<f64>> = vec![None, Some(30.0), Some(20.0), Some(15.0), Some(12.0), Some(10.0), Some(8.0), Some(6.0)];
    let mut deviation = 4.0e6;
    let mut duration = 0.3;
    let mut write_iq: Option<String> = None;
    let mut out: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let key = args[i].clone();
        let mut next = || {
            i += 1;
            args[i].clone()
        };
        match key.as_str() {
            "--standard" => standard = if next() == "ntsc" { Standard::Ntsc } else { Standard::Pal },
            "--rate" => rate = next().parse().expect("--rate"),
            "--deviation" => deviation = next().parse().expect("--deviation"),
            "--duration" => duration = next().parse().expect("--duration"),
            "--cnr" => cnrs = next().split(',').map(|s| s.parse().ok()).collect(),
            "--write-iq" => write_iq = Some(next()),
            "--out" => out = Some(next()),
            other => panic!("unknown argument {other}"),
        }
        i += 1;
    }
    let card = test_pattern(standard);
    let want = card.luma();
    if let Some(dir) = &out {
        // The transmitted picture, for scoring other decoders' output.
        std::fs::create_dir_all(dir).expect("create output directory");
        let mut ppm = format!("P6\n{} {}\n255\n", card.width, card.height).into_bytes();
        ppm.extend_from_slice(&card.rgb);
        std::fs::write(format!("{dir}/{}_card.ppm", standard.as_str()), &ppm).expect("write");
    }
    for cnr in cnrs {
        let mut cfg = SimConfig::new(standard, rate);
        cfg.duration_s = duration;
        cfg.deviation_hz = deviation;
        cfg.cnr_db = cnr;
        let iq = simulate(&cfg, &card);
        let label = cnr.map_or("clean".to_string(), |c| format!("{c}dB"));
        if let Some(prefix) = &write_iq {
            let mut f = std::io::BufWriter::new(std::fs::File::create(format!("{prefix}_{label}.cf32")).expect("create"));
            for s in &iq {
                f.write_all(&s.re.to_le_bytes()).unwrap();
                f.write_all(&s.im.to_le_bytes()).unwrap();
            }
        }
        let mut dec = AtvDecoder::new(rate).expect("decoder");
        let started = std::time::Instant::now();
        let mut lock_s: Option<f64> = None;
        let mut lost = 0u32;
        let mut last = None;
        let mut frames = 0u32;
        let mut fed = 0usize;
        for chunk in iq.chunks(65536) {
            fed += chunk.len();
            for ev in dec.process(chunk) {
                match ev {
                    AtvEvent::Lock(_) if lock_s.is_none() => lock_s = Some(fed as f64 / rate),
                    AtvEvent::Lost(_) => lost += 1,
                    AtvEvent::Frame(f) => {
                        frames += 1;
                        last = Some(f);
                    }
                    _ => {}
                }
            }
        }
        let cpu = started.elapsed().as_secs_f64();
        let report = dec.report();
        let quality = last.as_ref().map(|f| psnr(&f.luma(), &want));
        if let (Some(dir), Some(f)) = (&out, &last) {
            std::fs::create_dir_all(dir).expect("create output directory");
            let mut ppm = format!("P6\n{} {}\n255\n", f.width, f.height).into_bytes();
            ppm.extend_from_slice(&f.rgb);
            std::fs::write(format!("{dir}/{}_{label}.ppm", standard.as_str()), &ppm).expect("write");
        }
        println!(
            "{}",
            serde_json::json!({
                "standard": standard.as_str(),
                "rate": rate,
                "deviation_hz": deviation,
                "start_s": cfg.start_s,
                "cnr_db": cnr,
                "locked": report.is_some(),
                "lock_after_s": lock_s,
                "lost": lost,
                "frames": frames,
                "luma_psnr_db": quality.map(|q| (q * 100.0).round() / 100.0),
                "lock": report.as_ref().map(|r| r.lock),
                "snr_db": report.as_ref().map(|r| r.snr_db),
                "color": report.as_ref().map(|r| r.color),
                "detected": report.as_ref().map(|r| r.standard.as_str()),
                "line_hz": report.as_ref().map(|r| r.line_hz),
                "measured_deviation_hz": report.as_ref().and_then(|r| r.deviation_hz),
                "realtime_x": duration / cpu,
            })
        );
    }
}
