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

/// A wayside code line indication (the layout of the real Atcssample1
/// frames, Union Pacific) sent twice with one bit changed in between:
/// label, bits, railroad and the change all reach the message.
#[test]
fn code_line_indications_reach_the_message_with_changes() {
    use xng_mode_atcs::app::encode_code_line;
    use xng_mode_atcs::{to_message, Label};
    use xng_types::{AppInfo, MessageBody, Provenance, StationIdentity};

    let label = Label::from_octets(0x12, 0x8B);
    let datagram = |n: u8, bytes: [u8; 4]| {
        let mut d = vec![0x68, 0x00, n << 1, 0x00, 0xEA];
        d.extend([0x28, 0xA2, 0xA1, 0x56, 0x75]); // 2802015675
        d.extend([0x78, 0xA2, 0x67, 0x5A, 0x38, 0xA2, 0xA2]); // 78026750380202
        d.push(0);
        d.extend(encode_code_line(n, label, &bytes, 8));
        d
    };
    let mut iq = silence(300);
    iq.extend(burst_iq(
        &[(0x23, datagram(18, [0x21, 0x20, 0, 0]))],
        CHANNEL_RATE,
        0.0,
        0.5,
    ));
    iq.extend(silence(600));
    iq.extend(burst_iq(
        &[(0x23, datagram(19, [0x21, 0x60, 0, 0x80]))],
        CHANNEL_RATE,
        0.0,
        0.5,
    ));
    iq.extend(silence(300));
    let (found, level) = run(&iq, CHANNEL_RATE, 0.0);
    assert_eq!(found.len(), 2);
    assert!(found[0].change.is_none());
    let prov = Provenance {
        station: StationIdentity::new("XX-TEST-ATCS"),
        app: AppInfo::xng(),
        sdr: None,
        channel: None,
    };
    let msg = to_message(&found[1], 896_887_500, level, prov);
    match &msg.body {
        MessageBody::Atcs { kind, details } => {
            assert_eq!(kind, "indication");
            assert_eq!(details["label"], "9.2.11");
            assert_eq!(details["label_name"], "code line indication");
            assert_eq!(details["message_number"], 19);
            assert_eq!(details["code_line_bytes"], "21600080");
            assert_eq!(details["bits_set"], serde_json::json!([0, 5, 13, 14, 31]));
            assert_eq!(details["bits_turned_on"], serde_json::json!([14, 31]));
            assert_eq!(details["bits_turned_off"], serde_json::json!([]));
            assert_eq!(details["source_dotted"], "7.802.675.038.02.02");
            assert_eq!(details["source_railroad_mark"], "UP");
            assert_eq!(details["source_line"], 675);
            assert_eq!(details["source_group"], 38);
            assert_eq!(details["destination_dotted"], "2.802.01.5675");
        }
        other => panic!("expected MessageBody::Atcs, got {other:?}"),
    }
}

/// A carrier error larger than the FSK deviation (2.5 kHz is under 3 ppm
/// at 900 MHz) still decodes: the threshold settles on the bit sync.
#[test]
fn decodes_with_a_large_carrier_error() {
    for offset in [-2500.0, 2500.0] {
        let mut iq = silence(300);
        iq.extend(burst_iq(
            &[(0x23, real_datagram())],
            CHANNEL_RATE,
            offset,
            0.5,
        ));
        iq.extend(silence(300));
        let (found, _) = run(&iq, CHANNEL_RATE, 0.0);
        assert_eq!(found.len(), 1, "offset {offset}");
        check_real(&found[0]);
    }
}

/// Scanner audio at 11.025 kHz (2.3 samples per bit) through a first-order
/// high-pass, as an AC-coupled discriminator output gives: the audio front
/// end and the in-frame threshold tracking recover the frame.
#[test]
fn decodes_ac_coupled_audio_at_a_low_sample_rate() {
    use xng_mode_atcs::demod::AudioDemod;
    use xng_mode_atcs::FrameDecoder;

    let mut bits = preamble_bits(40);
    bits.extend(frame_bits(0x23, &real_datagram(), 1));
    bits.extend(preamble_bits(16));
    let rate = 11_025.0f64;
    let n = (bits.len() as f64 * rate / 4800.0) as usize;
    let mut audio = vec![0.0f32; 200];
    let (mut prev_in, mut hp) = (0.0f32, 0.0f32);
    for i in 0..n {
        let bit = bits[(i as f64 * 4800.0 / rate) as usize];
        let x = if bit == 1 { -0.5 } else { 0.5 };
        // 150 Hz high-pass.
        hp = 0.92 * (hp + x - prev_in);
        prev_in = x;
        audio.push(hp);
    }
    audio.extend(vec![0.0f32; 200]);
    let mut demod = AudioDemod::new(rate as f32);
    let mut dec = FrameDecoder::new();
    let mut found = Vec::new();
    for &a in &audio {
        demod.push(a, |level| {
            if let Some(f) = dec.push(level) {
                found.push(AtcsDecoded::from_frame(f));
            }
            dec.in_frame()
        });
    }
    assert_eq!(found.len(), 1);
    check_real(&found[0]);
}
