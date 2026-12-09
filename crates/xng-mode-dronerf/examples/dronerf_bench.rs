//! Benchmark helper for `bench/dronerf`.
//!
//! ```text
//! dronerf_bench bursts   <in.cf32> <rate> [seconds]
//! dronerf_bench run      <in.cf32> <rate> <center_hz> [seconds] [--all] [--db profiles.json]
//! dronerf_bench enroll   <name> <variant> <make> <model> <source> <in.cf32> <rate> <center_hz> [seconds]
//! dronerf_bench classify <profiles.json> <in.cf32> <rate> [seconds] [noise_db] [skip_seconds]
//! dronerf_bench noise    <in.cf32> <rate> <seconds> <noise_db> <out.cf32>
//! dronerf_bench slice    <in.cf32> <rate> <start_s> <duration_s> <offset_hz> <decimation> <out.cs8>
//! ```
//!
//! `bursts` prints one JSON line per measured burst. `run` is the live
//! decoder on a file: one JSON line per detection. `enroll` prints a
//! profile. `classify` scores a capture against every profile and prints
//! the ranking as JSON; `noise_db` adds white noise that many dB above the
//! capture's own mean power first. `slice` cuts one stretch out of a wide
//! recording, moves `offset_hz` to the centre, low-pass filters, keeps every
//! `decimation`-th sample and writes signed 8-bit I/Q (the crate's
//! `tests/data` fixtures are made this way).

use num_complex::Complex;
use std::io::{Read, Seek, SeekFrom};
use xng_mode_dronerf::{details, enroll, observe, profiles::ProfileDb, DroneRfDecoder};

