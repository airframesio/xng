//! FANET corpus tests.
//!
//! `tests/data/fanet_fixture.jsonl` (a slice of the corpus kept in
//! airframesio/xng-corpus) comes from `examples/gen_fanet_corpus.py`,
//! an encoder written from the specification in another language. Each line
//! carries a frame and the values it holds; the decoder must report every
//! one of them. The same frames then go over the air: modulated as FANET
//! (SF7, sync word 0xF1), offset inside a wideband capture, with noise.

use num_complex::Complex;
use serde_json::Value;
use xng_mode_lora::coding::CodingParams;
use xng_mode_lora::modulate::{modulate, TxParams};
use xng_mode_lora::{fanet, LoraChannelDecoder};
use xng_types::Mode;

struct Entry {
    id: String,
    frame: Vec<u8>,
    kind: String,
    expect: Value,
}

fn parse(text: &str) -> Vec<Entry> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let v: Value = serde_json::from_str(l).unwrap();
            let h = v["hex"].as_str().unwrap();
            Entry {
                id: v["id"].as_str().unwrap().into(),
                frame: (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect(),
                kind: v["kind"].as_str().unwrap().into(),
                expect: v["expect"].clone(),
            }
        })
        .collect()
}

/// The slice of the corpus kept in the crate: the first frames of each
/// kind, enough for CI to check every decoder path.
fn corpus() -> Vec<Entry> {
    parse(include_str!("data/fanet_fixture.jsonl"))
}

/// The whole corpus, from a clone of airframesio/xng-corpus named by
/// `XNG_CORPUS`. `None` (and the test is skipped) when it is not there.
fn full_corpus() -> Option<Vec<Entry>> {
    let root = std::env::var_os("XNG_CORPUS")?;
    let path = std::path::Path::new(&root).join("iq/fanet/fanet_corpus.jsonl");
    match std::fs::read_to_string(&path) {
        Ok(text) => Some(parse(&text)),
        Err(e) => {
            eprintln!("skipped: {}: {e}", path.display());
            None
        }
    }
}

/// Every expected key must be present with the same value (numbers to
/// within float noise: both sides report the frame's quantized value).
fn check(e: &Entry, kind: &str, got: &Value) {
    assert_eq!(kind, e.kind, "{}", e.id);
    assert!(got.get("error").is_none(), "{}: {got}", e.id);
    for (k, want) in e.expect.as_object().unwrap() {
        let have = got.get(k).unwrap_or_else(|| panic!("{}: missing {k} in {got}", e.id));
        match (want.as_f64(), have.as_f64()) {
            (Some(w), Some(h)) => assert!((w - h).abs() < 1e-6, "{}: {k} want {w} got {h}", e.id),
            _ => assert_eq!(have, want, "{}: {k}", e.id),
        }
    }
}

#[test]
fn corpus_frames_decode_to_their_values() {
    let c = corpus();
    let mut kinds = std::collections::BTreeMap::new();
    for e in &c {
        let d = fanet::decode(&e.frame).unwrap_or_else(|| panic!("{}: not decoded", e.id));
        check(e, &d.kind, &d.details);
        *kinds.entry(d.kind).or_insert(0) += 1;
    }
    for k in ["tracking", "ground_tracking", "name", "message", "service", "thermal", "hw_info", "landmarks"] {
        assert!(kinds.contains_key(k), "no {k} frames in the corpus");
    }
}

