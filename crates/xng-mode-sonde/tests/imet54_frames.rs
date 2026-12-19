//! iMet-54 frame-accuracy test on real frames.
//!
//! `tests/data/imet54_frames.txt` holds the first 60 frames (hex, after
//! Hamming decoding) that `examples/sonde_file.rs` (`HEX=1`) decodes from
//! the radiosonde_auto_rx test sample `imet54_96k_float.bin`: iMet-54
//! 55064062 on the ground near Pretoria before launch. The full 240 s
//! sample gives 242 frames, every one passing the frame check.

use chrono::{NaiveDate, Timelike};
use xng_mode_sonde::imet54::{
    crc_ok, decode, housekeeping_fragment, Housekeeping, FRAME_BYTES, HOUSEKEEPING_FRAGMENTS,
    HOUSEKEEPING_MAX_AGE_S, SATELLITES_MAX_AGE_S,
};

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

#[test]
fn frames_carry_satellites_used_and_no_pressure_sensor() {
    for f in frames() {
        let r = decode(&f, NaiveDate::from_ymd_opt(2020, 1, 1), 0).unwrap();
        // No MS5607 on this sonde: both of its fields are zero.
        assert_eq!(r.pressure_hpa, None);
        assert_eq!(
            r.extra.as_ref().unwrap()["pressure_sensor_temp_c"],
            serde_json::Value::Null
        );
        let n = r.gps_pos.as_ref().unwrap().num_sv.unwrap();
        assert!((8..=9).contains(&n), "{n}");
    }
}

#[test]
fn housekeeping_block_repeats_every_eleven_frames() {
    let fs = frames();
    let idx: Vec<usize> = fs
        .iter()
        .map(|f| housekeeping_fragment(f).unwrap().0)
        .collect();
    // Indices 1, 2, ..., 10, 0, 1, ... from the first frame on.
    for (n, i) in idx.iter().enumerate() {
        assert_eq!(*i, (n + 1) % HOUSEKEEPING_FRAGMENTS, "frame {n}");
    }
    // Copies of a fragment agree (fragment 1 holds no live value).
    let ones: Vec<_> = fs
        .iter()
        .filter_map(|f| housekeeping_fragment(f).filter(|(i, _)| *i == 1))
        .collect();
    assert!(ones.len() >= 5 && ones.iter().all(|o| o.1 == ones[0].1));
}

#[test]
fn housekeeping_gives_battery_temperatures_and_satellites() {
    let mut hk = Housekeeping::default();
    let fs = frames();
    for (k, f) in fs[..10].iter().enumerate() {
        let (i, b) = housekeeping_fragment(f).unwrap();
        hk.add(i, b, k as f64);
    }
    // Fragments 1 to 10: everything but fragment 0 (which holds none of these).
    assert_eq!(hk.cpu_temp_c(), Some(18.83));
    assert_eq!(hk.battery_v(), Some(5.98));
    // Inside the housing, next to the 16.6 C air on the pad.
    assert_eq!(hk.inner_temp_c(), Some(17.0));
    let sats = hk.satellites().unwrap();
    assert_eq!(sats.len(), 16);
    // Exactly the 8 the main block counts are flagged as used, all GPS.
    let used: Vec<u8> = sats.iter().filter(|s| s.used).map(|s| s.prn).collect();
    assert_eq!(used, [16, 31, 22, 27, 26, 29, 32, 3]);
    assert!(sats
        .iter()
        .filter(|s| s.used)
        .all(|s| s.system() == Some("GPS") && s.cn0_db >= 30));
    // An SBAS satellite and GLONASS ones listed but not used.
    assert!(sats
        .iter()
        .any(|s| s.prn == 40 && s.system() == Some("SBAS") && !s.used));
    assert!(sats
        .iter()
        .any(|s| s.system() == Some("GLONASS") && s.cn0_db == 0));
}

#[test]
fn reports_carry_the_housekeeping_values() {
    let mut hk = Housekeeping::default();
    let mut last = None;
    for (k, f) in frames().iter().enumerate() {
        let mut r = decode(f, NaiveDate::from_ymd_opt(2020, 1, 1), 0).unwrap();
        let (i, b) = housekeeping_fragment(f).unwrap();
        hk.add(i, b, k as f64);
        hk.apply(&mut r);
        // Each list comes from one cycle: no satellite twice.
        if let Some(sats) = r.extra.as_ref().unwrap()["satellites"].as_array() {
            let mut prns: Vec<u64> = sats.iter().map(|s| s["prn"].as_u64().unwrap()).collect();
            prns.sort();
            prns.dedup();
            assert_eq!(prns.len(), sats.len(), "frame {k}");
        }
        last = Some(r);
    }
    let r = last.unwrap();
    assert_eq!(r.battery_v, Some(5.98));
    let x = r.extra.unwrap();
    assert_eq!(x["cpu_temp_c"], 18.83);
    assert_eq!(x["inner_temp_c"], 17.0);
    assert!((17..=19).contains(&x["sats_visible"].as_u64().unwrap()));
    assert_eq!(x["satellites"][0]["prn"], 16);
    assert_eq!(x["satellites"][0]["system"], "GPS");
}

#[test]
fn housekeeping_values_age_out() {
    let fs = frames();
    let mut hk = Housekeeping::default();
    for (k, f) in fs[..10].iter().enumerate() {
        let (i, b) = housekeeping_fragment(f).unwrap();
        hk.add(i, b, k as f64);
    }
    assert!(hk.battery_v().is_some() && hk.satellites().is_some());
    // Reception stops: old values are not passed off as current.
    hk.tick(9.0 + HOUSEKEEPING_MAX_AGE_S + 1.0);
    assert_eq!(hk.battery_v(), None);
    assert_eq!(hk.cpu_temp_c(), None);
    assert!(hk.satellites().is_some());
    hk.tick(9.0 + SATELLITES_MAX_AGE_S + 1.0);
    assert!(hk.satellites().is_none());
}

#[test]
fn satellites_need_a_whole_cycle() {
    let fs = frames();
    let mut hk = Housekeeping::default();
    // Fragments 1 to 10 with fragment 6 missing: no list yet.
    for (k, f) in fs[..10].iter().enumerate() {
        let (i, b) = housekeeping_fragment(f).unwrap();
        if i != 6 {
            hk.add(i, b, k as f64);
        }
    }
    assert!(hk.satellites().is_none());
    assert_eq!(hk.battery_v(), Some(5.98));
}

#[test]
fn satellites_never_join_cycles_across_a_gap() {
    let fs = frames();
    let mut hk = Housekeeping::default();
    // Fragments 2 to 5, then 12 frames lost, then 6 to 10 of a later
    // cycle: the index rises, but the two halves are 11 s apart.
    for k in (1..5).chain(16..21) {
        let (i, b) = housekeeping_fragment(&fs[k]).unwrap();
        hk.add(i, b, k as f64);
    }
    assert!(hk.satellites().is_none());
    // The whole next cycle gives a list again.
    for (k, f) in fs.iter().enumerate().take(32).skip(21) {
        let (i, b) = housekeeping_fragment(f).unwrap();
        hk.add(i, b, k as f64);
    }
    assert!(hk.satellites().is_some());
}
