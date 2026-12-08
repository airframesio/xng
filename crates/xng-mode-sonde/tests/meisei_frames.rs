//! Meisei iMS-100 and RS-11G subframe tests on real frames.
//!
//! `tests/data/meisei_ims100.txt` and `meisei_rs11g.txt` hold the decoded
//! subframes (`A <chip> <fixes> <hex>` / `B <counter> <fixes> <hex>`: bits
//! corrected per block and the 24 data bytes after BCH) of one minute of the radiosonde_auto_rx sample recordings
//! (airframesio/xng-corpus `sonde-samples-v2`, Meisei folder): iMS-100
//! 2104772 from 11:36:08 and RS-11G 7136399 from 11:38:08 UTC on
//! 2023-02-17, both launched near Tsukuba, Japan. auto_rx's logs of the
//! same flights are the expected values. Dump them again with
//! `MEISEI_IQ=<file> MEISEI_SECONDS=60 cargo test -p xng-mode-sonde --test
//! meisei_frames -- --ignored --nocapture` (48 kS/s cs16).

use chrono::{TimeZone, Utc};
use xng_mode_sonde::meisei::MeiseiDecoder;
use xng_mode_sonde::SondeReport;

fn replay(text: &str) -> Vec<SondeReport> {
    let mut d = MeiseiDecoder::new();
    d.now = Some(Utc.with_ymd_and_hms(2026, 12, 2, 0, 0, 0).unwrap());
    let mut out = Vec::new();
    for l in text.lines() {
        let mut it = l.split(' ');
        let (kind, n, fixes, hex) = (
            it.next().unwrap(),
            it.next().unwrap().parse::<u64>().unwrap(),
            it.next().unwrap(),
            it.next().unwrap(),
        );
        let mut fixed = [0u32; 6];
        for (f, c) in fixed.iter_mut().zip(fixes.bytes()) {
            *f = (c - b'0') as u32;
        }
        let mut b = [0u8; 24];
        for (i, v) in b.iter_mut().enumerate() {
            *v = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
        }
        if kind == "A" {
            d.handle_first(n, &b, fixed);
        } else {
            out.extend(d.handle_second(n as u16, &b, fixed));
        }
    }
    out
}

fn find(rs: &[SondeReport], frame: u32) -> &SondeReport {
    rs.iter().find(|r| r.frame_num == Some(frame)).unwrap()
}

#[test]
fn ims100_matches_auto_rx() {
    let rs = replay(include_str!("data/meisei_ims100.txt"));
    assert!(rs.len() >= 20, "{}", rs.len());
    // auto_rx: 2023-02-17T11:36:31Z IMS100-2104772 frame 10646
    // 36.06137 140.12561 1585.5 m, 4.1 m/s, 179.2 deg.
    let r = find(&rs, 10646);
    assert_eq!(r.kind, "ims100");
    assert_eq!(r.subtype.as_deref(), Some("iMS-100"));
    let g = r.gps_pos.as_ref().unwrap();
    assert!((g.lat - 36.06137).abs() < 1e-5 && (g.lon - 140.12561).abs() < 1e-5);
    assert_eq!(g.alt_m, 1585.5);
    assert!((g.speed_ms.unwrap() - 4.1).abs() < 0.05);
    assert_eq!(g.course_deg, Some(179.2));
    assert_eq!(
        r.datetime,
        Some(Utc.with_ymd_and_hms(2023, 2, 17, 11, 36, 31).unwrap())
    );
    // The serial needs configuration slot 0, 16, 32 or 48.
    let last = rs.last().unwrap();
    assert_eq!(last.serial.as_deref(), Some("2104772"));
    for r in &rs {
        let g = r.gps_pos.as_ref().unwrap();
        assert!(
            (g.lat - 36.06).abs() < 0.01 && (g.lon - 140.13).abs() < 0.01,
            "{r:?}"
        );
    }
}

