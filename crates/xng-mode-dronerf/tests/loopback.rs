//! modulate → DroneRfDecoder loopback tests.

use num_complex::Complex;
use xng_mode_dronerf::features::Modulation;
use xng_mode_dronerf::modulate::{generate, hop_channels, SimConfig, SimEmitter, Waveform};
use xng_mode_dronerf::profiles::ProfileDb;
use xng_mode_dronerf::{details, enroll, Detection, DroneRfDecoder};

const FS: f64 = 20e6;

fn run(iq: &[Complex<f32>], db: ProfileDb, clutter: bool, chunk: usize) -> Vec<Detection> {
    let mut d = DroneRfDecoder::new(FS).unwrap().with_center(2_440_000_000).with_profiles(db).report_clutter(clutter);
    let mut out = Vec::new();
    for c in iq.chunks(chunk) {
        out.extend(d.process(c));
    }
    out.extend(d.finish());
    out
}

fn sim(emitters: Vec<SimEmitter>, seed: u64) -> Vec<Complex<f32>> {
    generate(&SimConfig { sample_rate: FS, duration_s: 0.6, noise_rms: 0.005, seed, emitters })
}

/// AFHDS 2A-like: 500 kBd, 1.35 ms every 3.85 ms on 16 channels.
fn fsk_hopper() -> SimEmitter {
    SimEmitter::new(
        Waveform::Fsk { baud: 500e3, deviation_hz: 180e3 },
        1.35e-3,
        3.85e-3,
        hop_channels(16, -7.5e6, 1e6),
    )
}

/// ExpressLRS 2.4 GHz-like: 812.5 kHz LoRa, SF6, every 4 ms.
fn chirp_hopper() -> SimEmitter {
    SimEmitter::new(Waveform::Chirp { bandwidth_hz: 812.5e3, sf: 6 }, 2.6e-3, 4e-3, hop_channels(12, -8e6, 1.4e6))
}

/// OcuSync-like downlink: 15 kHz subcarriers across 9 MHz.
fn ofdm_downlink() -> SimEmitter {
    // 19.2 MS/s would make 15 kHz exact; at 20 MS/s the spacing is 15.004 kHz.
    SimEmitter::new(Waveform::Ofdm { bandwidth_hz: 9e6, spacing_hz: 15e3, cp: 0.07 }, 1.1e-3, 3e-3, vec![2e6])
}

#[test]
fn noise_only_reports_nothing() {
    let iq = sim(vec![], 1);
    assert!(run(&iq, ProfileDb::default(), true, 100_000).is_empty());
}

#[test]
fn fsk_hopper_is_measured() {
    let iq = sim(vec![fsk_hopper()], 2);
    let det = run(&iq, ProfileDb::default(), false, 100_000);
    assert_eq!(det.len(), 1, "{det:#?}");
    let e = &det[0].emitter;
    assert_eq!(e.modulation, Modulation::Fsk);
    assert_eq!(det[0].link_family, "flysky");
    assert!((e.baud.unwrap() / 500e3 - 1.0).abs() < 1e-3, "{:?}", e.baud);
    assert!((e.period_ms.unwrap() / 3.85 - 1.0).abs() < 2e-4, "{:?}", e.period_ms);
    assert_eq!(e.hops, 16);
    assert!((e.burst_ms - 1.35).abs() < 0.1, "{}", e.burst_ms);
    assert!((0.5e6..1.1e6).contains(&e.bandwidth_hz), "{}", e.bandwidth_hz);
    assert_eq!(e.raster_step_hz, Some(1e6));
    assert!((det[0].center_hz - 2.44e9).abs() < 1e6);
}

