//! Decode the independently generated corpus in `tests/data`.
//!
//! `examples/gen_corpus.py` is a separate Python implementation of the
//! ADS-L transmit side, written from the EASA specification. It records the
//! field values it encoded next to each packet and each IQ capture; these
//! tests decode the bytes and the IQ and compare. Nothing here is encoded by
//! the crate under test.

use num_complex::Complex;
use serde_json::Value;
use std::path::PathBuf;
use xng_mode_adsl::{AdslChannelDecoder, Frame, FrameError};

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

fn corpus() -> Value {
    let text = std::fs::read_to_string(data_dir().join("corpus.json")).expect("corpus.json");
    serde_json::from_str(&text).expect("corpus.json parses")
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// Compare one decoded record with what the generator put in.
fn check_record(name: &str, got: &(&'static str, Value), want: &Value) {
    assert_eq!(got.0, want["kind"].as_str().unwrap(), "{name}: kind");
    for (key, expected) in want["expect"].as_object().unwrap() {
        let actual = got
            .1
            .get(key)
            .unwrap_or_else(|| panic!("{name}: missing {key}"));
        match (actual.as_f64(), expected.as_f64()) {
            // Positions are quantized to 1/93206° and 1/46603°; everything
            // else the generator picked is exactly representable.
            (Some(a), Some(e)) => {
                let tol = match key.as_str() {
                    "lat" => 0.5 / 93206.0 + 1e-9,
                    "lon" => 0.5 / 46603.0 + 1e-9,
                    _ => 1e-9,
                };
                assert!((a - e).abs() <= tol, "{name}: {key} = {a}, expected {e}");
            }
            _ => assert_eq!(actual, expected, "{name}: {key}"),
        }
    }
    for key in want["absent"].as_array().unwrap() {
        let key = key.as_str().unwrap();
        assert!(
            got.1.get(key).is_none(),
            "{name}: {key} should be absent, got {}",
            got.1[key]
        );
    }
}

fn check_packet(case: &Value, frame: &Frame) {
    let name = case["name"].as_str().unwrap();
    let records = frame.records();
    let wanted = case["records"].as_array().unwrap();
    assert_eq!(records.len(), wanted.len(), "{name}: record count");
    for (got, want) in records.iter().zip(wanted) {
        check_record(name, got, want);
    }
}

#[test]
fn every_corpus_packet_decodes_to_the_values_that_went_in() {
    let corpus = corpus();
    let cases = corpus["packets"].as_array().unwrap();
    assert!(cases.len() >= 12);
    for case in cases {
        let bytes = unhex(case["packet"].as_str().unwrap());
        let frame = Frame::parse(&bytes)
            .unwrap_or_else(|e| panic!("{}: {e}", case["name"].as_str().unwrap()));
        check_packet(case, &frame);

        // The same packet behind its Packet Length byte.
        let mut with_len = vec![bytes.len() as u8];
        with_len.extend(&bytes);
        assert_eq!(Frame::parse(&with_len).unwrap(), frame);

        if frame.header().fec {
            // Reed-Solomon packets survive 16 damaged bytes and no more.
            let mut bad = bytes.clone();
            for i in 0..16 {
                bad[i * 7] ^= 0xA5;
            }
            assert_eq!(Frame::parse(&bad).unwrap(), frame);
            bad[115] ^= 0xA5;
            assert_eq!(Frame::parse(&bad), Err(FrameError::FecUncorrectable));
            continue;
        }
        // Any single flipped bit must fail the CRC.
        for bit in [1, 9, bytes.len() * 8 - 1] {
            let mut bad = bytes.clone();
            bad[bit / 8] ^= 0x80 >> (bit % 8);
            assert_eq!(Frame::parse(&bad), Err(FrameError::BadCrc));
        }
    }
}

#[test]
fn names_follow_the_issue_2_tables() {
    let corpus = corpus();
    let by_name = |n: &str| {
        let case = corpus["packets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == n)
            .unwrap();
        Frame::parse(&unhex(case["packet"].as_str().unwrap()))
            .unwrap()
            .records()
    };
    let glider = &by_name("traffic_glider_icao_v0")[0].1;
    assert_eq!(glider["address_type"], "icao");
    assert_eq!(glider["aircraft_category"], "glider");
    assert_eq!(glider["nic_containment"], "Rc < 25 m");
    assert_eq!(glider["horizontal_accuracy_bound"], "< 10 m");
    let drone = &by_name("traffic_drone_open_v1")[0].1;
    assert_eq!(drone["aircraft_category"], "uas_open");
    assert_eq!(drone["address_type"], "manufacturer");
    assert_eq!(drone["manufacturer_page"], 0);
    let heli = &by_name("traffic_heavy_rotorcraft_medical_v1")[0].1;
    assert_eq!(heli["aircraft_category"], "heavy_rotorcraft");
    assert_eq!(heli["emergency"], "lifeguard_medical");
    assert_eq!(heli["address_type"], "flarm");
    let para = &by_name("traffic_paraglider_fanet_relayed")[0].1;
    assert_eq!(para["relay"], true);
    assert_eq!(para["address_type"], "fanet");
}

fn read_cs8(file: &str) -> Vec<Complex<f32>> {
    std::fs::read(data_dir().join(file))
        .expect("capture file")
        .chunks_exact(2)
        .map(|p| Complex::new(p[0] as i8 as f32 / 127.0, p[1] as i8 as f32 / 127.0))
        .collect()
}

#[test]
fn every_corpus_capture_yields_its_packets() {
    let corpus = corpus();
    let packets = corpus["packets"].as_array().unwrap();
    for cap in corpus["captures"].as_array().unwrap() {
        let file = cap["file"].as_str().unwrap();
        let rate = cap["sample_rate"].as_f64().unwrap();
        let center = cap["center_hz"].as_u64().unwrap();
        let iq = read_cs8(file);

        let mut decoded = Vec::new();
        for ch in cap["channels"].as_array().unwrap() {
            let freq = ch.as_u64().unwrap();
            let offset = freq as f64 - center as f64;
            let mut dec = AdslChannelDecoder::for_frequency(rate, offset, freq).unwrap();
            // Feed in uneven blocks, as a live capture would arrive.
            for block in iq.chunks(4099) {
                decoded.extend(dec.process(block));
            }
        }

        let mut want: Vec<&str> = cap["expect"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(decoded.len(), want.len(), "{file}: packets decoded");
        for f in &decoded {
            let case = packets
                .iter()
                .find(|c| unhex(c["packet"].as_str().unwrap()) == f.wire_bytes)
                .unwrap_or_else(|| panic!("{file}: decoded a packet that is not in the corpus"));
            let name = case["name"].as_str().unwrap();
            let pos = want
                .iter()
                .position(|w| *w == name)
                .unwrap_or_else(|| panic!("{file}: unexpected {name}"));
            want.remove(pos);
            check_packet(case, &f.frame);
            assert_eq!(
                f.corrected_bits, 0,
                "{file}: {name} needed no repair at this SNR"
            );
        }
        assert!(want.is_empty(), "{file}: missed {want:?}");
    }
}

#[test]
fn captures_report_band_carrier_error_and_snr() {
    let corpus = corpus();
    let cap = corpus["captures"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["file"] == "iq/o_band_2000k.cs8")
        .unwrap();
    let iq = read_cs8("iq/o_band_2000k.cs8");
    let mut dec = AdslChannelDecoder::for_frequency(2_000_000.0, 0.0, 869_525_000).unwrap();
    let frames = dec.process(&iq);
    let bursts = cap["bursts"].as_array().unwrap();
    assert_eq!(frames.len(), bursts.len());
    // Bursts were generated in time order, one per band change: LDR first.
    let ldr = frames
        .iter()
        .find(|f| f.phy.name() == "o-ldr")
        .expect("LDR burst");
    assert_eq!(ldr.crc8_ok, Some(true), "outer CRC-8 of the LDR framing");
    assert!(
        (ldr.freq_offset_hz - 1_500.0).abs() < 600.0,
        "LDR offset {}",
        ldr.freq_offset_hz
    );
    let hdr: Vec<_> = frames.iter().filter(|f| f.phy.name() == "o-hdr").collect();
    assert_eq!(hdr.len(), 3);
    assert!(hdr.iter().all(|f| f.crc8_ok.is_none()));
    assert!(
        (hdr[0].freq_offset_hz + 8_000.0).abs() < 2_500.0,
        "HDR offset {}",
        hdr[0].freq_offset_hz
    );
    for f in &frames {
        assert!(
            f.snr_db > 6.0 && f.snr_db < 40.0,
            "{} SNR {}",
            f.phy.name(),
            f.snr_db
        );
        assert!(
            f.rssi_dbfs < 0.0 && f.rssi_dbfs > -30.0,
            "rssi {}",
            f.rssi_dbfs
        );
    }
}
