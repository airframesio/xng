//! Real off-air recordings, decoded end to end through `SarsatChannelDecoder`.
//!
//! * `bench/data/sarsat_37500.cs16`: a first-generation EPIRB burst
//!   (sigidwiki `Epirbsignal.zip`), 37.5 kS/s, carrier near +1.44 kHz. The
//!   carrier phase jumps twice inside the burst, which the old carrier-tracking
//!   demod never survived (0 frames).
//! * `bench/data/sgb/*.cs8`: two second-generation bursts from CNES system
//!   beacons, recorded over the air by F4MLV (published with dec406 for
//!   decoder interoperability testing), cut to 1.24 s and decimated to
//!   153.6 kS/s. The expected messages are the ones dec406 publishes with the
//!   recordings.

use num_complex::Complex;
use xng_mode_sarsat::{BeaconFrame, SarsatChannelDecoder};

fn data(name: &str) -> Vec<u8> {
    let path = format!("{}/../../bench/data/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn cs16(bytes: &[u8]) -> Vec<Complex<f32>> {
    bytes
        .chunks_exact(4)
        .map(|c| {
            let i = i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0;
            let q = i16::from_le_bytes([c[2], c[3]]) as f32 / 32768.0;
            Complex::new(i, q)
        })
        .collect()
}

fn cs8(bytes: &[u8]) -> Vec<Complex<f32>> {
    bytes
        .chunks_exact(2)
        .map(|c| Complex::new(c[0] as i8 as f32 / 128.0, c[1] as i8 as f32 / 128.0))
        .collect()
}

/// Feed in 4096-sample chunks, like the runtime does.
fn run(dec: &mut SarsatChannelDecoder, iq: &[Complex<f32>]) -> Vec<BeaconFrame> {
    let mut out = Vec::new();
    for chunk in iq.chunks(4096) {
        out.extend(dec.process(chunk));
    }
    // Flush with silence so a burst at the very end is scanned.
    out.extend(dec.process(&vec![Complex::new(0.0, 0.0); 48_000]));
    out
}

#[test]
fn real_epirb_first_generation() {
    let iq = cs16(&data("sarsat_37500.cs16"));
    let mut dec = SarsatChannelDecoder::new(37_500.0, 1_400.0).unwrap();
    let frames = run(&mut dec, &iq);
    assert_eq!(frames.len(), 1, "expected the one EPIRB burst");
    let f = frames[0].as_first().expect("first generation");
    assert_eq!(f.hex, "A00B0CB61FC0FF02A3C6779F3C0010");
    let b = &f.beacon;
    assert!(b.bch1.ok, "PDF-1 must verify");
    assert!(b.bch2.as_ref().is_some_and(|b| b.ok), "PDF-2 must verify after correction");
    assert_eq!(f.corrected, 1, "one PDF-2 bit is corrected");
    assert_eq!(b.message_type, "National Location (Long)");
    assert_eq!(b.hex_id, "4016196C3F81FE0");
    assert_eq!(b.country_code, 512);
    assert_eq!(b.protocol_type, "Personal (PLB)");
    assert_eq!(b.beacon_serial_number, Some(13016));
}

#[test]
fn real_sgb_normal_burst() {
    let iq = cs8(&data("sgb/sgb_normal_153600.cs8"));
    let mut dec = SarsatChannelDecoder::new(153_600.0, 0.0).unwrap();
    dec.enable_second_generation().unwrap();
    let frames = run(&mut dec, &iq);
    let sgb: Vec<_> = frames.iter().filter_map(|f| f.as_second()).collect();
    assert_eq!(sgb.len(), 1);
    let b = &sgb[0].beacon;
    assert_eq!(b.message_hex, "3FFFE1A738C95C7BE00BD8BE00000000001FFFF0FFFF7FFFEF0470400A448FD");
    assert_eq!(b.hex_id, "9C77FFFE1A7F00000000000");
    assert_eq!(b.tac_number, 65535);
    assert_eq!(b.country_code, 227);
    assert!(!b.self_test);
    assert_eq!(b.bch_corrected, 0);
    let p = b.position.as_ref().expect("position");
    assert!((p.latitude - 43.5605).abs() < 0.001, "{}", p.latitude);
    assert!((p.longitude - 1.4808).abs() < 0.001, "{}", p.longitude);
}

#[test]
fn real_sgb_self_test_burst() {
    let iq = cs8(&data("sgb/sgb_selftest_153600.cs8"));
    let mut dec = SarsatChannelDecoder::new(153_600.0, 0.0).unwrap();
    dec.enable_second_generation().unwrap();
    let frames = run(&mut dec, &iq);
    let sgb: Vec<_> = frames.iter().filter_map(|f| f.as_second()).collect();
    assert_eq!(sgb.len(), 1);
    let b = &sgb[0].beacon;
    // dec406 writes the self-test flag into the pad bits ("B..."); the 250
    // message bits are the same.
    assert_eq!(b.message_hex, "3FFFA18C38C95C7BF00BD8DE00000000001FFFF0FFFF7FFFEF068A6AEAFB31B");
    assert_eq!(b.hex_id, "9C77FFFA18CF00000000000");
    assert_eq!(b.tac_number, 65534);
    assert!(b.self_test);
}