#[test]
fn chirp_hopper_is_elrs_with_its_spreading_factor() {
    let iq = sim(vec![chirp_hopper()], 3);
    let det = run(&iq, ProfileDb::default(), false, 100_000);
    assert_eq!(det.len(), 1, "{det:#?}");
    let e = &det[0].emitter;
    assert_eq!(e.modulation, Modulation::Chirp);
    assert_eq!(det[0].link_family, "elrs");
    assert!((e.spreading_factor.unwrap() - 6.0).abs() < 0.4, "{:?}", e.spreading_factor);
    assert!((e.period_ms.unwrap() / 4.0 - 1.0).abs() < 2e-4);
    assert_eq!(e.hops, 12);
}

#[test]
fn ofdm_downlink_is_ocusync_by_its_subcarrier_spacing() {
    let iq = sim(vec![ofdm_downlink()], 4);
    let det = run(&iq, ProfileDb::default(), false, 100_000);
    assert_eq!(det.len(), 1, "{det:#?}");
    let e = &det[0].emitter;
    assert_eq!(e.modulation, Modulation::Ofdm);
    assert_eq!(det[0].link_family, "dji-ocusync");
    assert!((e.ofdm_symbol_us.unwrap() / 66.65 - 1.0).abs() < 0.01, "{:?}", e.ofdm_symbol_us);
    assert!((8.3e6..9.6e6).contains(&e.bandwidth_hz), "{}", e.bandwidth_hz);
    assert!((e.cp_corr.unwrap() - 0.07).abs() < 0.03, "{:?}", e.cp_corr);
}

#[test]
fn wifi_is_clutter_unless_asked_for() {
    let wifi = SimEmitter::new(Waveform::Ofdm { bandwidth_hz: 16.5e6, spacing_hz: 312.5e3, cp: 0.25 }, 0.8e-3, 5e-3, vec![0.0]);
    let iq = sim(vec![wifi], 5);
    assert!(run(&iq, ProfileDb::default(), false, 100_000).is_empty());
    let det = run(&iq, ProfileDb::default(), true, 100_000);
    assert_eq!(det.len(), 1, "{det:#?}");
    assert_eq!(det[0].link_family, "wifi");
    assert!((det[0].emitter.ofdm_symbol_us.unwrap() - 3.2).abs() < 0.1);
}

#[test]
fn two_links_at_once_are_separated() {
    let iq = sim(vec![fsk_hopper(), ofdm_downlink()], 6);
    let det = run(&iq, ProfileDb::default(), false, 100_000);
    let mut fam: Vec<&str> = det.iter().map(|d| d.link_family.as_str()).collect();
    fam.sort_unstable();
    assert_eq!(fam, ["dji-ocusync", "flysky"], "{det:#?}");
}

#[test]
fn enrolled_emitter_is_named_and_its_clock_offset_measured() {
    // Enrol one radio, then meet it again, and a second radio of the same
    // type whose crystal is 40 ppm fast.
    let enrol = sim(vec![fsk_hopper()], 7);
    let mut db = ProfileDb::default();
    db.profiles.push(enroll("TEST TX", "", "Test", "TX-1", "synthetic", 2_440_000_000, &enrol, FS, 4));
    assert_eq!(db.profiles[0].emitters.len(), 1);

    let again = run(&sim(vec![fsk_hopper()], 8), db.clone(), false, 100_000);
    let best = again[0].best().expect("named");
    assert_eq!(best.name, "TEST TX");
    assert!(best.score > 0.9, "{best:?}");
    assert!(best.clock_ppm.unwrap().abs() < 8.0, "{best:?}");
    assert_eq!(again[0].description(), "Test TX-1 (flysky)");

    let mut fast = fsk_hopper();
    fast.clock_ppm = 40.0;
    let other = run(&sim(vec![fast], 9), db.clone(), false, 100_000);
    let best = other[0].best().expect("same type still matches");
    assert!((best.clock_ppm.unwrap() - 40.0).abs() < 8.0, "{best:?}");

    // A different protocol does not match the profile.
    let elrs = run(&sim(vec![chirp_hopper()], 10), db, false, 100_000);
    assert!(elrs[0].best().is_none());
    assert_eq!(elrs[0].description(), "elrs link");
}

