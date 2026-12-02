//! iMet-4 packet-accuracy test on real packets.
//!
//! `tests/data/imet4_packets.txt` holds the last 60 CRC-checked packets
//! (hex) that `examples/imet_packets.rs` decodes from the
//! radiosonde_auto_rx test sample `imet4_96k_float.bin` (an iMet-4 at the
//! Adelaide launch site; its GPS gets a fix in the last 9 seconds). The full
//! sample gives 119 GPS and 119 PTU packets (published as 119 packets).

use chrono::NaiveDate;
use xng_mode_sonde::imet::{crc16, ImetDecoder};

fn packets() -> Vec<Vec<u8>> {
    include_str!("data/imet4_packets.txt")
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
fn every_packet_passes_crc() {
    for p in packets() {
        let n = p.len();
        assert_eq!(crc16(&p[..n - 2]), u16::from_be_bytes([p[n - 2], p[n - 1]]));
        assert!(matches!((p[1], n), (0x02, 18) | (0x04, 20)));
    }
}

#[test]
fn reports_pair_gps_with_ptu() {
    let mut d = ImetDecoder::new(96_000.0);
    d.date = NaiveDate::from_ymd_opt(2020, 1, 1);
    let rs: Vec<_> = packets()
        .iter()
        .filter_map(|p| d.handle_packet(p))
        .collect();
    assert_eq!(rs.len(), 30);
    // Before the first fix the receiver sends 0 satellites and a stale
    // position; no position is reported then.
    let fixed: Vec<_> = rs.iter().filter(|r| r.gps_pos.is_some()).collect();
    assert_eq!(fixed.len(), 9);
    for r in &fixed {
        let g = r.gps_pos.as_ref().unwrap();
        assert!(
            (g.lat + 34.7208).abs() < 0.001 && (g.lon - 138.6928).abs() < 0.001,
            "{r:?}"
        );
    }
    let d1 = fixed[0].details();
    assert_eq!(d1["imet4"]["time_of_day"], "05:39:36");
    assert_eq!(d1["gps_pos"]["num_sv"], 4);
    assert_eq!(d1["gps_pos"]["alt_m"], 85.0);
    // The PTU packet just before it (0104B8005887014E0A6E0F3B...): number
    // 184, 1001.84 hPa, 26.38 C, 39.5 %RH, 5.9 V.
    assert_eq!(d1["frame_num"], 184);
    assert_eq!(d1["pressure_hpa"], 1001.84);
    assert_eq!(d1["temp_c"], 26.38);
    assert_eq!(d1["humidity_pct"], 39.5);
    assert_eq!(d1["battery_v"], 5.9);
    // One report per second.
    for w in rs.windows(2) {
        assert_eq!(
            (w[1].datetime.unwrap() - w[0].datetime.unwrap()).num_seconds(),
            1
        );
    }
}
