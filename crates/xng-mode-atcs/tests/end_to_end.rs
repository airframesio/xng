//! End-to-end ATCS decode through the synthetic modulator.
//!
//! The datagram is the one recovered from the real Signal Identification
//! Wiki recording ATCSspec200 (inbound from a locomotive, railroad 802),
//! so the field values below are what the real decode gave. The modulator
//! is ours (self-consistency for the demod and framing); the RS code is
//! anchored by the S-5800 test vectors in `src/rs.rs`.

use num_complex::Complex;
use xng_mode_atcs::address::AddressType;
use xng_mode_atcs::modulate::{burst_iq, frame_bits, modulate_iq, preamble_bits};
use xng_mode_atcs::{AtcsChannelDecoder, AtcsDecoded, CHANNEL_RATE};

const REAL_DATAGRAM: &str = "68003200aa28a2a25aa218a22117a100740202c483035a5a015a5a01013830304d2d43202056657220342e3020414d43492020303231383920202020";

fn real_datagram() -> Vec<u8> {
    (0..REAL_DATAGRAM.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&REAL_DATAGRAM[i..i + 2], 16).unwrap())
        .collect()
}

fn run(iq: &[Complex<f32>], rate: f64, offset: f64) -> (Vec<AtcsDecoded>, f32) {
    let mut dec = AtcsChannelDecoder::new(rate, offset).unwrap();
    let mut found = Vec::new();
    for chunk in iq.chunks(1000) {
        found.extend(dec.process(chunk));
    }
    (found, dec.level_dbfs())
}

fn silence(n: usize) -> Vec<Complex<f32>> {
    vec![Complex::new(0.0, 0.0); n]
}

fn check_real(d: &AtcsDecoded) {
    assert!(d.is_message());
    assert_eq!(d.frame.address_type, 0x23);
    assert_eq!(d.frame.datagram, real_datagram());
    let g = d.datagram.as_ref().expect("datagram");
    assert_eq!(g.kind, "data");
    let dst = g.destination.as_ref().unwrap();
    let src = g.source.as_ref().unwrap();
    assert_eq!(dst.digits, "2802025002");
    assert_eq!(dst.addr_type, AddressType::Host);
    assert_eq!(dst.railroad, 802);
    assert_eq!(src.digits, "1802211701");
    assert_eq!(src.addr_type, AddressType::Locomotive);
    assert!(g.text.contains("Ver 4.0"), "{}", g.text);
}

#[test]
fn decodes_synth_iq_at_channel_rate() {
    let mut iq = silence(300);
    iq.extend(burst_iq(&[(0x23, real_datagram())], CHANNEL_RATE, 0.0, 0.5));
    iq.extend(silence(300));
    let (found, _) = run(&iq, CHANNEL_RATE, 0.0);
    assert_eq!(found.len(), 1);
    check_real(&found[0]);
    assert_eq!(found[0].frame.corrected_symbols, 0);
    assert!(found[0].frame.busy());
}

#[test]
fn decodes_synth_iq_wideband_with_ddc_and_carrier_offset() {
    let rate = 240_000.0;
    let offset = 37_500.0;
    let mut iq = silence(3000);
    // 400 Hz of transmitter error on top of the channel offset.
    iq.extend(burst_iq(
        &[(0x23, real_datagram())],
        rate,
        offset + 400.0,
        0.3,
    ));
    iq.extend(silence(3000));
    let (found, _) = run(&iq, rate, offset);
    assert_eq!(found.len(), 1);
    check_real(&found[0]);
}

#[test]
fn back_to_back_frames_and_idle_frame() {
    let ack = vec![0x30, 0x0A, 0x0A, 0x28, 0x02, 0x02, 0x50, 0x02];
    let mut bits = preamble_bits(40);
    bits.extend(frame_bits(0x23, &real_datagram(), 1));
    bits.extend(frame_bits(0x00, &[], 0));
    bits.extend(frame_bits(0x01, &ack, 0));
    bits.extend(preamble_bits(16));
    let mut iq = silence(300);
    iq.extend(modulate_iq(&bits, CHANNEL_RATE, 0.0, 0.5));
    iq.extend(silence(300));
    let (found, _) = run(&iq, CHANNEL_RATE, 0.0);
    assert_eq!(found.len(), 3);
    check_real(&found[0]);
    assert!(found[1].frame.packet_crc_ok);
    assert!(!found[1].is_message());
    assert_eq!(found[2].frame.datagram, ack);
    assert!(!found[2].frame.busy());
}

#[test]
fn noisy_burst_is_corrected_by_rs() {
    let mut bits = preamble_bits(40);
    bits.extend(frame_bits(0x23, &real_datagram(), 1));
    bits.extend(preamble_bits(16));
    // One flipped bit in each of blocks 2..6 (sync is bits 40..80, blocks
    // follow at 85 bits each).
    for b in 1..6 {
        bits[80 + b * 85 + 7] ^= 1;
    }
    let iq = modulate_iq(&bits, CHANNEL_RATE, 0.0, 0.5);
    let (found, _) = run(&iq, CHANNEL_RATE, 0.0);
    assert_eq!(found.len(), 1);
    check_real(&found[0]);
    assert_eq!(found[0].frame.corrected_symbols, 5);
}

#[test]
fn synth_iq_to_message() {
    use xng_mode_atcs::to_message;
    use xng_types::{AppInfo, MessageBody, Mode, Provenance, StationIdentity};

    let mut iq = silence(300);
    iq.extend(burst_iq(&[(0x23, real_datagram())], CHANNEL_RATE, 0.0, 0.5));
    let (found, level) = run(&iq, CHANNEL_RATE, 0.0);
    assert_eq!(found.len(), 1);
    let prov = Provenance {
        station: StationIdentity::new("XX-TEST-ATCS"),
        app: AppInfo::xng(),
        sdr: None,
        channel: None,
    };
    let msg = to_message(&found[0], 896_887_500, level, prov);
    assert_eq!(msg.mode, Mode::Atcs);
    assert!(msg.decode.crc_ok);
    assert_eq!(msg.raw.as_deref(), Some(&real_datagram()[..]));
    match &msg.body {
        MessageBody::Atcs { kind, details } => {
            assert_eq!(kind, "data");
            assert_eq!(details["source"], "1802211701");
            assert_eq!(details["source_type"], "locomotive");
            assert_eq!(details["destination"], "2802025002");
            assert_eq!(details["destination_type"], "host/office");
            assert_eq!(details["direction"], "inbound");
            assert_eq!(details["address_type"], "23");
        }
        other => panic!("expected MessageBody::Atcs, got {other:?}"),
    }
}
