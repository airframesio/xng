//! DFM frame-accuracy test on real frames.
//!
//! `tests/data/dfm09_frames.txt` holds the first 150 demodulated frames
//! (`<frame index> <280 bits as hex>`) of the radiosonde_auto_rx test sample
//! `dfm09_96k_float.bin` (Graw DFM-09, serial 637797, Adelaide, 2019-02-10),
//! dumped with `examples/dfm_frames.rs`. Every frame passes all 33 Hamming
//! codewords, and the sample's published serial and location anchor the
//! decoded values.

use xng_mode_sonde::dfm::DfmDecoder;
use xng_mode_sonde::SondeReport;

fn reports() -> Vec<SondeReport> {
    let text = include_str!("data/dfm09_frames.txt");
    let mut dec = DfmDecoder::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let (idx, hex) = line.split_once(' ').unwrap();
        let bits: Vec<u8> = hex
            .chars()
            .flat_map(|c| {
                let n = c.to_digit(16).unwrap() as u8;
                (0..4).rev().map(move |k| (n >> k) & 1)
            })
            .collect();
        out.extend(dec.feed_frame_bits(&bits, idx.parse().unwrap()));
    }
    out
}

#[test]
fn every_frame_passes_hamming() {
    for line in include_str!("data/dfm09_frames.txt").lines() {
        let hex = line.split_once(' ').unwrap().1;
        let bits: Vec<u8> = hex
            .chars()
            .flat_map(|c| {
                let n = c.to_digit(16).unwrap() as u8;
                (0..4).rev().map(move |k| (n >> k) & 1)
            })
            .collect();
        let f = xng_mode_sonde::dfm::frame::decode_bits(&bits).unwrap();
        assert_eq!(f.conf.failed + f.dat1.failed + f.dat2.failed, 0, "{line}");
    }
}

#[test]
fn dfm09_reports() {
    let r = reports();
    assert_eq!(r.len(), REPORTS, "report count");
    // Every report is a full position at the launch site with the date.
    for x in &r {
        let g = x.gps_pos.as_ref().unwrap();
        assert!(
            (g.lat + 34.7207).abs() < 0.001 && (g.lon - 138.6928).abs() < 0.001,
            "{x:?}"
        );
        assert_eq!(x.kind, "dfm");
        assert_eq!(x.datetime.unwrap().date_naive().to_string(), "2019-02-10");
    }
    // The serial needs both halves twice; once known it stays.
    let first_serial = r.iter().position(|x| x.serial.is_some()).unwrap();
    assert!(r[first_serial..]
        .iter()
        .all(|x| x.serial.as_deref() == Some("637797")));
    assert!(r[first_serial..]
        .iter()
        .all(|x| x.subtype.as_deref() == Some("DFM09")));
    let last = r.last().unwrap();
    let d = last.details();
    assert_eq!(d["datetime"], LAST_TIME);
    assert_eq!(d["frame_num"], LAST_COUNTER);
    assert_eq!(d["gps_pos"]["num_sv"], LAST_SATS);
    assert_eq!(d["battery_v"], LAST_BATT);
}

// One report per second from 05:32:24 (the first full set) to 05:32:53,
// less the seconds whose cycle carried no packet 8 and the first set held
// back by the frame counter check.
const REPORTS: usize = 25;
const LAST_TIME: &str = "2019-02-10T05:32:53.000Z";
const LAST_COUNTER: u32 = 113;
const LAST_SATS: u32 = 6;
const LAST_BATT: f64 = 5.906;

#[test]
fn latitude_is_signed_fixed_point() {
    // Packet 2 of the last report, "EB4E0A7700002": 0xEB4E0A77 as i32 / 1e7.
    let lat = 0xEB4E_0A77u32 as i32 as f64 / 1e7;
    let r = reports();
    assert_eq!(r.last().unwrap().gps_pos.as_ref().unwrap().lat, lat);
}
