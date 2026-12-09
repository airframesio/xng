//! LMS6 frame-accuracy test on real frames.
//!
//! `tests/data/lms6_frames.txt` holds the first 40 data frames (hex, after
//! Viterbi and Reed-Solomon decoding) that `examples/sonde_file.rs`
//! (`HEX=1`) decodes from the radiosonde_auto_rx test sample
//! `lms6-400_96k_float.bin`: LMS6 8097164 on the ground before launch. The
//! full 120 s sample gives 120 frames, counters 404 to 523 with none missing.

use chrono::{Duration, TimeZone, Timelike, Utc};
use xng_mode_sonde::lms6::{decode, frame_ok, FRAME_LEN};

fn frames() -> Vec<Vec<u8>> {
    include_str!("data/lms6_frames.txt")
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
    assert_eq!(fs.len(), 40);
    for f in &fs {
        assert_eq!(f.len(), FRAME_LEN);
        assert!(frame_ok(f));
        for pos in [4, 10, 20, 100, 220] {
            let mut g = f.clone();
            g[pos] ^= 0x01;
            assert!(!frame_ok(&g));
        }
    }
}

#[test]
fn frames_decode_to_the_sonde_on_the_pad() {
    let now = Utc.with_ymd_and_hms(2026, 12, 2, 8, 0, 0).unwrap();
    let rs: Vec<_> = frames().iter().filter_map(|f| decode(f, now, 0)).collect();
    assert_eq!(rs.len(), 40);
    let first = &rs[0];
    assert_eq!(first.kind, "lms6");
    assert_eq!(first.serial.as_deref(), Some("8097164"));
    assert_eq!(first.subtype.as_deref(), Some("LMS6-403"));
    assert_eq!(first.frame_num, Some(404));
    // Time of week 267258.996 s GPS = Wednesday 02:14:18.996 GPS.
    let t = first.datetime.unwrap();
    assert_eq!((t.hour(), t.minute(), t.second()), (2, 14, 0));
    let g = first.gps_pos.as_ref().unwrap();
    assert_eq!((g.lat, g.lon, g.alt_m), (37.777953, -77.609276, 80.03));
    assert_eq!(g.alt_ref, Some("ellipsoid"));
    for (i, r) in rs.iter().enumerate() {
        assert_eq!(r.frame_num, Some(404 + i as u32));
        assert_eq!(r.serial, first.serial);
        let g = r.gps_pos.as_ref().unwrap();
        assert!((g.lat - 37.778).abs() < 0.001 && (g.lon + 77.6093).abs() < 0.001);
        assert!(g.speed_ms.unwrap() < 2.0, "{r:?}");
    }
    // One frame a second.
    for w in rs.windows(2) {
        let dt = w[1].datetime.unwrap() - w[0].datetime.unwrap();
        assert!(
            (dt - Duration::seconds(1)).num_milliseconds().abs() < 20,
            "{dt}"
        );
    }
}
