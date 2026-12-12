//! End-to-end ITC decode through our own modulator.
//!
//! The wayside payload and trailer are from the real recording
//! (docs/notes/ITC.md); the beacon fields are the ones published in the
//! OpenITC notes. The modulator is ours, so these tests show that the
//! demodulator, the coding and the packet parser agree with each other.
//! The anchors to real signals are the unit tests in `link.rs` and
//! `fec.rs` and the corpus recording.

use num_complex::Complex;
use xng_mode_itc::link::burst_bits;
use xng_mode_itc::modulate::modulate_iq;
use xng_mode_itc::{ItcChannelDecoder, ItcDecoded, Packet, CHANNEL_RATE};

const REAL_WAYSIDE: [u8; 11] = [
    0xaa, 0x62, 0xaf, 0x9a, 0x59, 0x82, 0x07, 0x07, 0x7d, 0xef, 0x00,
];
const REAL_TRAILER: [u8; 4] = [0xb1, 0x83, 0x7b, 0x07];

fn beacon_payload() -> Vec<u8> {
    let lat = (41.831817f64 * 600_000.0).round() as i32;
    let lon = (-80.768800f64 * 600_000.0).round() as i32;
    let mut p = vec![0u8, 0x38, 0x28, 0x2D];
    p.extend_from_slice(&lat.to_be_bytes());
    p.extend_from_slice(&lon.to_be_bytes());
    p.extend_from_slice(&[142, 1, 18, 0, 167, 166, 165, 153, 142, 127]);
    p
}

fn silence(n: usize) -> Vec<Complex<f32>> {
    vec![Complex::new(0.0, 0.0); n]
}

/// Deterministic noise, roughly Gaussian (sum of uniforms).
fn add_noise(iq: &mut [Complex<f32>], sigma: f32, seed: u64) {
    let mut s = seed;
    let mut uni = move || {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((s >> 40) as f32 / (1u64 << 24) as f32) - 0.5
    };
    for x in iq {
        let re: f32 = (0..6).map(|_| uni()).sum::<f32>() * 1.414;
        let im: f32 = (0..6).map(|_| uni()).sum::<f32>() * 1.414;
        *x += Complex::new(re, im) * sigma;
    }
}

fn run(iq: &[Complex<f32>], rate: f64, offset: f64) -> Vec<ItcDecoded> {
    // An empty book: field lists a user has configured through the
    // environment must not change what these tests see.
    let mut dec = ItcChannelDecoder::with_book(rate, offset, Default::default()).unwrap();
    let mut found = Vec::new();
    for chunk in iq.chunks(4096) {
        found.extend(dec.process(chunk));
    }
    found
}

fn check_wayside(d: &ItcDecoded, rate: &str) {
    assert!(d.crc_ok());
    assert_eq!(d.rate, rate);
    let Some(Packet::Wayside(w)) = &d.packet else {
        panic!("{:?}", d.packet)
    };
    assert_eq!(w.address, "7731800115801");
    assert_eq!(w.railroad(), 731);
    assert_eq!(w.status, REAL_WAYSIDE[8..]);
    assert_eq!(d.burst.burst.trailer, Some(REAL_TRAILER));
}

#[test]
fn half_rate_at_channel_rate() {
    let bits = burst_bits(0x33, &REAL_WAYSIDE, REAL_TRAILER);
    let mut iq = silence(500);
    iq.extend(modulate_iq(&bits, 8000.0, CHANNEL_RATE, 0.0, 0.5));
    iq.extend(silence(500));
    let found = run(&iq, CHANNEL_RATE, 0.0);
    assert_eq!(found.len(), 1);
    check_wayside(&found[0], "HR");
    assert_eq!(found[0].burst.uw_errors, 0);
    assert_eq!(found[0].burst.burst.corrected, 0);
}

#[test]
fn full_rate_beacon_with_carrier_offset() {
    let bits = burst_bits(0x02, &beacon_payload(), [0; 4]);
    for offset in [-1500.0, 400.0, 1500.0] {
        let mut iq = silence(500);
        iq.extend(modulate_iq(&bits, 16000.0, CHANNEL_RATE, offset, 0.5));
        iq.extend(silence(500));
        let found = run(&iq, CHANNEL_RATE, 0.0);
        assert_eq!(found.len(), 1, "offset {offset}");
        let d = &found[0];
        assert!(d.crc_ok());
        assert_eq!(d.rate, "FR");
        assert!(
            (d.burst.freq_offset_hz - offset as f32).abs() < 100.0,
            "{}",
            d.burst.freq_offset_hz
        );
        let Some(Packet::Beacon(b)) = &d.packet else {
            panic!("{:?}", d.packet)
        };
        assert_eq!(b.radio_id, 0x38282D);
        assert_eq!(b.channel, 142);
    }
}

