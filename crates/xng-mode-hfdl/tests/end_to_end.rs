//! HFDL RF loopback at all four data rates.

use num_complex::Complex;
use xng_mode_hfdl::modulate::{burst_symbols, modulate};
use xng_mode_hfdl::{fec::SETTINGS, pdu, HfdlChannelDecoder, CHANNEL_RATE};

struct Noise(u64);
impl Noise {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 as f32 / u64::MAX as f32) * 2.0 - 1.0
    }
}

fn acars_mpdu() -> Vec<u8> {
    let block = xng_acars::block::build(
        '2', "N471XG", None, "B6", '4', Some("M11A"), Some("UA0042"),
        "/BOMASAI.ADS.VT-ANB072501A070A988CA73248F0E5DC10200000F5EE1ABC000102B885E0A19F5",
        false,
    );
    pdu::build_mpdu_downlink(3, 0xC7, &[pdu::build_lpdu_acars(&block)])
}

fn run(setting_idx: usize, payload: &[u8], cfo: f64, offset: f64) -> Vec<pdu::HfdlEvent> {
    let s = &SETTINGS[setting_idx];
    assert!(payload.len() <= s.payload_bytes(), "payload too big for setting");
    let syms = burst_symbols(payload, s);
    // The decoder applies the +1440 Hz subcarrier shift internally, so
    // the modulated burst sits at offset + 1440.
    let mut iq = vec![Complex::new(0.0, 0.0); 3000];
    iq.extend(modulate(&syms, CHANNEL_RATE, offset + 1440.0 + cfo, 0.5));
    iq.extend(vec![Complex::new(0.0, 0.0); 3000]);
    let mut noise = Noise(0xd00d_f00d_0042_4242 + setting_idx as u64);
    for x in &mut iq {
        *x += Complex::new(noise.next() * 0.01, noise.next() * 0.01);
    }
    let mut dec = HfdlChannelDecoder::new(CHANNEL_RATE, offset).unwrap();
    let mut events = Vec::new();
    for chunk in iq.chunks(8192) {
        events.extend(dec.process(chunk));
    }
    events
}

#[test]
fn decodes_spdu_at_300bps() {
    let spdu = pdu::build_spdu(7, 1234, 52);
    let events = run(0, &spdu, 20.0, 0.0);
    let sq = events.iter().find(|e| e.kind == "squitter").expect("squitter decodes");
    assert_eq!(sq.details["gs_id"], 7);
    assert_eq!(sq.details["frame_index"], 1234);
    assert_eq!(sq.details["systable_version"], 52);
}

#[test]
fn decodes_acars_at_600bps() {
    let events = run(1, &acars_mpdu(), -35.0, 0.0);
    let e = events.iter().find(|e| e.kind == "acars").expect("ACARS decodes");
    let b = e.acars.as_ref().unwrap();
    assert!(b.crc_ok);
    assert_eq!(b.core.tail.as_deref(), Some("N471XG"));
    assert_eq!(b.core.app.as_ref().unwrap()["app"], "adsc");
}

#[test]
fn decodes_acars_at_1200bps() {
    let events = run(2, &acars_mpdu(), 50.0, 0.0);
    assert!(events.iter().any(|e| e.kind == "acars" && e.acars.as_ref().unwrap().crc_ok));
}

#[test]
fn decodes_acars_at_1800bps() {
    let events = run(3, &acars_mpdu(), 15.0, 0.0);
    assert!(events.iter().any(|e| e.kind == "acars" && e.acars.as_ref().unwrap().crc_ok));
}

