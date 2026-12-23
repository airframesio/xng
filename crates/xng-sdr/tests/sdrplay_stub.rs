//! The native SDRplay backend against a stand-in API library compiled from
//! SDRplay's real headers (`tests/sdrplay_stub/sdrplay_stub.c`), so every
//! structure the backend fills in is read back through the C layout.
//!
//! Skipped unless `XNG_SDRPLAY_STUB` names the built stub: building it needs
//! SDRplay's headers, which are not in this repository.
#![cfg(feature = "sdrplay")]

use num_complex::Complex;
use std::collections::HashMap;
use xng_sdr::sdrplay::{self, Model, SdrplayConfig, SdrplayIqSource};
use xng_sdr::IqSource;

/// The stub's log, one `key=value` map per call it recorded.
fn log(path: &std::path::Path) -> Vec<(String, HashMap<String, String>)> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| {
            let mut it = l.split_whitespace();
            let what = it.next().unwrap_or("").to_owned();
            (what, it.filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect())
        })
        .collect()
}

fn read_some(src: &mut SdrplayIqSource, n: usize) -> Vec<Complex<f32>> {
    let mut out = Vec::new();
    let mut buf = vec![Complex::new(0.0f32, 0.0); 4096];
    while out.len() < n {
        let got = src.read(&mut buf).expect("read");
        out.extend_from_slice(&buf[..got]);
    }
    out
}

