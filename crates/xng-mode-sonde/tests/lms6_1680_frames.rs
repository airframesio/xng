//! LMS6-1680 subframe tests on real frames.
//!
//! `tests/data/lms6_1680_subframes.txt` holds the 32 CRC-checked subframes
//! (hex, `24 52` to the CRC) of 8 seconds of the radiosonde_auto_rx sample
//! `lms6-1680_500k_float.bin` (airframesio/xng-corpus `sonde-samples-v2`):
//! status (`24 52 4D`) and GPS (`24 52 54`) subframes, each sent twice, from
//! LMS6-1680 7336976 on the ground near Adelaide.

use chrono::{TimeZone, Utc};
use xng_mode_sonde::lms6::l1680::{crc_len, L1680Decoder};

fn subframes() -> Vec<Vec<u8>> {
    include_str!("data/lms6_1680_subframes.txt")
        .lines()
        .map(|l| {
            (0..l.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&l[i..i + 2], 16).unwrap())
                .collect()
        })
        .collect()
}

#[test]
fn every_subframe_passes_crc_and_bit_errors_fail_it() {
    let fs = subframes();
    assert_eq!(fs.len(), 32);
    for f in &fs {
        assert_eq!(crc_len(f), Some(f.len() - 2));
        for pos in [3, 10, 20] {
            let mut g = f.clone();
            g[pos] ^= 0x10;
            assert_ne!(crc_len(&g), Some(f.len() - 2));
        }
    }
}

#[test]
fn gps_subframes_decode_once_each() {
    let mut d = L1680Decoder::new();
    d.now = Some(Utc.with_ymd_and_hms(2026, 12, 2, 12, 0, 0).unwrap());
    let rs: Vec<_> = subframes()
        .iter()
        .filter_map(|f| d.handle_subframe(f))
        .collect();
    // 8 GPS subframes, each sent twice.
    assert_eq!(rs.len(), 8);
    for (k, r) in rs.iter().enumerate() {
        assert_eq!(r.kind, "lms6");
        assert_eq!(r.subtype.as_deref(), Some("LMS6-1680"));
        // The status subframe with the full ID comes first.
        assert_eq!(r.serial.as_deref(), Some("7336976"));
        let g = r.gps_pos.as_ref().unwrap();
        assert!(
            (g.lat + 34.7208).abs() < 1e-3 && (g.lon - 138.6926).abs() < 1e-3,
            "{r:?}"
        );
        assert!((g.alt_m - 82.9).abs() < 1.0);
        if k > 0 {
            assert_eq!(r.frame_num, rs[k - 1].frame_num.map(|n| n + 1));
        }
    }
}

#[test]
fn l_band_level_follows_the_channel() {
    use num_complex::Complex;
    let mut d = xng_mode_sonde::SondeChannelDecoder::new_l_band(384_000.0, 0.0).unwrap();
    // A tone 0.1 full scale (-20 dBFS) 30 kHz off the channel center.
    let step = 2.0 * std::f64::consts::PI * 30_000.0 / 384_000.0;
    let iq: Vec<Complex<f32>> =
        (0..384_000).map(|n| Complex::from_polar(0.1f32, (step * n as f64) as f32)).collect();
    d.process_frames(&iq);
    let level = d.level_dbfs();
    assert!((level + 20.0).abs() < 1.5, "level {level}");
}
