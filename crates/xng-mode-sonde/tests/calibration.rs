//! Calibrated RS41 weather on a real flight.
//!
//! Fixture: RS41-SG N3920808 on the ground near Adelaide, 2019-02-10
//! 05:17-05:19 UTC, from the radiosonde_auto_rx decoder test recording
//! (xng-corpus `iq/sonde/sonde_96k.cf32`). The calibration table is the 51
//! fragments xng collected from that capture (its CRC passes), and the raw
//! PTU counts are three of its frames. The expected values were checked
//! against an independent implementation of the published conversion
//! (sondedump, MIT): temperature within 0.005 C, humidity within 0.07
//! percent (the pressure correction sondedump leaves out).

use xng_mode_sonde::calib::{CalibrationTable, FRAGMENTS};
use xng_mode_sonde::frame::Rs41Frame;
use xng_mode_sonde::{ptu, Rs41Session, StatusInfo};

const TABLE_HEX: [&str; 26] = [
    "5e6e803e0300000e00000000004e33393230383038f54e000058021205b43ca4",
    "06148732000000ffff0000010003c113e8030004000700bf0291b3000600803b",
    "44008089440000000000003c422ae973c35f28403ebb9209374a01a43f8e144a",
    "be18a31e3c000000000000000000000000000000008ec43042ef9ea240e17929",
    "bb52980fc05fc41e41c39f67c0e96b5942339abac28ed24e42c37b1b42f86f51",
    "43f037bdc3a8c51241933d9c41eb41164314e816c345288cc3094b36434ff64a",
    "456f3a7f45869169c3f1afac438d3748437b1fc2c3871a62c50000000054d761",
    "43f40c69c3000000000000000000000000000000008920bac200000000000000",
    "0000000000000000000000000000000000000000000000000000000000000000",
    "00000000002ae973c35f28403ebb920937f853ab3f50a20ebc66e0393c000000",
    "000000000000000000000000000000000000ffffffc6009d9230420000000000",
    "cdcccc3dbdff4bbf47499ebd6636b1335b398bb71b8af13900e0aa44f085493c",
    "0000003f000090400000a03f000000003333333f68912d3f0000803f00000000",
    "00000000e6967e3f97829bb8aa392330e416cd29b5265aa2fdeb021aec51383e",
    "3333333f00000000000000000000000000000000000000000000000000000000",
    "f67f74403b3682bfe52f983d00010001c1da05be0185b83e0000004068b1b141",
    "a2d9b14100004040ffffffc6ffffffc6ffffffc6ffffffc6525334312d534700",
    "000052534d343132000000004e32373332343334003030303030303030303000",
    "00000030303030303030300000812300001a02000239c5b53fa9000000000000",
    "0000000000000000000000000000000000000000000000000000000000000000",
    "0000000000000000000000000000000000000000000000000000000000000000",
    "000000000000d5caa43d5da365397f872239000000000000000009feb7bcc896",
    "e53e31991abf12dada3eb68468c167555742d6c5aac1849ec7c1fdbc3e411e16",
    "4cc27cb88b41bb32f44100000000000000000000000000000000030001001400",
    "c80046003c0005003c0018019e62d5b86c9c07b1003c88770000000000000000",
    "ffff4e010000000020262d0102050000",
];

fn table_bytes() -> Vec<u8> {
    let h: String = TABLE_HEX.concat();
    (0..h.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap())
        .collect()
}

fn table() -> CalibrationTable {
    let b = table_bytes();
    let mut t = CalibrationTable::new();
    for i in 0..FRAGMENTS {
        t.ingest(i as u8, b[i * 16..i * 16 + 16].try_into().unwrap());
    }
    t
}

fn close(a: f64, b: f64, eps: f64) {
    assert!((a - b).abs() <= eps, "{a} not within {eps} of {b}");
}

type Case = ([u32; 12], f64, f64, f64, f64, f64);

/// (raw PTU counts, GPS altitude m, temp C, RH percent, humidity sensor
/// temp C, dew point C)
const FRAMES: [Case; 3] = [
    (
        [
            185340, 132427, 192052, 546622, 478179, 546344, 180474, 132428, 192053, 0, 0, 0,
        ],
        80.14,
        26.30,
        38.47,
        30.96,
        11.04,
    ),
    (
        [
            185226, 132427, 192049, 546641, 478160, 546328, 180351, 132428, 192048, 0, 0, 0,
        ],
        71.96,
        26.12,
        38.81,
        30.76,
        11.01,
    ),
    (
        [
            185276, 132426, 192045, 546556, 478155, 546304, 180479, 132427, 192046, 0, 0, 0,
        ],
        68.98,
        26.21,
        38.44,
        30.97,
        10.95,
    ),
];

#[test]
fn table_identity() {
    let t = table();
    assert!(t.crc_ok(), "table CRC");
    assert_eq!(t.received(), FRAGMENTS);
    assert_eq!(t.variant().as_deref(), Some("RS41-SG"));
    assert_eq!(t.has_pressure_sensor(), Some(false));
    assert!(t.pressure().is_none());
    assert_eq!(t.mainboard().as_deref(), Some("RSM412"));
    assert_eq!(t.firmware().as_deref(), Some("2.02.13"));
    close(t.frequency_mhz().unwrap(), 402.5, 1e-9);
    assert_eq!(t.kill_countdown_s(), None);
}

#[test]
fn calibrated_temperature_and_humidity() {
    let t = table();
    for (raw, alt, temp, rh, tu, dew) in FRAMES {
        let w = ptu::calibrate(&raw, 0, &t, Some(alt));
        close(w.temp_c.unwrap(), temp, 0.006);
        close(w.humidity_pct.unwrap(), rh, 0.006);
        close(w.humidity_sensor_temp_c.unwrap(), tu, 0.006);
        assert!(w.pressure_sensor_hpa.is_none());
        close(
            ptu::dew_point(w.temp_c.unwrap(), w.humidity_pct.unwrap()).unwrap(),
            dew,
            0.01,
        );
    }
}

#[test]
fn session_fills_weather_once_the_table_is_in() {
    let b = table_bytes();
    let mut s = Rs41Session::new();
    let raw = FRAMES[0].0;
    // Fragments arrive one per frame; the weather appears once the
    // coefficients it needs are in.
    let mut first_temp = None;
    for i in 0..FRAGMENTS {
        let mut f = Rs41Frame {
            serial: "N3920808".into(),
            status: Some(StatusInfo {
                cal_index: i as u8,
                ..Default::default()
            }),
            cal_fragment: Some(b[i * 16..i * 16 + 16].try_into().unwrap()),
            ptu: Some(xng_mode_sonde::Ptu {
                raw,
                p_aux: 0,
                cal_index: i as u8,
                cal_bytes: [0; 16],
            }),
            ..Default::default()
        };
        assert!(s.enrich(&mut f, i as f64));
        if f.temp_c.is_some() && first_temp.is_none() {
            first_temp = Some(i);
        }
        if i == FRAGMENTS - 1 {
            assert!(f.cal_complete);
            assert_eq!(f.cal_progress, Some(51));
            close(f.temp_c.unwrap(), 26.30, 0.01);
            // No GPS fix in this frame: humidity uses the 30 hPa default
            // pressure, and no pressure is reported.
            assert!(f.humidity_pct.is_some());
            assert!(f.pressure_hpa.is_none());
            assert_eq!(f.subtype.as_deref(), Some("RS41-SG"));
        }
    }
    // Temperature needs fragments 3..7 only.
    assert_eq!(first_temp, Some(7));
}
