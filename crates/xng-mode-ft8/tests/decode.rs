//! End-to-end checks on generated signals and on the `ft8code` vectors.

use num_complex::Complex;
use xng_mode_ft8::protocol::synth;
use xng_mode_ft8::{CallHash, Ft8ChannelDecoder, Options, Protocol, Session, SlotDecoder};

fn bits(s: &str) -> u128 {
    s.bytes().fold(0u128, |a, b| (a << 1) | (b - b'0') as u128)
}

fn vectors() -> Vec<(String, u128)> {
    include_str!("data/ft8code_vectors.tsv")
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let (text, b) = l.split_once('\t').unwrap();
            (text.to_string(), bits(b))
        })
        .collect()
}

fn add_noise(x: &mut [f32], sigma: f32, seed: u64) {
    let mut s = seed.max(1);
    let mut rnd = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        ((s >> 11) as f64 / (1u64 << 53) as f64) as f32
    };
    for v in x {
        let g = (-2.0 * rnd().max(1e-12).ln()).sqrt() * (std::f32::consts::TAU * rnd()).cos();
        *v += sigma * g;
    }
}

/// Amplitude of a tone that sits `snr_db` above noise of deviation `sigma`
/// measured in 2500 Hz.
fn amplitude(sigma: f32, snr_db: f64) -> f32 {
    let noise = (sigma * sigma) as f64 * 2500.0 / 6000.0;
    (2.0 * noise * 10f64.powf(snr_db / 10.0)).sqrt() as f32
}

/// Every message type `ft8code` prints unpacks to the same text.
#[test]
fn unpack_matches_ft8code() {
    let v = vectors();
    assert!(v.len() >= 50);
    // Messages with hashed calls print the call only once it has been heard.
    let mut hash = CallHash::new();
    for (text, _) in &v {
        for w in text.split_whitespace() {
            let w = w.trim_matches(|c| c == '<' || c == '>');
            if w.len() >= 3
                && w.bytes().any(|b| b.is_ascii_digit())
                && w.bytes().any(|b| b.is_ascii_uppercase())
            {
                hash.insert(w);
            }
        }
    }
    for (text, b) in &v {
        let u = xng_mode_ft8::message::unpack77(*b, &hash)
            .unwrap_or_else(|| panic!("no unpack: {text}"));
        assert_eq!(&u.text, text);
    }
}

fn round_trip(protocol: Protocol, snr_db: f64, floor: usize) {
    let v = vectors();
    let msgs: Vec<&(String, u128)> = v.iter().filter(|(t, _)| !t.contains('<')).take(6).collect();
    let sigma = 0.05;
    let mut audio = vec![0f32; protocol.period_samples()];
    for (i, (_, b)) in msgs.iter().enumerate() {
        let f0 = 400.0 + 350.0 * i as f64;
        let dt = -0.4 + 0.2 * i as f64;
        for (a, s) in audio
            .iter_mut()
            .zip(synth(protocol, *b, f0, dt, amplitude(sigma, snr_db)))
        {
            *a += s;
        }
    }
    add_noise(&mut audio, sigma, 42);
    let out =
        SlotDecoder::new(protocol, Options::max()).decode_slot(&audio, None, &mut Session::new());
    let mut found = 0;
    for (i, (text, _)) in msgs.iter().enumerate() {
        if let Some(d) = out.iter().find(|d| &d.message.text == text) {
            found += 1;
            assert!(
                (d.freq_hz as f64 - (400.0 + 350.0 * i as f64)).abs() < 0.35 * protocol.baud(),
                "{text}: {} Hz",
                d.freq_hz
            );
            assert!(
                (d.dt_s as f64 - (-0.4 + 0.2 * i as f64)).abs() < 0.05,
                "{text}: dt {}",
                d.dt_s
            );
            assert!(
                (d.snr_db as f64 - snr_db).abs() < 2.5,
                "{text}: snr {}",
                d.snr_db
            );
        }
    }
    assert!(found >= floor, "{} of {} at {snr_db} dB", found, msgs.len());
    assert_eq!(
        out.len(),
        found,
        "extra decodes: {:?}",
        out.iter().map(|d| &d.message.text).collect::<Vec<_>>()
    );
}

#[test]
fn ft8_round_trip_strong() {
    round_trip(Protocol::Ft8, 0.0, 6);
}

#[test]
fn ft8_round_trip_weak() {
    round_trip(Protocol::Ft8, -19.0, 5);
}

#[test]
fn ft4_round_trip_strong() {
    round_trip(Protocol::Ft4, 0.0, 6);
}

#[test]
fn ft4_round_trip_weak() {
    round_trip(Protocol::Ft4, -15.0, 5);
}