#[test]
fn wideband_capture_two_channels_in_noise() {
    // 960 kS/s capture; a wayside burst 150 kHz up, a beacon 100 kHz down.
    let rate = 960_000.0;
    let a = modulate_iq(
        &burst_bits(0x33, &REAL_WAYSIDE, REAL_TRAILER),
        8000.0,
        rate,
        150_000.0,
        0.3,
    );
    let b = modulate_iq(
        &burst_bits(0x02, &beacon_payload(), [0; 4]),
        8000.0,
        rate,
        -100_000.0,
        0.3,
    );
    let mut iq = silence(20_000 + a.len().max(b.len()) + 20_000);
    for (i, s) in a.iter().enumerate() {
        iq[20_000 + i] += s;
    }
    for (i, s) in b.iter().enumerate() {
        iq[20_000 + i] += s;
    }
    // Noise over the whole 960 kHz; about 18 dB SNR in the signal's band.
    add_noise(&mut iq, 0.2, 7);
    let up = run(&iq, rate, 150_000.0);
    assert_eq!(up.len(), 1);
    check_wayside(&up[0], "HR");
    let down = run(&iq, rate, -100_000.0);
    assert_eq!(down.len(), 1);
    assert!(matches!(down[0].packet, Some(Packet::Beacon(_))));
    // Nothing decodes on an empty channel.
    assert!(run(&iq, rate, 0.0).iter().all(|d| !d.crc_ok()));
}

#[test]
fn repeated_wayside_status_reports_change() {
    let mut changed = REAL_WAYSIDE;
    // A change in the message counter alone is not a change of status.
    let mut counted = REAL_WAYSIDE;
    counted[7] ^= 0x40;
    changed[8] ^= 0xC0;
    let mut iq = silence(300);
    for payload in [REAL_WAYSIDE, counted, changed] {
        iq.extend(modulate_iq(
            &burst_bits(0x33, &payload, REAL_TRAILER),
            8000.0,
            CHANNEL_RATE,
            0.0,
            0.5,
        ));
        iq.extend(silence(300));
    }
    let found = run(&iq, CHANNEL_RATE, 0.0);
    let flags: Vec<Option<bool>> = found.iter().map(|d| d.changed).collect();
    assert_eq!(flags, vec![None, Some(false), Some(true)]);
    let v = xng_mode_itc::details(&found[2]);
    assert_eq!(v["wayside"], "7731800115801");
    assert_eq!(v["changed"], true);
    assert_eq!(v["layout"], "guessed");
    assert_eq!(v["summary"], "sw1=reverse sig1=stop sig2=stop sig3=stop");
    assert_eq!(v["packet_type"], "33");
}

/// A message too long for one packet, sent as three unicast bursts at
/// full rate with other traffic between them, comes out joined on the
/// burst that completes it.
#[test]
fn unicast_fragment_joined_across_bursts() {
    use xng_mode_itc::network::{crc32, fragment_packets, Content};
    let payload: Vec<u8> = (0..260u32).map(|i| (i * 11 + 5) as u8).collect();
    let mut message = vec![4, 0x08, 0x20, 1, 0x09];
    message.extend_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
    message.extend_from_slice(&42u32.to_be_bytes());
    message.extend_from_slice(&1_765_500_000u32.to_be_bytes());
    let (source, destination) = ("up.l.up.1234:itc", "up.b:itc.bos1");
    message.push((4 + source.len() + destination.len() + 2) as u8);
    message.extend_from_slice(&[0, 120, 0, 0x38]);
    message.extend_from_slice(source.as_bytes());
    message.push(0);
    message.extend_from_slice(destination.as_bytes());
    message.push(0);
    message.extend_from_slice(&payload);
    let crc = crc32(&message);
    message.extend_from_slice(&crc.to_be_bytes());
    let mut body = vec![0; 7];
    body.extend_from_slice(b"l.up.up+1234\0b.up.bos\0");
    body.extend_from_slice(&message);
    let packets = fragment_packets(0x1857A7, 0x185872, 0x21, 2, 0xE, &body, 12);
    assert_eq!(packets.len(), 3);

    let mut iq = silence(2000);
    for (i, p) in packets.iter().enumerate() {
        let bits = burst_bits(0x70, p, [0; 4]);
        iq.extend(modulate_iq(&bits, 16000.0, CHANNEL_RATE, 150.0, 0.5));
        iq.extend(silence(1500));
        if i == 0 {
            // A wayside status from another radio in between.
            let bits = burst_bits(0x33, &REAL_WAYSIDE, REAL_TRAILER);
            iq.extend(modulate_iq(&bits, 8000.0, CHANNEL_RATE, 0.0, 0.5));
            iq.extend(silence(1500));
        }
    }
    add_noise(&mut iq, 0.01, 5);
    let got = run(&iq, CHANNEL_RATE, 0.0);
    let unicast: Vec<_> = got
        .iter()
        .filter(|d| d.crc_ok() && d.burst.burst.header.ptype == 0x70)
        .collect();
    assert_eq!(unicast.len(), 3);
    let first = xng_mode_itc::details(unicast[0]);
    assert_eq!(first["fragment_complete"], false);
    assert_eq!(first["sequence"], 0);
    assert_eq!(first["segments"], 12);
    assert_eq!(first["locomotive"], "UP 1234");
    assert_eq!(first["message_number"], 2080);
    assert_eq!(
        xng_mode_itc::details(unicast[1])["fragment_complete"],
        false
    );
    let last = xng_mode_itc::details(unicast[2]);
    assert_eq!(last["fragment_complete"], true);
    assert_eq!(last["fragment_packets"], 3);
    assert_eq!(last["source_radio"], "1857a7");
    assert_eq!(last["message_source"], source);
    assert_eq!(last["message_destination"], destination);
    assert_eq!(last["message_length_ok"], true);
    assert_eq!(last["message_crc_ok"], true);
    assert_eq!(last["message_complete"], true);
    let whole = unicast[2].fragment.as_ref().expect("fragment");
    assert_eq!(whole.body, body);
    let Some(Content::Message {
        message: Some(m), ..
    }) = whole.content()
    else {
        panic!("content");
    };
    assert_eq!(m.body, payload);
}
