//! CF-06 (600 bit/s) frame test on real frames.
//!
//! `tests/data/cf06_frames.txt` holds 60 CRC-checked frames (payload and
//! CRC, hex) that the channel decoder finds in `CF06_203049_403100kHz_48k_90s`
//! (90 s of off-air IQ, 48 kS/s int16, of CF06-203049 launched from Brest,
//! Belarus on 2026-06-12, published with github.com/LY5AT/cf06-radiosonde;
//! xng-corpus `iq/sonde/sonde_cf06_600bd_48k.cs16.gz`). The whole capture
//! gives 87 frames, every second from counter 8625 to 8711; the decoder
//! published with it finds 58, and the positions, times and velocities of
//! the frames both find agree.

use chrono::NaiveDate;
use xng_mode_sonde::cf06::{decode, frame_ok};

fn frames() -> Vec<Vec<u8>> {
    include_str!("data/cf06_frames.txt")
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
fn every_frame_passes_its_crc() {
    let fs = frames();
    assert_eq!(fs.len(), 60);
    assert!(fs.iter().all(|f| frame_ok(f)));
}

#[test]
fn frames_match_the_published_telemetry() {
    let day = NaiveDate::from_ymd_opt(2026, 6, 12);
    let rs: Vec<_> = frames().iter().map(|f| decode(f, day).unwrap()).collect();
    assert!(rs.iter().all(|r| r.serial.as_deref() == Some("203049")));
    // First frame, as the published decoder gives it: 13:06:43, 52.64929 N
    // 23.49889 E, 18104 m, 2.66 m/s toward 355°, -15.72 m/s.
    let r = &rs[0];
    assert_eq!(r.frame_num, Some(8625));
    assert_eq!(
        r.datetime.unwrap().to_rfc3339(),
        "2026-06-12T13:06:43+00:00"
    );
    let p = r.gps_pos.as_ref().unwrap();
    assert!((p.lat - 52.64929).abs() < 1e-5 && (p.lon - 23.49889).abs() < 1e-5);
    assert_eq!(p.alt_m, 18104.0);
    assert_eq!(p.climb_ms, Some(-15.72));
    assert!((p.speed_ms.unwrap() - 2.66).abs() < 0.01);
    assert!((p.course_deg.unwrap() - 355.0).abs() < 0.1);
    // Descending after burst, one frame a second.
    for w in rs.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        let dn = b.frame_num.unwrap() - a.frame_num.unwrap();
        let dt = (b.datetime.unwrap() - a.datetime.unwrap()).num_seconds();
        assert_eq!(dn as i64, dt);
        assert!(b.gps_pos.as_ref().unwrap().alt_m < a.gps_pos.as_ref().unwrap().alt_m);
    }
}
