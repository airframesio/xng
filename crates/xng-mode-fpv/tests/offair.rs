//! Off-air check, run when the recording is present.
//!
//! `bench/fpv/fetch-offair.sh` downloads the 50 ms NTSC clip at 5925 MHz
//! (channel E7, 10 MS/s) from PySDR's analog FPV chapter into `bench/data`.
//! It is CC BY-NC-SA, so it is not stored in this repository; without it
//! this test passes without checking anything and says so.

use num_complex::Complex;
use xng_mode_fpv::video::Standard;
use xng_mode_fpv::{Config, EventKind, FpvDetector};

const FILE: &str = "fpv_ntsc_e7_5925MHz_10Msps.cf32";

fn clip() -> Option<Vec<Complex<f32>>> {
    let mut dirs = vec![concat!(env!("CARGO_MANIFEST_DIR"), "/../../bench/data").to_string()];
    if let Ok(c) = std::env::var("XNG_CORPUS") {
        dirs.insert(0, format!("{c}/iq/fpv"));
    }
    let raw = dirs.iter().find_map(|d| std::fs::read(format!("{d}/{FILE}")).ok())?;
    Some(
        raw.chunks_exact(8)
            .map(|c| {
                Complex::new(
                    f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                    f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                )
            })
            .collect(),
    )
}

#[test]
fn pysdr_ntsc_clip_is_e7_ntsc() {
    let Some(iq) = clip() else {
        eprintln!("skipped: {FILE} not found (run bench/fpv/fetch-offair.sh)");
        return;
    };
    let mut d = FpvDetector::new(10e6, 5_925_000_000, Config::default()).unwrap();
    let mut ev = d.process(&iq);
    ev.extend(d.finish());
    let det: Vec<_> = ev.iter().filter(|e| e.kind == EventKind::Detect).collect();
    assert_eq!(det.len(), 1, "{ev:?}");
    let r = &det[0].report;
    assert!(r.video);
    assert_eq!(r.channel_label.as_deref(), Some("E7"));
    assert_eq!(r.standard, Some(Standard::Ntsc));
    assert!(r.line_corr > 0.8, "line correlation {}", r.line_corr);
    assert!(r.confidence > 0.9);
    // The recording is unscaled (sample magnitudes near 900); the carrier is
    // about 6 MHz wide and 25 dB or more over the floor.
    assert!((4_500_000..8_000_000).contains(&r.bandwidth_hz), "bandwidth {}", r.bandwidth_hz);
    assert!(r.snr_db > 20.0, "snr {}", r.snr_db);

    // A narrow radio: every fourth sample, as a 2.5 MS/s capture would be
    // (without its anti-alias filter, so the rest of the carrier folds in,
    // which is harsher). Line sync still shows.
    let slice: Vec<Complex<f32>> = iq.iter().step_by(4).copied().collect();
    let mut d = FpvDetector::new(2.5e6, 5_925_000_000, Config::default()).unwrap();
    let mut ev = d.process(&slice);
    ev.extend(d.finish());
    assert!(ev.iter().any(|e| e.kind == EventKind::Detect && e.report.video), "{ev:?}");
}