/// Noise alone must produce nothing, in either protocol.
#[test]
fn noise_gives_no_decodes() {
    for protocol in [Protocol::Ft8, Protocol::Ft4] {
        let mut session = Session::new();
        for seed in 1..=4 {
            let mut audio = vec![0f32; protocol.period_samples()];
            add_noise(&mut audio, 0.05, seed * 1000 + 7);
            let out =
                SlotDecoder::new(protocol, Options::max()).decode_slot(&audio, None, &mut session);
            assert!(
                out.is_empty(),
                "{:?}",
                out.iter().map(|d| &d.message.text).collect::<Vec<_>>()
            );
        }
    }
}

/// The xng channel path: a 48 kHz capture whose centre is 7 kHz below the
/// dial frequency, three periods long, the middle one holding the signals.
#[test]
fn channel_decoder_finds_signals_in_iq() {
    let v = vectors();
    let (rate, dial_offset) = (48_000.0f64, 7_000.0f64);
    for protocol in [Protocol::Ft8, Protocol::Ft4] {
        let n = (protocol.period_s() * rate) as usize;
        let mut iq = vec![Complex::new(0f32, 0f32); 3 * n];
        let mut re = vec![0f32; 3 * n];
        let mut im = vec![0f32; 3 * n];
        add_noise(&mut re, 0.02, 5);
        add_noise(&mut im, 0.02, 6);
        // Each message as a complex 8-FSK (or 4-FSK) signal above the dial frequency.
        let msgs: Vec<&(String, u128)> =
            v.iter().filter(|(t, _)| !t.contains('<')).take(3).collect();
        for (i, (_, b)) in msgs.iter().enumerate() {
            let f0 = dial_offset + 600.0 + 500.0 * i as f64;
            let tones = protocol.tones_of_message(*b);
            let sps = (protocol.nsps() as f64 * rate / 12_000.0) as usize;
            let sig =
                xng_mode_ft8::protocol::gfsk(&tones, f0, protocol.baud(), protocol.bt(), sps, rate);
            let at = n + (protocol.nominal_start_s() * rate) as usize;
            for (k, z) in sig.iter().enumerate() {
                re[at + k] += 0.01 * z.re;
                im[at + k] += 0.01 * z.im;
            }
        }
        for k in 0..iq.len() {
            iq[k] = Complex::new(re[k], im[k]);
        }
        let mut dec = Ft8ChannelDecoder::new(protocol, rate, dial_offset, false).unwrap();
        dec.undated_replay();
        let mut out = Vec::new();
        for chunk in iq.chunks(16_384) {
            out.extend(dec.process(chunk));
        }
        out.extend(dec.finish());
        assert_eq!(
            out.len(),
            msgs.len(),
            "{:?}",
            out.iter()
                .map(|d| &d.decode.message.text)
                .collect::<Vec<_>>()
        );
        for (i, (text, _)) in msgs.iter().enumerate() {
            let d = out
                .iter()
                .find(|d| &d.decode.message.text == text)
                .unwrap_or_else(|| panic!("missing {text}"));
            assert!(
                (d.decode.freq_hz as f64 - (600.0 + 500.0 * i as f64)).abs()
                    < 0.35 * protocol.baud()
            );
            assert!(d.decode.dt_s.abs() < 0.05, "dt {}", d.decode.dt_s);
        }
    }
}

fn read_wav(path: &str) -> Vec<f32> {
    let b = std::fs::read(path).expect("read wav");
    let mut pos = 12;
    while pos + 8 <= b.len() {
        let len = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if &b[pos..pos + 4] == b"data" {
            let end = (pos + 8 + len).min(b.len());
            return b[pos + 8..end]
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                .collect();
        }
        pos += 8 + len + (len & 1);
    }
    Vec::new()
}

/// A real 20 m recording (ft8_lib's `test/wav/20m_busy/test_01.wav`, MIT):
/// every message in the list that ships with it must be decoded. On this
/// file WSJT-X 2.7.0-rc3 `jt9 -8 -d 3` gives 27 messages and xng 30.
#[test]
fn real_recording_20m() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data");
    let audio = read_wav(&format!("{dir}/ft8_20m_busy_01.wav"));
    let mut hash = CallHash::default();
    let out = SlotDecoder::new(Protocol::Ft8, Options::max()).decode(&audio, &mut hash);
    let texts: std::collections::HashSet<String> =
        out.iter().map(|d| d.message.text.clone()).collect();
    let expected = std::fs::read_to_string(format!("{dir}/ft8_20m_busy_01.txt")).unwrap();
    let mut n = 0;
    for line in expected.lines() {
        let Some((_, text)) = line.split_once("~") else {
            continue;
        };
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(texts.contains(&text), "missing {text:?}; got {texts:?}");
        n += 1;
    }
    assert_eq!(n, 24);
    assert!(texts.len() >= 29, "{} decodes", texts.len());
}
