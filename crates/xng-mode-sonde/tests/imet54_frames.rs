//! iMet-54 frame-accuracy test on real frames.
//!
//! `tests/data/imet54_frames.txt` holds the first 60 frames (hex, after
//! Hamming decoding) that `examples/sonde_file.rs` (`HEX=1`) decodes from
//! the radiosonde_auto_rx test sample `imet54_96k_float.bin`: iMet-54
//! 55064062 on the ground near Pretoria before launch. The full 240 s
//! sample gives 242 frames, every one passing the frame check.

use chrono::{NaiveDate, Timelike};
use xng_mode_sonde::imet54::{crc_ok, decode, FRAME_BYTES};

fn frames() -> Vec<Vec<u8>> {
    include_str!("data/imet54_frames.txt")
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
fn every_frame_passes_the_check_and_bit_errors_fail_it() {
    let fs = frames();
    assert_eq!(fs.len(), 60);
    for f in &fs {
        assert_eq!(f.len(), FRAME_BYTES);
        assert!(crc_ok(f));
        // A single flipped bit anywhere the check covers is caught.
        for pos in [0, 5, 0x10, 0x1C, 0x2A, 0x33, 0x50, 0x63, 0x66] {
            let mut g = f.clone();
            g[pos] ^= 0x10;
            assert!(!crc_ok(&g), "flip at {pos:#x} not caught");
        }
    }
}

#[test]
fn frames_decode_to_the_sonde_on_the_pad() {
    let date = NaiveDate::from_ymd_opt(2020, 1, 1);
    let rs: Vec<_> = frames().iter().filter_map(|f| decode(f, date, 0)).collect();
    assert_eq!(rs.len(), 60);
    let first = &rs[0];
    assert_eq!(first.kind, "imet54");
    assert_eq!(first.serial.as_deref(), Some("55064062"));
    assert_eq!(first.subtype.as_deref(), Some("iMet-54"));
    let t = first.datetime.unwrap();
    assert_eq!((t.hour(), t.minute(), t.second()), (23, 58, 0));
    let g = first.gps_pos.as_ref().unwrap();
    assert_eq!((g.lat, g.lon, g.alt_m), (-25.903097, 28.33487, 1517.8));
    assert_eq!(g.alt_ref, Some("msl"));
    assert_eq!(first.temp_c, Some(16.6));
    for r in &rs {
        assert_eq!(r.serial, first.serial);
        let g = r.gps_pos.as_ref().unwrap();
        assert!((g.lat + 25.9031).abs() < 1e-4 && (g.lon - 28.3349).abs() < 1e-4);
        assert!((16.0..17.5).contains(&r.temp_c.unwrap()), "{r:?}");
        if let Some(h) = r.humidity_pct {
            assert!((0.0..=100.0).contains(&h));
        }
    }
    // One frame a second.
    for w in rs.windows(2) {
        let dt = w[1].datetime.unwrap() - w[0].datetime.unwrap();
        assert!((1..=3).contains(&dt.num_seconds()), "{dt}");
    }
}