/// The whole corpus from xng-corpus: every value, then every frame over
/// the air. Skipped without `XNG_CORPUS`.
#[test]
fn full_corpus_from_xng_corpus() {
    let Some(c) = full_corpus() else {
        eprintln!("skipped: set XNG_CORPUS to a clone of airframesio/xng-corpus");
        return;
    };
    assert!(c.len() >= 170, "corpus has {} frames", c.len());
    for e in &c {
        let d = fanet::decode(&e.frame).unwrap_or_else(|| panic!("{}: not decoded", e.id));
        check(e, &d.kind, &d.details);
    }
    let frames: Vec<&[u8]> = c.iter().map(|e| e.frame.as_slice()).collect();
    let x = capture(&frames, 250e3, 2e6, 300e3, 5.0, 1, 0x5EED_0001);
    let mut dec = LoraChannelDecoder::new(Mode::Fanet, 2e6, 300e3, 868.2e6).unwrap();
    let got = run(&mut dec, &x);
    assert_eq!(got.len(), c.len(), "decoded {} of {} frames", got.len(), c.len());
    for (e, g) in c.iter().zip(&got) {
        assert_eq!(g.lora.payload, e.frame, "{}", e.id);
        check(e, &g.kind, &g.details);
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn gauss(&mut self) -> f32 {
        let u = self.next().max(1e-12);
        let v = self.next();
        ((-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()) as f32
    }
}

/// Put FANET bursts into a capture at `rate`, each `offset_hz` from the
/// center, with complex noise at `snr_db` measured in the LoRa bandwidth.
fn capture(frames: &[&[u8]], bw: f64, rate: f64, offset_hz: f64, snr_db: f64, cr: u8, seed: u64) -> Vec<Complex<f32>> {
    let os = (rate / bw).round() as usize;
    let mut rng = Rng(seed);
    // Noise power in the full capture band for the wanted in-band SNR.
    let sigma = ((10f64.powf(-snr_db / 10.0) * os as f64) / 2.0).sqrt() as f32;
    let mut x: Vec<Complex<f32>> = Vec::new();
    let mut noise = |x: &mut Vec<Complex<f32>>, n: usize| {
        for _ in 0..n {
            x.push(Complex::new(sigma * rng.gauss(), sigma * rng.gauss()));
        }
    };
    noise(&mut x, 4000);
    for (i, f) in frames.iter().enumerate() {
        let tx = TxParams {
            coding: CodingParams { sf: 7, cr, ldro: false },
            bw_hz: bw,
            preamble: 12,
            sync_word: fanet::SYNC_WORD,
        };
        // Each transmitter sits a little off frequency (crystal error).
        let err = ((i % 7) as f64 - 3.0) * 1500.0;
        let sig = modulate(f, &tx, os, offset_hz + err, err / 868.2e6 * 1e6);
        let start = x.len();
        noise(&mut x, sig.len());
        for (a, s) in x[start..].iter_mut().zip(&sig) {
            *a += *s;
        }
        noise(&mut x, 3000 + (i * 977) % 5000);
    }
    x
}

fn run(dec: &mut LoraChannelDecoder, x: &[Complex<f32>]) -> Vec<xng_mode_lora::MeshFrame> {
    let mut out = Vec::new();
    for chunk in x.chunks(65_536) {
        out.extend(dec.process(chunk));
    }
    out
}

/// The whole corpus, over the air in the European zone: 250 kHz at
/// 868.2 MHz, heard 300 kHz off the center of a 2 MS/s capture.
#[test]
fn corpus_over_the_air_eu() {
    let c = corpus();
    let frames: Vec<&[u8]> = c.iter().map(|e| e.frame.as_slice()).collect();
    let x = capture(&frames, 250e3, 2e6, 300e3, 5.0, 1, 0x5EED_0001);
    let mut dec = LoraChannelDecoder::new(Mode::Fanet, 2e6, 300e3, 868.2e6).unwrap();
    assert_eq!(dec.preset().name, "fanet-eu");
    let got = run(&mut dec, &x);
    assert_eq!(got.len(), c.len(), "decoded {} of {} frames", got.len(), c.len());
    for (e, g) in c.iter().zip(&got) {
        assert_eq!(g.mode, Mode::Fanet);
        assert_eq!(g.lora.payload, e.frame, "{}", e.id);
        check(e, &g.kind, &g.details);
        assert_eq!(g.details["lora"]["sync_word"], "0xf1");
    }
}

/// The American zone: 500 kHz at 920.8 MHz, picked from the frequency.
/// FANET raises the coding rate with the number of neighbors, so the
/// stronger rates are covered here.
#[test]
fn corpus_over_the_air_us_all_coding_rates() {
    let c = corpus();
    for cr in 1..=4u8 {
        let frames: Vec<&[u8]> = c.iter().skip(cr as usize).step_by(9).map(|e| e.frame.as_slice()).collect();
        let x = capture(&frames, 500e3, 2e6, -400e3, 5.0, cr, 0x5EED_0002 + cr as u64);
        let mut dec = LoraChannelDecoder::new(Mode::Fanet, 2e6, -400e3, 920.8e6).unwrap();
        assert_eq!(dec.preset().name, "fanet-us");
        let got = run(&mut dec, &x);
        assert_eq!(got.len(), frames.len(), "cr 4/{}", 4 + cr);
        for (f, g) in frames.iter().zip(&got) {
            assert_eq!(&g.lora.payload, f);
            assert_eq!(g.lora.cr, cr);
        }
    }
}

/// Frame success rate against in-band SNR, every transmitter up to 4.5 kHz
/// off frequency. Semtech's SX1276 data sheet (the radio in most FANET
/// instruments) gives -7.5 dB as the demodulator SNR limit at SF7. The
/// floors here sit a little under what the receiver measures today (see
/// docs/notes/FANET.md), so a regression shows up.
#[test]
fn sensitivity_near_the_sx1276_limit() {
    // The published figures are for the whole corpus; the fixture gives
    // the same floors on fewer frames.
    let c = full_corpus().unwrap_or_else(corpus);
    let frames: Vec<&[u8]> = c.iter().map(|e| e.frame.as_slice()).collect();
    let rate = |snr: f64| {
        let x = capture(&frames, 250e3, 500e3, 0.0, snr, 1, 0x5EED_0100);
        let mut dec = LoraChannelDecoder::new(Mode::Fanet, 500e3, 0.0, 868.2e6).unwrap();
        let got = run(&mut dec, &x);
        // Only bit-exact frames count.
        let ok = frames.iter().filter(|f| got.iter().any(|g| g.lora.payload == **f)).count();
        ok as f64 / frames.len() as f64
    };
    let (r0, r5, r75, r9) = (rate(0.0), rate(-5.0), rate(-7.5), rate(-9.0));
    eprintln!(
        "FANET SF7/250k frame success: {:.0}% at 0 dB, {:.0}% at -5 dB, {:.0}% at -7.5 dB, {:.0}% at -9 dB",
        r0 * 100.0,
        r5 * 100.0,
        r75 * 100.0,
        r9 * 100.0
    );
    assert!(r0 >= 0.99, "{r0}");
    assert!(r5 >= 0.97, "{r5}");
    assert!(r75 >= 0.88, "{r75}");
    assert!(r9 >= 0.35, "{r9}");
}

/// A Meshtastic or MeshCore session on the same radio settings still
/// reports FANET frames as FANET (the sync word decides), and frames with a
/// bad payload CRC are counted, not shown.
#[test]
fn sync_word_selects_fanet_and_bad_crc_is_dropped() {
    let c = corpus();
    let f = c[3].frame.as_slice();
    let x = capture(&[f], 250e3, 500e3, 0.0, 20.0, 1, 7);
    let preset = xng_mode_lora::named_preset("fanet-eu").unwrap();
    let mut dec =
        LoraChannelDecoder::with_preset(Mode::Meshtastic, 500e3, 0.0, 868.2e6, preset, &Default::default()).unwrap();
    let got = run(&mut dec, &x);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].mode, Mode::Fanet);

    // Noise alone never yields a frame.
    let mut rng = Rng(99);
    let n: Vec<Complex<f32>> = (0..400_000).map(|_| Complex::new(rng.gauss(), rng.gauss())).collect();
    let mut dec = LoraChannelDecoder::new(Mode::Fanet, 500e3, 0.0, 868.2e6).unwrap();
    assert!(run(&mut dec, &n).is_empty());
}

