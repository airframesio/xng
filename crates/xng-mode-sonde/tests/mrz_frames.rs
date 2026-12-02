//! MRZ-H1 frame-accuracy test on real frames.
//!
//! `tests/data/mrz_frames.txt` holds the 28 frames (hex, first good copy of
//! each 2-second frame) that `examples/sonde_file.rs` (`HEX=1`) decodes from
//! the radiosonde_auto_rx test sample `mrz_96k_float.bin`: MRZ-H1
//! 5667-39155 in flight near Kaliningrad on 2021-02-22, 12:17:16 to
//! 12:18:14 UTC. The two frames sent at 12:18:00 and 12:18:02, while the
//! signal fades, are not received.

use chrono::{Datelike, Timelike};
use xng_mode_sonde::mrz::{crc_len, MrzDecoder};

fn frames() -> Vec<Vec<u8>> {
    include_str!("data/mrz_frames.txt")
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
    assert_eq!(fs.len(), 28);
    for f in &fs {
        assert_eq!(crc_len(f), Some(45));
        for pos in [3, 4, 10, 30, 47] {
            let mut g = f.clone();
            g[pos] ^= 0x04;
            assert_eq!(crc_len(&g), None);
        }
    }
}

#[test]
fn frames_decode_to_the_flight() {
    let mut d = MrzDecoder::new();
    let rs: Vec<_> = frames().iter().filter_map(|f| d.handle_frame(f)).collect();
    assert_eq!(rs.len(), 28);
    // The serial needs configuration slots 12 and 13, sent at 12:17:28 and
    // 12:17:30; the date (slot 15) at 12:17:34.
    assert!(rs[..7].iter().all(|r| r.serial.is_none()));
    assert!(rs[7..]
        .iter()
        .all(|r| r.serial.as_deref() == Some("5667-39155")));
    let last = rs.last().unwrap();
    let t = last.datetime.unwrap();
    assert_eq!((t.year(), t.month(), t.day()), (2021, 2, 22));
    assert_eq!((t.hour(), t.minute(), t.second()), (12, 18, 14));
    let mut alt = 0.0;
    for r in &rs {
        assert_eq!(r.kind, "mrz");
        let g = r.gps_pos.as_ref().unwrap();
        assert!(
            (g.lat - 54.683).abs() < 0.01 && (g.lon - 21.215).abs() < 0.01,
            "{r:?}"
        );
        assert_eq!(g.alt_ref, Some("ellipsoid"));
        // Climbing through 14 km at about 5 m/s.
        assert!(g.alt_m > alt && (14_000.0..14_400.0).contains(&g.alt_m));
        alt = g.alt_m;
        assert!((2.0..9.0).contains(&g.climb_ms.unwrap()));
        assert!((19..=21).contains(&g.num_sv.unwrap()));
        assert!((-62.0..-59.0).contains(&r.temp_c.unwrap()));
        assert!((14.0..17.0).contains(&r.humidity_pct.unwrap()));
    }
    let first = &rs[0].gps_pos.as_ref().unwrap();
    assert_eq!(
        (first.lat, first.lon, first.alt_m),
        (54.68448, 21.211836, 14028.15)
    );
}