#[test]
fn fec_corrected_is_zero_on_a_clean_burst() {
    // HFDL-5: a noise-free burst carries a valid convolutional codeword,
    // so the Viterbi has nothing to correct. The corrected-symbol count is
    // measured as the Hamming distance to the nearest codeword (the FEC's
    // own definition), which must be exactly 0 here. A constant placeholder
    // would fail this, and so would a non-zero count on perfect input.
    let s = &SETTINGS[1]; // 600 bps, rate-1/2
    let syms = burst_symbols(&acars_mpdu(), s);
    let mut iq = vec![Complex::new(0.0, 0.0); 3000];
    iq.extend(modulate(&syms, CHANNEL_RATE, 1440.0, 0.5)); // no CFO, no noise
    iq.extend(vec![Complex::new(0.0, 0.0); 3000]);
    let mut dec = HfdlChannelDecoder::new(CHANNEL_RATE, 0.0).unwrap();
    let mut events = Vec::new();
    for chunk in iq.chunks(8192) {
        events.extend(dec.process(chunk));
    }
    let e = events
        .iter()
        .find(|e| e.kind == "acars" && e.acars.as_ref().unwrap().crc_ok)
        .expect("clean ACARS decodes");
    assert_eq!(
        e.fec_corrected,
        Some(0),
        "a clean burst is already a valid codeword: zero corrections"
    );
}

#[test]
fn fec_corrected_is_populated_under_noise() {
    // The field must always be set on demod-path events (was hardwired to
    // None before HFDL-5) and stay within the coded-symbol budget.
    let s = &SETTINGS[1];
    let events = run(1, &acars_mpdu(), -35.0, 0.0);
    let e = events.iter().find(|e| e.kind == "acars").expect("ACARS decodes");
    let n = e.fec_corrected.expect("fec_corrected populated on demod path");
    assert!(
        (n as usize) <= s.chips(),
        "corrected count {n} exceeds coded-symbol budget {}",
        s.chips()
    );
}

/// Like `run`, but runs through the full `HfdlChannelDecoder` (which removes
/// the +1440 Hz subcarrier, so the recovered `freq_skew_hz` is the residual
/// CFO) with a controllable noise amplitude. Returns decoded events, which
/// carry the demod-measured `freq_skew_hz`/`snr_db` (HFDL-5).
fn run_quality(setting_idx: usize, payload: &[u8], cfo: f64, noise_amp: f32) -> Vec<pdu::HfdlEvent> {
    let s = &SETTINGS[setting_idx];
    let syms = burst_symbols(payload, s);
    // The decoder applies the +1440 Hz subcarrier shift internally, so the
    // modulated burst sits at 1440 + cfo; the demod then recovers `cfo`.
    let mut iq = vec![Complex::new(0.0, 0.0); 3000];
    iq.extend(modulate(&syms, CHANNEL_RATE, 1440.0 + cfo, 0.5));
    iq.extend(vec![Complex::new(0.0, 0.0); 3000]);
    let mut noise = Noise(0x000a_11ce_5eed_0000 + setting_idx as u64);
    for x in &mut iq {
        *x += Complex::new(noise.next() * noise_amp, noise.next() * noise_amp);
    }
    let mut dec = HfdlChannelDecoder::new(CHANNEL_RATE, 0.0).unwrap();
    let mut events = Vec::new();
    for chunk in iq.chunks(8192) {
        events.extend(dec.process(chunk));
    }
    events
}

#[test]
fn freq_skew_tracks_injected_cfo() {
    // HFDL-5: the demod-reported carrier frequency offset must follow a
    // known injected CFO (genuine modulate -> demod measurement, no
    // self-consistency loopback). Test two distinct offsets so a constant
    // placeholder cannot pass.
    for cfo in [40.0_f64, -55.0] {
        let events = run_quality(1, &acars_mpdu(), cfo, 0.01);
        let e = events.iter().find(|e| e.kind == "acars").expect("ACARS decodes");
        let skew = e.freq_skew_hz.expect("freq_skew_hz populated on demod path") as f64;
        // Recovered estimate within a few Hz of truth at this SNR (observed
        // sub-Hz on these vectors; bound kept loose for noise robustness).
        assert!(
            (skew - cfo).abs() < 5.0,
            "freq_skew_hz {skew} should track injected CFO {cfo}"
        );
    }
}

#[test]
fn snr_db_is_measured_and_ordered() {
    // HFDL-5: the EVM-derived SNR must be populated on demod-path events
    // and must DECREASE as channel noise increases (a fabricated constant
    // would fail the ordering). Both runs share the same payload/CFO.
    let clean = run_quality(1, &acars_mpdu(), 0.0, 0.004);
    let noisy = run_quality(1, &acars_mpdu(), 0.0, 0.05);
    let ec = clean.iter().find(|e| e.kind == "acars").expect("clean ACARS decodes");
    let en = noisy.iter().find(|e| e.kind == "acars").expect("noisy ACARS decodes");
    let snr_clean = ec.snr_db.expect("snr_db populated on demod path");
    let snr_noisy = en.snr_db.expect("snr_db populated on demod path");
    assert!(snr_clean.is_finite() && snr_noisy.is_finite());
    assert!(
        snr_clean > snr_noisy,
        "higher noise must lower SNR: clean {snr_clean} dB vs noisy {snr_noisy} dB"
    );
}