#[test]
fn the_backend_drives_the_api_as_the_c_headers_define_it() {
    let Some(stub) = std::env::var_os("XNG_SDRPLAY_STUB") else {
        eprintln!("XNG_SDRPLAY_STUB not set: skipping (see tests/sdrplay_stub/sdrplay_stub.c)");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("stub.log");
    // Before the library is first loaded; this is the only test in the binary.
    unsafe {
        std::env::set_var("XNG_SDRPLAY_API", &stub);
        std::env::set_var("STUB_LOG", &log_path);
    }
    let hw: u8 = std::env::var("STUB_HWVER").ok().and_then(|v| v.parse().ok()).unwrap_or(255);
    let model = Model::from_hw_ver(hw);

    assert!(sdrplay::available());
    assert!((sdrplay::api_version().unwrap() - 3.15).abs() < 0.001);
    let devs = sdrplay::enumerate().unwrap();
    assert_eq!(devs.len(), 1);
    assert_eq!((devs[0].serial.as_str(), devs[0].model), ("STUB0001", model));

    // Settings the API refuses come back as errors, and the radio is
    // released for the next open.
    if model == Model::Rsp1A {
        let mut bad = SdrplayConfig::new(2_400_000.0, 131_550_000);
        bad.lna_state = Some(10);
        let e = SdrplayIqSource::open(&bad).err().expect("LNA state 10").to_string();
        assert!(e.contains("0..9"), "{e}");
    }
    let mut wrong = SdrplayConfig::new(2_400_000.0, 131_550_000);
    wrong.serial = Some("NOPE".into());
    let e = SdrplayIqSource::open(&wrong).err().expect("wrong serial").to_string();
    assert!(e.contains("NOPE") && e.contains("STUB0001"), "{e}");

    // HFDL-style: 768 kS/s is the ADC at 3.072 MS/s through decimate-by-4.
    let mut cfg = SdrplayConfig::new(768_000.0, 10_060_000);
    cfg.serial = Some("stub0001".into());
    cfg.if_gr_db = Some(40);
    cfg.lna_state = Some(3);
    cfg.ppm = -0.5;
    cfg.bias = model != Model::Rsp1;
    cfg.rf_notch = model != Model::Rsp1;
    cfg.dab_notch = matches!(model, Model::Rsp1A | Model::Rsp1B | Model::RspDuo | Model::RspDx | Model::RspDxR2);
    cfg.antenna = match model {
        Model::Rsp2 | Model::RspDx | Model::RspDxR2 => Some("Antenna B".into()),
        Model::RspDuo => Some("Tuner 2 50 ohm".into()),
        _ => None,
    };
    let mut src = SdrplayIqSource::open(&cfg).expect("open");
    assert_eq!(src.model(), model);
    assert_eq!(src.serial(), "STUB0001");
    assert_eq!(src.sample_rate(), 768_000.0);
    assert_eq!(src.center_freq_hz(), 10_060_000);
    assert_eq!(src.bandwidth_hz(), 600_000.0);
    // While it is open nobody else can have it.
    assert!(sdrplay::enumerate().unwrap().is_empty());

    let entries = log(&log_path);
    let (what, init) = entries.last().unwrap();
    assert_eq!(what, "init");
    let v = |k: &str| init.get(k).unwrap_or_else(|| panic!("no {k}")).as_str();
    assert_eq!(v("fs"), "3072000.0");
    assert_eq!(v("ppm"), "-0.500");
    assert_eq!(v("rf"), "10060000.0");
    assert_eq!((v("bw"), v("if")), ("600", "0"));
    assert_eq!((v("dec_en"), v("dec"), v("wide")), ("1", "4", "1"));
    assert_eq!((v("agc"), v("setpoint"), v("grdb"), v("lna")), ("0", "-30", "40", "3"));
    assert_eq!((v("dc"), v("iq"), v("dccal"), v("track")), ("1", "1", "4", "63"));
    match model {
        Model::Rsp1A | Model::Rsp1B => assert_eq!((v("1a_bias"), v("1a_notch"), v("1a_dab")), ("1", "1", "1")),
        Model::Rsp2 => assert_eq!((v("r2_bias"), v("r2_amport"), v("r2_ant"), v("r2_notch")), ("1", "0", "6", "1")),
        Model::RspDuo => {
            assert_eq!(v("tuner"), "2");
            assert_eq!((v("duo_bias"), v("duo_amport"), v("duo_notch"), v("duo_dab")), ("1", "0", "1", "1"));
        }
        Model::RspDx | Model::RspDxR2 => {
            assert_eq!((v("dx_bias"), v("dx_ant"), v("dx_notch"), v("dx_dab"), v("dx_hdr")), ("1", "1", "1", "1", "0"))
        }
        _ => {}
    }

    // The stub's tone is half scale: I and Q arrive in the right arrays, at
    // the right scale.
    let samples = read_some(&mut src, 50_000);
    for s in &samples[..2000] {
        assert!((s.norm() - 0.5).abs() < 0.001, "{s}");
    }
    assert!(samples.windows(2).take(2000).all(|w| (w[1] * w[0].conj()).arg() > 0.0), "tone turns the wrong way");
    let h = src.stream_health().unwrap();
    assert_eq!(h.dropped_samples, 0, "{:?}", h.detail);

    // A retune reaches the API, and reading resumes.
    src.retune(13_270_000).unwrap();
    assert_eq!(src.center_freq_hz(), 13_270_000);
    let entries = log(&log_path);
    let (what, upd) = entries.last().unwrap();
    assert_eq!((what.as_str(), upd["reason"].as_str(), upd["rf"].as_str()), ("update", "00020000", "13270000.0"));
    read_some(&mut src, 20_000);
    assert!(src.retune(3_000_000_000).is_err());

    // An ADC overload is counted and acknowledged.
    src.retune(1_000_001).unwrap();
    let entries = log(&log_path);
    assert!(entries.iter().any(|(w, e)| w == "update" && e["reason"] == "04000000"), "no overload ack");
    assert!(src.stream_health().unwrap().detail.unwrap().contains("adc_overloads=1"));

    // Samples missing from the API's numbering are counted exactly.
    read_some(&mut src, 60_000);
    src.retune(1_000_002).unwrap();
    read_some(&mut src, 60_000);
    let h = src.stream_health().unwrap();
    assert_eq!(h.dropped_samples, 5000, "{:?}", h.detail);

    // Unplugged: the next read says so.
    src.retune(1_000_003).unwrap();
    let mut buf = vec![Complex::new(0.0f32, 0.0); 16];
    let e = src.read(&mut buf).unwrap_err().to_string();
    assert!(e.contains("unplugged"), "{e}");

    // Closing stops the stream and frees the radio.
    drop(src);
    let entries = log(&log_path);
    let tail: Vec<&str> = entries.iter().rev().take(2).map(|(w, _)| w.as_str()).collect();
    assert_eq!(tail, ["release", "uninit"]);
    assert_eq!(sdrplay::enumerate().unwrap().len(), 1);

    // A low-IF rate, on AGC: 2 MS/s is the ADC at 6 MS/s with a 1620 kHz IF.
    let cfg = SdrplayConfig::new(2_000_000.0, 131_550_000);
    let mut src = SdrplayIqSource::open(&cfg).expect("reopen");
    let entries = log(&log_path);
    let init = &entries.last().unwrap().1;
    assert_eq!((init["fs"].as_str(), init["if"].as_str(), init["bw"].as_str()), ("6000000.0", "1620", "1536"));
    assert_eq!((init["dec_en"].as_str(), init["dec"].as_str(), init["wide"].as_str()), ("0", "1", "0"));
    assert_eq!((init["agc"].as_str(), init["lna"].as_str()), ("4", "0"));
    read_some(&mut src, 10_000);
}