fn read_cf32(path: &str, skip: usize, max: usize) -> Vec<Complex<f32>> {
    let mut f = std::fs::File::open(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    f.seek(SeekFrom::Start(skip as u64 * 8)).unwrap();
    let mut b = Vec::new();
    f.take(max as u64 * 8).read_to_end(&mut b).unwrap();
    b.chunks_exact(8)
        .map(|c| Complex::new(f32::from_le_bytes(c[..4].try_into().unwrap()), f32::from_le_bytes(c[4..].try_into().unwrap())))
        .collect()
}

fn add_noise(iq: &mut [Complex<f32>], db: f64) {
    let p: f64 = iq.iter().step_by(64).map(|s| s.norm_sqr() as f64).sum::<f64>() / (iq.len() / 64).max(1) as f64;
    let sigma = (p * 10f64.powf(db / 10.0) / 2.0).sqrt() as f32;
    let mut s = 0x9E3779B97F4A7C15u64;
    let mut u = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        ((s >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    };
    for v in iq.iter_mut() {
        let r = (-2.0 * u().ln()).sqrt() * sigma;
        let a = 2.0 * std::f32::consts::PI * u();
        *v += Complex::new(r * a.cos(), r * a.sin());
    }
}

fn secs(a: &[String], i: usize, default: f64) -> f64 {
    a.get(i).filter(|s| !s.starts_with("--")).map(|s| s.parse().unwrap()).unwrap_or(default)
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    match a.get(1).map(String::as_str) {
        Some("bursts") => {
            let fs: f64 = a[3].parse().unwrap();
            let iq = read_cf32(&a[2], 0, (fs * secs(&a, 4, 0.5)) as usize);
            let (_, bursts) = observe(&iq, fs);
            for f in &bursts {
                println!("{}", serde_json::to_string(f).unwrap());
            }
        }
        Some("run") => {
            let fs: f64 = a[3].parse().unwrap();
            let center: f64 = a[4].parse().unwrap();
            let iq = read_cf32(&a[2], 0, (fs * secs(&a, 5, 1e9)) as usize);
            let mut dec = DroneRfDecoder::new(fs)
                .unwrap()
                .with_center(center as u64)
                .report_clutter(a.iter().any(|s| s == "--all"));
            if let Some(i) = a.iter().position(|s| s == "--db") {
                let db = ProfileDb::from_json(&std::fs::read_to_string(&a[i + 1]).unwrap()).unwrap();
                dec.profiles_mut().merge(db);
            }
            let t = std::time::Instant::now();
            let mut det = Vec::new();
            for c in iq.chunks(262_144) {
                det.extend(dec.process(c));
            }
            det.extend(dec.finish());
            let el = t.elapsed().as_secs_f64();
            for d in &det {
                println!("{}", serde_json::to_string(&details(d)).unwrap());
            }
            eprintln!(
                "{} detections, {} bursts, {:.2} s of signal in {:.2} s ({:.2}x real time)",
                det.len(),
                dec.bursts_total(),
                iq.len() as f64 / fs,
                el,
                iq.len() as f64 / fs / el
            );
        }
        Some("enroll") => {
            let fs: f64 = a[8].parse().unwrap();
            let center: f64 = a[9].parse().unwrap();
            let iq = read_cf32(&a[7], 0, (fs * secs(&a, 10, 0.5)) as usize);
            let p = enroll(&a[2], &a[3], &a[4], &a[5], &a[6], center as u64, &iq, fs, 4);
            println!("{}", serde_json::to_string(&p).unwrap());
        }
        Some("classify") => {
            let db = ProfileDb::from_json(&std::fs::read_to_string(&a[2]).unwrap()).unwrap();
            let fs: f64 = a[4].parse().unwrap();
            let skip = (fs * secs(&a, 7, 0.0)) as usize;
            let mut iq = read_cf32(&a[3], skip, (fs * secs(&a, 5, 0.5)) as usize);
            if let Some(db) = a.get(6).map(|s| s.parse::<f64>().unwrap()).filter(|d| d.is_finite()) {
                add_noise(&mut iq, db);
            }
            let (em, _) = observe(&iq, fs);
            let rank = db.classify(&em);
            let snr = em.iter().map(|e| e.snr_db).fold(f64::NAN, f64::max);
            println!(
                "{}",
                serde_json::json!({"seen": em.iter().take(3).collect::<Vec<_>>(), "emitters": em.len(), "max_snr_db": if snr.is_finite() { Some(snr) } else { None }, "ranking": rank.iter().take(5).collect::<Vec<_>>()})
            );
        }
        Some("noise") => {
            // The exact noisy input `classify` sees, for a reference tool.
            let fs: f64 = a[3].parse().unwrap();
            let mut iq = read_cf32(&a[2], 0, (fs * secs(&a, 4, 0.5)) as usize);
            add_noise(&mut iq, a[5].parse().unwrap());
            let bytes: Vec<u8> = iq.iter().flat_map(|s| [s.re.to_le_bytes(), s.im.to_le_bytes()]).flatten().collect();
            std::fs::write(&a[6], &bytes).unwrap();
        }
        Some("slice") => {
            let fs: f64 = a[3].parse().unwrap();
            let (t0, dur, off): (f64, f64, f64) = (a[4].parse().unwrap(), a[5].parse().unwrap(), a[6].parse().unwrap());
            let d: usize = a[7].parse().unwrap();
            let iq = read_cf32(&a[2], (t0 * fs) as usize, (dur * fs) as usize);
            // Windowed-sinc low-pass at 0.4 of the output rate.
            let taps = 16 * d + 1;
            let fc = 0.4 / d as f64;
            let h: Vec<f32> = (0..taps)
                .map(|i| {
                    let m = i as f64 - (taps - 1) as f64 / 2.0;
                    let sinc = if m == 0.0 { 2.0 * fc } else { (2.0 * std::f64::consts::PI * fc * m).sin() / (std::f64::consts::PI * m) };
                    let w = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (taps - 1) as f64).cos();
                    (sinc * w) as f32
                })
                .collect();
            let w = -2.0 * std::f64::consts::PI * off / fs;
            let mixed: Vec<Complex<f32>> = iq
                .iter()
                .enumerate()
                .map(|(n, s)| {
                    let p = (w * n as f64).rem_euclid(2.0 * std::f64::consts::PI);
                    s * Complex::new(p.cos() as f32, p.sin() as f32)
                })
                .collect();
            let out: Vec<Complex<f32>> = (0..mixed.len().saturating_sub(taps))
                .step_by(d)
                .map(|i| h.iter().zip(&mixed[i..i + taps]).map(|(h, x)| x * h).sum())
                .collect();
            let peak = out.iter().map(|s| s.re.abs().max(s.im.abs())).fold(0f32, f32::max).max(1e-12);
            let k = 120.0 / peak;
            let bytes: Vec<u8> = out.iter().flat_map(|s| [(s.re * k).round() as i8 as u8, (s.im * k).round() as i8 as u8]).collect();
            std::fs::write(&a[8], &bytes).unwrap();
            eprintln!("{} samples at {} S/s -> {}", out.len(), fs / d as f64, a[8]);
        }
        _ => {
            eprintln!("usage: dronerf_bench bursts|run|enroll|classify|slice ...");
            std::process::exit(2);
        }
    }
}