#[test]
fn signal_quality_carries_snr_and_freq_skew() {
    // HFDL-5 wiring: to_message must surface the demod-measured snr_db and
    // freq_skew_hz on burst-derived events.
    let events = run(1, &acars_mpdu(), 30.0, 0.0);
    let e = events.iter().find(|e| e.kind == "acars").expect("ACARS decodes");
    let prov = xng_types::Provenance {
        station: xng_types::StationIdentity::new("TEST-HFDL"),
        app: xng_types::AppInfo::xng(),
        sdr: None,
        channel: None,
    };
    let msg = xng_mode_hfdl::to_message(e, 21_931_000, -40.0, prov);
    assert!(msg.signal.snr_db.is_some(), "snr_db surfaced in SignalQuality");
    assert!(msg.signal.freq_skew_hz.is_some(), "freq_skew_hz surfaced in SignalQuality");
    // The CFO estimate should be in the ballpark of the injected 30 Hz.
    assert!((msg.signal.freq_skew_hz.unwrap() - 30.0).abs() < 12.0);
}

#[test]
fn decodes_from_wideband_capture() {
    // 240 kHz capture slice; HFDL channel at +30 kHz with 25 Hz CFO.
    let s = &SETTINGS[3];
    let syms = burst_symbols(&acars_mpdu(), s);
    let mut iq = vec![Complex::new(0.0, 0.0); 30_000];
    iq.extend(modulate(&syms, 240_000.0, 30_000.0 + 1440.0 + 25.0, 0.4));
    iq.extend(vec![Complex::new(0.0, 0.0); 30_000]);
    let mut noise = Noise(0xfeed_cafe_1234_5678);
    for x in &mut iq {
        *x += Complex::new(noise.next() * 0.01, noise.next() * 0.01);
    }
    let mut dec = HfdlChannelDecoder::new(240_000.0, 30_000.0).unwrap();
    let mut events = Vec::new();
    for chunk in iq.chunks(65_536) {
        events.extend(dec.process(chunk));
    }
    assert!(events.iter().any(|e| e.kind == "acars" && e.acars.as_ref().unwrap().crc_ok));
}

/// Weak-signal floor: a 1200 bps squitter at about -2.8 dB SNR (the
/// sensitivity example's amp 0.85 row). The demod before the repetition
/// gate, selectivity filter and Euclidean soft decisions decoded about
/// half of these; it now decodes all of them in the example's 40 trials.
#[test]
fn weak_squitter_minus_3db() {
    let spdu = pdu::build_spdu(7, 1234, 52);
    let s = &SETTINGS[2];
    let burst = modulate(&burst_symbols(&spdu, s), CHANNEL_RATE, 1440.0, 0.5);
    let amp = 0.85f32;
    let mut ok = 0;
    let trials = 10u64;
    for trial in 0..trials {
        let mut iq = vec![Complex::new(0.0f32, 0.0); 3000];
        iq.extend(burst.iter().copied());
        iq.extend(vec![Complex::new(0.0f32, 0.0); 3000]);
        let mut noise = Noise(0x517c_c1b7_2722_0a95u64.wrapping_mul(trial + 1) | 1);
        for x in &mut iq {
            *x += Complex::new(noise.next() * amp, noise.next() * amp);
        }
        let mut dec = HfdlChannelDecoder::new(CHANNEL_RATE, 0.0).unwrap();
        let got = iq.chunks(8192).any(|c| {
            dec.process(c)
                .iter()
                .any(|e| e.kind == "squitter" && e.details["frame_index"] == 1234)
        });
        if got {
            ok += 1;
        }
    }
    assert!(ok >= 9, "decoded {ok}/{trials} weak squitters");
}
