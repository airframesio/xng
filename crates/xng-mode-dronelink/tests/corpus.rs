//! Off-air recordings from the corpus repository (airframesio/xng-corpus).
//!
//! Runs when `XNG_CORPUS` points at a clone and the recordings named in
//! `iq/drone-link/manifest.jsonl` are on disk (`bench/dronelink/fetch_tampere.py`
//! fetches them); otherwise every row is skipped. A row with an `expect`
//! other than `unknown` must be reported as that family and as no other
//! named family.

use num_complex::Complex;
use std::io::Read;
use xng_mode_dronelink::classify::{family, TrackerConfig};
use xng_mode_dronelink::features::ExtractorConfig;
use xng_mode_dronelink::{DroneLinkDecoder, LinkEvent};

#[test]
fn recordings_are_named() {
    let Ok(root) = std::env::var("XNG_CORPUS") else {
        eprintln!("XNG_CORPUS not set: skipped");
        return;
    };
    let base = std::path::Path::new(&root).join("iq").join("drone-link");
    let Ok(manifest) = std::fs::read_to_string(base.join("manifest.jsonl")) else {
        eprintln!("no iq/drone-link/manifest.jsonl: skipped");
        return;
    };
    let mut ran = 0;
    for line in manifest.lines().filter(|l| !l.trim().is_empty()) {
        let row: serde_json::Value = serde_json::from_str(line).unwrap();
        let file = row["file"].as_str().unwrap();
        let expect = row["expect"].as_str().unwrap_or("none");
        let Ok(mut f) = std::fs::File::open(base.join(file)) else {
            eprintln!("{file}: not on disk, skipped");
            continue;
        };
        if row["format"].as_str() != Some("cs16") || expect == "unknown" {
            continue;
        }
        let rate = row["rate"].as_f64().unwrap();
        let center = row["center"].as_f64().unwrap() as u64;
        let seconds = f.metadata().unwrap().len() as f64 / 4.0 / rate;
        let mut tr = TrackerConfig::default();
        if seconds < 4.0 * tr.interval_s {
            tr.interval_s = (seconds / 3.0).max(0.1);
        }
        let mut d = DroneLinkDecoder::with_config(rate, center, ExtractorConfig::default(), tr).unwrap();
        let mut buf = vec![0u8; 4 << 18];
        let mut iq: Vec<Complex<f32>> = Vec::with_capacity(1 << 18);
        let mut events = Vec::new();
        loop {
            let n = f.read(&mut buf).unwrap();
            if n < 4 {
                break;
            }
            iq.clear();
            iq.extend(buf[..n - n % 4].chunks_exact(4).map(|c| {
                Complex::new(
                    i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0,
                    i16::from_le_bytes([c[2], c[3]]) as f32 / 32768.0,
                )
            }));
            events.extend(d.process(&iq));
        }
        events.extend(d.finish(None));
        let mut families: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                LinkEvent::Link(r) => Some(r.family.clone()),
                _ => None,
            })
            .collect();
        families.sort();
        families.dedup();
        eprintln!("{file}: {families:?}");
        if expect == "none" {
            assert!(families.is_empty(), "{file}: reported {families:?} with no drone link on air");
        } else {
            assert!(families.iter().any(|f| f == expect), "{file}: expected {expect}, got {families:?}");
            // An unnamed hopper beside the named link is tolerated; another
            // named family is not.
            let generic = [family::FHSS_CONTROL, family::LORA_CONTROL, family::OFDM_VIDEO];
            assert!(
                families.iter().all(|f| f == expect || generic.contains(&f.as_str())),
                "{file}: expected only {expect}, got {families:?}"
            );
        }
        ran += 1;
    }
    eprintln!("{ran} recordings checked");
}