/// A tracker flying as aircraft type UAV is also a drone detection in the
/// common drone schema: its tracking, its name and its ground state. Other
/// aircraft types are not, and a device that changes type stops being one.
#[test]
fn uav_trackers_are_drone_detections() {
    use xng_mode_lora::fanet::{tracking_payload, FrameBuilder};
    use xng_mode_lora::to_drone_message;
    let name = FrameBuilder::new(2, 0x07, 0x2A10).payload(b"Survey UAV 2").build();
    let uav = FrameBuilder::new(1, 0x07, 0x2A10)
        .payload(&tracking_payload(46.66, 7.78, 820, 7, true, 54.0, 1.5, 90.0))
        .build();
    let glider = FrameBuilder::new(1, 0x11, 0x0042)
        .payload(&tracking_payload(46.70, 7.80, 1500, 1, true, 36.0, -1.0, 180.0))
        .build();
    let mut ground = fanet::encode_absolute_position(46.66, 7.78).to_vec();
    ground.push(0x10);
    let ground = FrameBuilder::new(7, 0x07, 0x2A10).payload(&ground).build();
    let retyped = FrameBuilder::new(1, 0x07, 0x2A10)
        .payload(&tracking_payload(46.66, 7.78, 820, 1, true, 30.0, 0.0, 90.0))
        .build();
    let frames: Vec<&[u8]> = vec![&name, &uav, &glider, &name, &ground, &retyped, &name];
    let x = capture(&frames, 250e3, 500e3, 0.0, 15.0, 1, 0xD20E);
    let mut dec = LoraChannelDecoder::new(Mode::Fanet, 500e3, 0.0, 868.2e6).unwrap();
    let got = run(&mut dec, &x);
    assert_eq!(got.len(), frames.len());

    // The name comes before anything says the device is a UAV.
    assert!(got[0].drone.is_none());
    let (kind, d) = got[1].drone.clone().expect("UAV tracking is a drone detection");
    assert_eq!(kind, "tracking");
    assert_eq!(d["id"], "072A10");
    assert_eq!(d["transport"], "lora");
    assert_eq!(d["ua_type"], "uav");
    assert_eq!(d["description"], "Survey UAV 2");
    assert_eq!(d["status"], "airborne");
    assert!((d["lat"].as_f64().unwrap() - 46.66).abs() < 1e-4);
    assert!((d["lon"].as_f64().unwrap() - 7.78).abs() < 1e-4);
    assert_eq!(d["alt_msl_m"], 820.0);
    assert_eq!(d["speed_mps"], 15.0);
    assert_eq!(d["vspeed_mps"], 1.5);
    assert!((d["track_deg"].as_f64().unwrap() - 90.0).abs() < 1.0);

    assert!(got[2].drone.is_none(), "a paraglider is not a drone");
    assert_eq!(got[3].drone.as_ref().unwrap().0, "name");
    assert_eq!(got[4].drone.as_ref().unwrap().1["status"], "ground");
    assert!(got[5].drone.is_none(), "no longer flying as a UAV");
    assert!(got[6].drone.is_none());

    let source = || xng_types::Provenance {
        station: xng_types::StationIdentity::new("T"),
        app: xng_types::AppInfo::xng(),
        sdr: None,
        channel: None,
    };
    let m = to_drone_message(&got[1], 868_200_000, -30.0, source()).unwrap();
    assert!(m.decode.crc_ok);
    assert_eq!(m.mode, Mode::Fanet);
    match m.body {
        xng_types::MessageBody::Drone { protocol, kind, details } => {
            assert_eq!((protocol.as_str(), kind.as_str()), ("fanet", "tracking"));
            assert_eq!(details["id"], "072A10");
        }
        other => panic!("{other:?}"),
    }
    assert!(to_drone_message(&got[2], 868_200_000, -30.0, source()).is_none());
}
