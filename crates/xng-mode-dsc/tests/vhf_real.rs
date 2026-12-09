//! VHF DSC (channel 70) on real off-air recordings.
//!
//! The WAVs are FM-demodulated audio (16 kHz mono, UK south coast, RTL-SDR)
//! from the MIT-licensed vhf-dsc project (James Blackwell); see
//! `tests/testdata/vhf/LICENSE` and PROVENANCE.md. Each is also run through the
//! IQ path by FM-modulating the audio back onto a carrier.

use num_complex::Complex;
use std::path::PathBuf;
use xng_mode_dsc::vhf::VhfDscDecoder;
use xng_mode_dsc::{Category, DscMessage, FirstCommand, Format, NatureOfDistress};

fn wav(name: &str) -> (Vec<f32>, f64) {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/testdata/vhf").join(name);
    let b = std::fs::read(&p).unwrap_or_else(|e| panic!("{p:?}: {e}"));
    assert_eq!(&b[0..4], b"RIFF");
    let rate = u32::from_le_bytes(b[24..28].try_into().unwrap()) as f64;
    // Find the data chunk.
    let mut i = 12;
    while &b[i..i + 4] != b"data" {
        let len = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        i += 8 + len;
    }
    let len = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
    let data = &b[i + 8..i + 8 + len];
    let s = data.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect();
    (s, rate)
}

fn decode_audio(name: &str) -> Vec<DscMessage> {
    let (audio, rate) = wav(name);
    let mut d = VhfDscDecoder::new_audio(rate);
    let mut out = Vec::new();
    for c in audio.chunks(1000) {
        out.extend(d.process_audio(c));
    }
    out.extend(d.flush());
    out
}

/// FM-modulate the audio (±3 kHz peak deviation) at 48 kS/s, 10 kHz off
/// center, and decode it as IQ.
fn decode_iq(name: &str) -> Vec<DscMessage> {
    let (audio, rate) = wav(name);
    let iq_rate = 48_000.0;
    let up = (iq_rate / rate) as usize;
    let peak = audio.iter().fold(0f32, |m, &x| m.max(x.abs())).max(1e-6);
    let mut ph = 0f64;
    let mut iq = Vec::with_capacity(audio.len() * up);
    let off = 10_000.0;
    for &a in &audio {
        for _ in 0..up {
            let f = off + 3_000.0 * (a / peak) as f64;
            ph += 2.0 * std::f64::consts::PI * f / iq_rate;
            iq.push(Complex::from_polar(1.0f32, ph as f32));
        }
    }
    let mut d = VhfDscDecoder::new(iq_rate, off).unwrap();
    let mut out = Vec::new();
    for c in iq.chunks(4096) {
        out.extend(d.process(c));
    }
    out.extend(d.flush());
    out
}

struct Case {
    file: &'static str,
    format: Format,
    from: &'static str,
    extra: fn(&DscMessage),
}

const CASES: &[Case] = &[
    Case {
        file: "individual_call.wav",
        format: Format::IndividualStationCall,
        from: "002275200",
        extra: |m| assert_eq!(m.channel, Some(68)),
    },
    Case {
        file: "individual_call_2.wav",
        format: Format::IndividualStationCall,
        from: "002275100",
        extra: |m| assert_eq!(m.to.as_deref(), Some("209479000")),
    },
    Case {
        file: "distress_relay.wav",
        format: Format::AllShipsCall,
        from: "002275300",
        extra: |m| {
            assert_eq!(m.tc1, Some(FirstCommand::DistressAlertRelay));
            assert_eq!(m.nature, Some(NatureOfDistress::UndesignatedDistress));
            assert_eq!(m.position.as_deref(), Some("48 11N 004 36W"));
            assert_eq!(m.time.as_deref(), Some("01:31"));
            assert_eq!(m.distress_mmsi, None);
        },
    },
    Case {
        file: "all_ships_call.wav",
        format: Format::AllShipsCall,
        from: "002320014",
        extra: |m| {
            assert_eq!(m.category, Category::Urgency);
            assert_eq!(m.channel, Some(16));
        },
    },
    Case {
        file: "distress_acknowledgement.wav",
        format: Format::AllShipsCall,
        from: "002275200",
        extra: |m| {
            assert_eq!(m.tc1, Some(FirstCommand::DistressAcknowledgement));
            assert_eq!(m.distress_mmsi.as_deref(), Some("972422152"));
            assert_eq!(m.position, None);
        },
    },
];

fn check(c: &Case, got: &[DscMessage]) {
    assert_eq!(got.len(), 1, "{}: {:?}", c.file, got.iter().map(|m| m.to_json()).collect::<Vec<_>>());
    let m = &got[0];
    eprintln!("{}: {}", c.file, m.to_json());
    assert_eq!(m.format, c.format, "{}", c.file);
    assert_eq!(m.from.as_deref(), Some(c.from), "{}", c.file);
    assert_eq!(m.status, "OK", "{}: ECC", c.file);
    (c.extra)(m);
}

#[test]
fn real_vhf_audio() {
    for c in CASES {
        check(c, &decode_audio(c.file));
    }
    assert!(decode_audio("noise.wav").is_empty(), "noise must decode nothing");
}

#[test]
fn real_vhf_through_iq() {
    for c in CASES {
        check(c, &decode_iq(c.file));
    }
    assert!(decode_iq("noise.wav").is_empty(), "noise must decode nothing");
}

