//! MTS01 frame-accuracy test on real frames.
//!
//! `tests/data/mts01_frames.txt` holds the first 20 frames (hex, from the
//! byte after the sync) that `examples/sonde_file.rs` (`HEX=1`) decodes
//! from the radiosonde_auto_rx test sample `mts01_96k_float.bin`: MTS01
//! 10010365 on the ground near Istanbul on 2022-11-10. The full 110 s sample
//! gives 54 frames, counters 1251 to 1304 with none missing.

use chrono::{TimeZone, Utc};
use xng_mode_sonde::mts01::{decode, frame_ok, FRAME_LEN};

fn frames() -> Vec<Vec<u8>> {
    include_str!("data/mts01_frames.txt")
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
fn every_frame_passes_crc_and_bit_errors_fail_it() {
    let fs = frames();
    assert_eq!(fs.len(), 20);
    for f in &fs {
        assert_eq!(f.len(), FRAME_LEN);
        assert!(frame_ok(f));
        for pos in [1, 20, 60, 120, 129] {
            let mut g = f.clone();
            g[pos] ^= 0x02;
            assert!(!frame_ok(&g));
        }
    }
}

#[test]
fn frames_decode_to_the_sonde_on_the_pad() {
    let rs: Vec<_> = frames().iter().filter_map(|f| decode(f)).collect();
    assert_eq!(rs.len(), 20);
    let first = &rs[0];
    assert_eq!(first.kind, "mts01");
    assert_eq!(first.serial.as_deref(), Some("10010365"));
    assert_eq!(first.frame_num, Some(1251));
    assert_eq!(
        first.datetime,
        Utc.with_ymd_and_hms(2022, 11, 10, 20, 12, 27).single()
    );
    assert_eq!(first.battery_v, Some(4.8));
    let g = first.gps_pos.as_ref().unwrap();
    assert_eq!((g.lat, g.lon, g.alt_m), (40.923183, 29.302128, 125.0));
    assert_eq!(g.alt_ref, Some("msl"));
    // auto_rx reports 19.4 C for this frame (raw thermistor 7.25 kOhm).
    let t = first.temp_c.unwrap();
    assert!((t - 19.4).abs() < 0.05, "{t}");
    // Field 10: satellites used; fields 14-16 split them by GNSS system.
    assert_eq!(g.num_sv, Some(9));
    let x = first.extra.as_ref().unwrap();
    assert_eq!(x["sats_by_system"], serde_json::json!([5, 3, 1]));
    for (i, r) in rs.iter().enumerate() {
        assert_eq!(r.frame_num, Some(1251 + i as u32));
        let used = r.gps_pos.as_ref().unwrap().num_sv.unwrap();
        let split: u64 = r.extra.as_ref().unwrap()["sats_by_system"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_u64().unwrap())
            .sum();
        assert_eq!(split, used as u64);
        // A frame every 2 s.
        let dt = r.datetime.unwrap() - first.datetime.unwrap();
        assert_eq!(dt.num_seconds(), 2 * i as i64);
    }
}