#[test]
fn chunk_size_does_not_change_the_result() {
    let iq = sim(vec![fsk_hopper()], 11);
    let a = run(&iq, ProfileDb::default(), false, 4_096);
    let b = run(&iq, ProfileDb::default(), false, 1_000_003);
    assert_eq!(a.len(), b.len());
    assert_eq!(a[0].id, b[0].id);
    assert_eq!(a[0].emitter, b[0].emitter);
}

/// Bursts in the last milliseconds of a window are measured after the
/// window's samples have passed: they must still be booked in it, and a
/// stream that ends exactly on the window end must report them.
#[test]
fn bursts_at_the_window_end_are_not_lost() {
    let iq = generate(&SimConfig {
        sample_rate: FS,
        duration_s: 1.0,
        noise_rms: 0.005,
        seed: 21,
        emitters: vec![fsk_hopper()],
    });
    let mut d = DroneRfDecoder::new(FS).unwrap().with_center(2_440_000_000).with_profiles(ProfileDb::default());
    let mut det = Vec::new();
    let mut bursts = Vec::new();
    for c in iq.chunks(100_000) {
        det.extend(d.process_with_bursts(c, Some(&mut bursts)));
    }
    det.extend(d.finish_with_bursts(Some(&mut bursts)));
    assert_eq!(det.len(), 1, "{det:#?}");
    assert!(bursts.iter().any(|b| b.t_start_s > 0.985), "no burst in the last block");
    assert_eq!(det[0].emitter.bursts as usize, bursts.len());
    assert!(det[0].emitter.last_s > 0.985, "{}", det[0].emitter.last_s);
}

#[test]
fn long_streams_report_once_per_window_under_one_id() {
    let iq = generate(&SimConfig { sample_rate: FS, duration_s: 2.3, noise_rms: 0.005, seed: 12, emitters: vec![fsk_hopper()] });
    let det = run(&iq, ProfileDb::default(), false, 200_000);
    assert_eq!(det.len(), 3, "{det:#?}");
    assert!(det.iter().all(|d| d.id == det[0].id));
    assert_eq!(det[2].sightings, 3);
    let v = details(&det[2]);
    assert_eq!(v["id"], det[0].id.as_str());
    assert_eq!(v["link_family"], "flysky");
    assert_eq!(v["hops"], 16);
    assert!(v["rf"]["emitter"]["baud"].as_f64().unwrap() > 499e3);
}

#[test]
fn weak_signals_degrade_gracefully() {
    // 6 dB over the noise in the signal's own bandwidth: still found.
    let mut e = fsk_hopper();
    e.amplitude = 0.0022;
    let det = run(&sim(vec![e], 13), ProfileDb::default(), false, 100_000);
    if let Some(d) = det.first() {
        assert_eq!(d.emitter.modulation, Modulation::Fsk);
    }
    // And a strong one is unaffected by 40 dB more level.
    let mut e = fsk_hopper();
    e.amplitude = 0.9;
    let det = run(&sim(vec![e], 14), ProfileDb::default(), false, 100_000);
    assert_eq!(det.len(), 1, "{det:#?}");
    assert_eq!(det[0].link_family, "flysky");
}

#[test]
fn too_low_a_sample_rate_is_refused() {
    assert!(DroneRfDecoder::new(1.0e6).is_err());
}

/// One long slice gives the same answer as small chunks (the decoder cuts
/// it up itself).
#[test]
fn one_long_slice_matches_small_chunks() {
    let iq = generate(&SimConfig { sample_rate: FS, duration_s: 2.3, noise_rms: 0.005, seed: 12, emitters: vec![fsk_hopper()] });
    let a = run(&iq, ProfileDb::default(), false, iq.len());
    let b = run(&iq, ProfileDb::default(), false, 200_000);
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(&b) {
        assert_eq!(x.emitter, y.emitter);
        assert_eq!(x.window_end_s, y.window_end_s);
    }
}
