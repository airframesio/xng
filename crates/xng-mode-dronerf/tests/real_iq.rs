//! Real off-air bursts, cut from the RFUAV recordings (see
//! `tests/data/README.md`): the measured features must stay where they are.

use num_complex::Complex;
use xng_mode_dronerf::features::{BurstFeatures, Modulation};
use xng_mode_dronerf::observe;

fn strongest(file: &str, rate: f64) -> BurstFeatures {
    let path = format!("{}/tests/data/{file}", env!("CARGO_MANIFEST_DIR"));
    let iq: Vec<Complex<f32>> = std::fs::read(&path)
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .chunks_exact(2)
        .map(|c| Complex::new(c[0] as i8 as f32 / 127.0, c[1] as i8 as f32 / 127.0))
        .collect();
    let (_, bursts) = observe(&iq, rate);
    bursts
        .into_iter()
        .filter(|b| !b.truncated)
        .max_by(|a, b| (a.duration_s * a.bandwidth_hz).total_cmp(&(b.duration_s * b.bandwidth_hz)))
        .unwrap_or_else(|| panic!("{file}: no burst found"))
}

fn near(x: f64, want: f64, rel: f64) -> bool {
    (x - want).abs() <= want.abs() * rel
}

#[test]
fn flysky_afhds2a_burst() {
    let b = strongest("flysky_fs_i6x_5m.cs8", 5e6);
    assert_eq!(b.modulation, Modulation::Fsk, "{b:?}");
    assert!(near(b.baud.unwrap(), 500_000.0, 0.002), "{b:?}");
    assert!(near(b.duration_s, 1.38e-3, 0.08), "{b:?}");
    assert!(b.env_cv < 0.1, "{b:?}");
}

#[test]
fn elrs_lora_burst() {
    let b = strongest("jumper_t14_elrs_2m.cs8", 2e6);
    assert_eq!(b.modulation, Modulation::Chirp, "{b:?}");
    assert!(near(b.bandwidth_hz, 800_000.0, 0.08), "{b:?}");
    assert!(near(b.duration_s, 10.9e-3, 0.05), "{b:?}");
    // Down-chirps of 0.8 MHz in one 2^8-chip symbol.
    assert!(near(b.chirp_rate_hz_s.unwrap(), -2.6e9, 0.12), "{b:?}");
}

#[test]
fn dji_ofdm_downlink_burst() {
    let b = strongest("dji_mini3_20m.cs8", 20e6);
    assert_eq!(b.modulation, Modulation::Ofdm, "{b:?}");
    assert!(near(b.bandwidth_hz, 8.9e6, 0.06), "{b:?}");
    // 15 kHz subcarrier spacing.
    assert!(near(b.ofdm_symbol_us.unwrap(), 66.67, 0.01), "{b:?}");
}
