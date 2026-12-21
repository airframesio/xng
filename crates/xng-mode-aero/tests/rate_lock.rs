//! Rate locking on real traffic: once a P-channel is locked to its rate,
//! the decoder stops running the other chains, and must decode exactly what
//! a decoder running every chain does.

use num_complex::Complex;
use xng_mode_aero::frame::FrameEncoder;
use xng_mode_aero::modulate::modulate;
use xng_mode_aero::{su, AeroChannelDecoder, AeroEvent, CHANNEL_RATE};

fn recording() -> Vec<Complex<f32>> {
    let raw = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/600bps_offair_12s.i16"))
        .expect("fixture present");
    raw.as_chunks::<2>().0.iter()
        .map(|b| Complex::new(i16::from_le_bytes(*b) as f32 / 32768.0, 0.0))
        .collect()
}

fn key(e: &AeroEvent) -> (u32, Vec<u8>, Option<bool>) {
    (e.bit_rate, e.user.data.clone(), e.acars.as_ref().map(|a| a.crc_ok))
}

#[test]
fn a_locked_channel_decodes_what_an_unlocked_one_does() {
    let samples = recording();
    let decode = |lock: bool| {
        // The P channel sits at ~1066 Hz in this recording's audio band.
        let mut dec = AeroChannelDecoder::new(48_000.0, 1_066.0).unwrap();
        dec.set_rate_lock(lock);
        let mut events = Vec::new();
        for chunk in samples.chunks(4_800) {
            events.extend(dec.process(chunk).iter().map(key));
        }
        (events, dec.locked_bit_rate())
    };
    let (locked, rate) = decode(true);
    let (all, none) = decode(false);
    assert_eq!(rate, Some(600), "the 600 bps carrier locks its channel");
    assert_eq!(none, None);
    assert!(!all.is_empty());
    assert_eq!(locked, all);
}

/// A quiet P-channel carries only fill: CRC-valid signal units that emit no
/// event. They are what the lock counts, so the channel locks all the same.
#[test]
fn a_channel_carrying_only_fill_locks_to_its_rate() {
    let mut enc = FrameEncoder::new(1200);
    let fill: Vec<u8> = (0..6).flat_map(|_| su::fill_su()).collect();
    let mut bits: Vec<u8> = (0..160).map(|i| (i % 2) as u8).collect();
    for f in 0..12 {
        bits.extend(enc.encode(&fill, f as u8));
    }
    let iq = modulate(&bits, 1200.0, CHANNEL_RATE, 20.0, 0.5);
    let mut dec = AeroChannelDecoder::new(CHANNEL_RATE, 0.0).unwrap();
    let mut events = 0;
    for chunk in iq.chunks(4096) {
        events += dec.process(chunk).len();
    }
    assert_eq!(events, 0, "fill emits nothing");
    assert_eq!(dec.locked_bit_rate(), Some(1200));
}