#[test]
fn rs11g_matches_auto_rx() {
    let rs = replay(include_str!("data/meisei_rs11g.txt"));
    assert!(rs.len() >= 20, "{}", rs.len());
    // auto_rx: 2023-02-17T11:38:39Z RS11G-7136399 frame 6388
    // 36.05678 140.13951 2211.0 m, 15.9 m/s, 113.5 deg, climb 5.2 m/s.
    let r = find(&rs, 6388);
    assert_eq!(r.kind, "rs11g");
    let g = r.gps_pos.as_ref().unwrap();
    assert!((g.lat - 36.05678).abs() < 1e-5 && (g.lon - 140.13951).abs() < 1e-5);
    assert_eq!(g.alt_m, 2211.03);
    assert_eq!(g.speed_ms, Some(15.87));
    assert_eq!(g.course_deg, Some(113.45));
    assert_eq!(g.climb_ms, Some(5.17));
    assert_eq!(
        r.datetime,
        Some(Utc.with_ymd_and_hms(2023, 2, 17, 11, 38, 39).unwrap())
    );
    assert_eq!(rs.last().unwrap().serial.as_deref(), Some("7136399"));
}

/// Dump the subframes of a recording (see the module docs).
#[test]
#[ignore]
fn dump_subframes() {
    use num_complex::Complex;
    use std::io::Read;
    let path = std::env::var("MEISEI_IQ").expect("MEISEI_IQ");
    let secs: usize = std::env::var("MEISEI_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let mut f = std::fs::File::open(path).unwrap();
    let mut buf = vec![0u8; 48_000 * 4 * secs];
    f.read_exact(&mut buf).unwrap();
    let iq: Vec<Complex<f32>> = buf
        .chunks_exact(4)
        .map(|c| {
            let v = |k: usize| i16::from_le_bytes([c[k], c[k + 1]]) as f32 / 32768.0;
            Complex::new(v(0), v(2))
        })
        .collect();
    let dev: f64 = std::env::var("MEISEI_DEV")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3600.0);
    let mut tracker = xng_mode_sonde::narrow::CarrierTracker::new(48_000.0);
    let mut mixer = xng_mode_sonde::narrow::Mixer::new(48_000.0);
    let mut fir = xng_mode_sonde::narrow::Fir::new(48_000.0, 5_200.0, 1);
    let mut det = xng_mode_sonde::narrow::ToneDetector::new(48_000.0, dev, 2400.0);
    let mut slicer = xng_mode_sonde::fsk::SymbolSlicer::new(48_000.0, 2400.0);
    let mut d = MeiseiDecoder::new();
    d.tap = Some(Vec::new());
    for chunk in iq.chunks(4800) {
        let mut mixed = Vec::new();
        for &x in chunk {
            tracker.push(x);
            mixed.push(mixer.mix(x));
        }
        mixer.set(tracker.carrier_hz());
        let (mut band, mut tones, mut chips) = (Vec::new(), Vec::new(), Vec::new());
        fir.process(&mixed, &mut band);
        det.process(&band, &mut tones);
        slicer.process(&tones, &mut chips);
        d.process(&chips);
    }
    for l in d.tap.unwrap() {
        println!("{l}");
    }
}

#[test]
fn weather_matches_auto_rx() {
    // auto_rx: iMS-100 11:36:31 humidity 48.4 % (temperature not yet: its
    // table slots come later in the rotation).
    let rs = replay(include_str!("data/meisei_ims100.txt"));
    let r = find(&rs, 10646);
    assert!((r.humidity_pct.unwrap() - 48.4).abs() < 0.06);
    assert_eq!(r.temp_c, None);
    // auto_rx: RS-11G 11:39:08 -4.5 °C, 19.2 %; 11:38:39 29.6 %.
    let rs = replay(include_str!("data/meisei_rs11g.txt"));
    let r = find(&rs, 6446);
    assert!((r.temp_c.unwrap() + 4.5).abs() < 0.05);
    assert!((r.humidity_pct.unwrap() - 19.2).abs() < 0.05);
    assert!((find(&rs, 6388).humidity_pct.unwrap() - 29.6).abs() < 0.05);
}
