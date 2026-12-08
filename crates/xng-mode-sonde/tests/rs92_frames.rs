//! RS92 frame test on real frames.
//!
//! `tests/data/rs92_frames.txt` holds the 119 frames (header to parity,
//! hex, after Reed-Solomon) the channel decoder finds in radiosonde_auto_rx's
//! `rs92_96k_float.bin` (RS92-SGP M2513116 on the ground before launch;
//! xng-corpus `sonde-samples-v2`). auto_rx reports 120 packets for it. The
//! sonde has no satellites locked yet, so the frames carry no position.

use chrono::{TimeZone, Utc};
use xng_mode_sonde::rs::Rs41Rs;
use xng_mode_sonde::rs92::{correct, frame_ok, Rs92Decoder};

fn frames() -> Vec<Vec<u8>> {
    include_str!("data/rs92_frames.txt")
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
fn every_frame_checks() {
    let fs = frames();
    assert_eq!(fs.len(), 119);
    let rs = Rs41Rs::new();
    for f in &fs {
        assert!(frame_ok(f));
        let mut g = f.clone();
        assert_eq!(correct(&rs, &mut g, &[]), Some(0));
    }
}

#[test]
fn frames_give_serial_frequency_and_weather() {
    let mut d = Rs92Decoder::new();
    d.now = Some(Utc.with_ymd_and_hms(2026, 12, 8, 0, 0, 0).unwrap());
    let rs: Vec<_> = frames()
        .iter()
        .map(|f| d.handle_frame(f, 0).unwrap())
        .collect();
    assert!(rs.iter().all(|r| r.serial.as_deref() == Some("M2513116")));
    let nums: Vec<u32> = rs.iter().map(|r| r.frame_num.unwrap()).collect();
    assert_eq!(nums, (174..=292).collect::<Vec<_>>());
    // The 32 calibration fragments are all in by the 40th frame; from then
    // on every frame has temperature, humidity and pressure.
    let first = rs.iter().position(|r| r.temp_c.is_some()).unwrap();
    assert!(first <= 40, "{first}");
    for r in &rs[first..] {
        let (t, h, p) = (
            r.temp_c.unwrap(),
            r.humidity_pct.unwrap(),
            r.pressure_hpa.unwrap(),
        );
        assert!((25.0..28.0).contains(&t), "{t}");
        assert!((35.0..45.0).contains(&h), "{h}");
        assert!((1000.0..1005.0).contains(&p), "{p}");
    }
    let last = rs.last().unwrap();
    assert_eq!(last.extra.as_ref().unwrap()["freq_mhz"], 401.49);
    assert!(last.gps_pos.is_none());
}
