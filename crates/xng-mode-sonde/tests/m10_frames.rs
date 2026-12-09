//! M10 / M20 frame-accuracy tests on real frames.
//!
//! `tests/data/m10_frames.txt` and `m20_frames.txt` hold the first 40
//! checksum-verified frames (hex, length byte to checksum) that
//! `examples/sonde_file.rs` (`HEX=1`) demodulates from the
//! radiosonde_auto_rx test samples `m10_96k_float.bin` (an M10 before its
//! first GPS fix) and `m20_96k_float.bin` (an M20 at the Adelaide launch
//! site, 2022-07-23).

use xng_mode_sonde::m10;

fn frames(text: &str) -> Vec<Vec<u8>> {
    text.lines()
        .map(|l| {
            (0..l.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&l[i..i + 2], 16).unwrap())
                .collect()
        })
        .collect()
}

#[test]
fn m10_frames_pass_checksum_and_decode() {
    let fs = frames(include_str!("data/m10_frames.txt"));
    assert_eq!(fs.len(), 40);
    for f in &fs {
        assert_eq!(f[0], 0x64);
        assert_eq!(f[1], 0x9F);
        assert_eq!(m10::check_frame(f), Some(0x63));
        let r = m10::decode(f).unwrap();
        assert_eq!(r.kind, "m10");
        assert_eq!(r.serial.as_deref(), Some("803-2-10732"));
        // No fix yet: the receiver flags the fix invalid, so no position or
        // time is reported.
        assert!(r.gps_pos.is_none() && r.datetime.is_none());
        assert!(r.crc_ok);
    }
}

#[test]
fn m10_corrupted_frame_fails_checksum() {
    let mut f = frames(include_str!("data/m10_frames.txt")).remove(0);
    f[0x20] ^= 0x10;
    assert_eq!(m10::check_frame(&f), None);
    assert!(m10::decode(&f).is_none());
}

#[test]
fn m20_frames_decode() {
    let fs = frames(include_str!("data/m20_frames.txt"));
    assert_eq!(fs.len(), 40);
    let rs: Vec<_> = fs.iter().map(|f| m10::decode(f).unwrap()).collect();
    for (i, r) in rs.iter().enumerate() {
        assert_eq!(r.kind, "m20");
        assert_eq!(r.serial.as_deref(), Some("911-2-00269"));
        let g = r.gps_pos.as_ref().unwrap();
        assert!((g.lat + 34.7208).abs() < 0.001 && (g.lon - 138.6928).abs() < 0.001);
        // One frame per second: counter and GPS time step together.
        if i > 0 {
            let dt = r.datetime.unwrap() - rs[i - 1].datetime.unwrap();
            let dc = (r.frame_num.unwrap() + 256 - rs[i - 1].frame_num.unwrap()) % 256;
            assert_eq!(dt.num_seconds(), dc as i64);
        }
    }
    let d = rs[0].details();
    assert_eq!(d["datetime"], "2022-07-23T01:17:46.000Z");
    assert_eq!(d["frame_num"], 75);
    assert_eq!(d["gps_pos"]["lat"], -34.720785);
    assert_eq!(d["gps_pos"]["lon"], 138.692757);
    assert_eq!(d["gps_pos"]["alt_m"], 92.9);
    assert_eq!(d["m20"]["gps_time"]["week"], 2219);
}

#[test]
fn m10_weather() {
    // Ground before launch: about 23.6 C. The humidity sensor reads 50 %
    // at its own 22.7 C, which is about 48 % at the air temperature.
    for f in frames(include_str!("data/m10_frames.txt")) {
        let r = m10::decode(&f).unwrap();
        let t = r.temp_c.unwrap();
        let rh = r.humidity_pct.unwrap();
        assert!((t - 23.6).abs() < 0.3, "{t}");
        assert!((rh - 48.0).abs() < 4.0, "{rh}");
        assert!(r.pressure_hpa.is_none());
        let b = r.battery_v.unwrap();
        assert!((5.0..7.0).contains(&b), "{b}");
    }
}

#[test]
fn m20_weather() {
    // Adelaide launch site, 2022-07-23: about 20 C, 63 %, 1010.5 hPa (a
    // plausible surface pressure there; no station report was checked).
    for f in frames(include_str!("data/m20_frames.txt")) {
        let r = m10::decode(&f).unwrap();
        let t = r.temp_c.unwrap();
        let rh = r.humidity_pct.unwrap();
        let p = r.pressure_hpa.unwrap();
        assert!((t - 19.8).abs() < 0.5, "{t}");
        assert!((rh - 63.0).abs() < 1.0, "{rh}");
        assert!((p - 1010.5).abs() < 0.5, "{p}");
    }
}
