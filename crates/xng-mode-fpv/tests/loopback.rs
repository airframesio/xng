//! Synthetic scenes through the real detector.

use xng_mode_fpv::modulate::{generate, generate_at, Interferer, InterfererKind, Scene, Vtx};
use xng_mode_fpv::video::Standard;
use xng_mode_fpv::{scan, Config, EventKind, FpvDetector, FpvEvent};

fn run(scene: &Scene, center_hz: u64, cfg: Config) -> Vec<FpvEvent> {
    let iq = generate(scene);
    let mut d = FpvDetector::new(scene.sample_rate, center_hz, cfg).unwrap();
    let mut ev = Vec::new();
    for chunk in iq.chunks(65_536) {
        ev.extend(d.process(chunk));
    }
    ev.extend(d.finish());
    ev
}

fn detects(ev: &[FpvEvent]) -> Vec<&FpvEvent> {
    ev.iter().filter(|e| e.kind == EventKind::Detect).collect()
}

#[test]
fn pal_vtx_is_detected_and_named() {
    // F4 (5800 MHz) seen 2 MHz above the capture centre.
    let scene = Scene {
        vtx: vec![Vtx { offset_hz: 2.0e6, cnr_db: 20.0, ..Default::default() }],
        ..Default::default()
    };
    let ev = run(&scene, 5_798_000_000, Config::default());
    let d = detects(&ev);
    assert_eq!(d.len(), 1, "{ev:?}");
    let r = &d[0].report;
    assert!(r.video);
    assert_eq!(r.standard, Some(Standard::Pal));
    assert_eq!(r.channel_label.as_deref(), Some("F4"));
    assert_eq!((r.band, r.channel, r.channel_hz), (Some("F"), Some(4), 5_800_000_000));
    assert_eq!(r.id, "5800");
    assert!(r.center_hz.abs_diff(5_800_000_000) < 1_000_000, "centre {}", r.center_hz);
    assert!(r.confidence > 0.8, "confidence {}", r.confidence);
    assert!(r.line_corr > 0.4, "line corr {}", r.line_corr);
    assert!(r.bandwidth_hz > 2_500_000 && r.bandwidth_hz < 12_000_000, "bw {}", r.bandwidth_hz);
    // Detected within three dwells of the start.
    assert!(r.age_s <= 0.09, "age {}", r.age_s);
    assert!(r.duty > 0.95 && !r.clipped);
}

#[test]
fn ntsc_is_told_from_pal() {
    let scene = Scene {
        vtx: vec![Vtx { offset_hz: -1.0e6, standard: Standard::Ntsc, ..Default::default() }],
        ..Default::default()
    };
    let ev = run(&scene, 5_807_000_000, Config::default());
    let d = detects(&ev);
    assert_eq!(d.len(), 1, "{ev:?}");
    assert_eq!(d[0].report.standard, Some(Standard::Ntsc));
    // 5806 MHz: Raceband 5, with A4 a megahertz below.
    assert_eq!(d[0].report.channels, ["R5", "A4"]);
    assert_eq!(d[0].report.line_hz, Some(15734.3));
}

#[test]
fn weak_and_noisy_pictures_are_still_video() {
    // 6 dB carrier-to-noise with a snowy picture, camera 80 ppm fast.
    let scene = Scene {
        duration_s: 0.3,
        vtx: vec![Vtx { offset_hz: 3.0e6, cnr_db: 6.0, picture_noise: 0.6, line_ppm: 80.0, ..Default::default() }],
        ..Default::default()
    };
    let ev = run(&scene, 5_840_000_000, Config::default());
    let d = detects(&ev);
    assert_eq!(d.len(), 1, "{ev:?}");
    assert!(d[0].report.video);
    assert_eq!(d[0].report.channel_label.as_deref(), Some("R6"));
}

#[test]
fn noise_alone_reports_nothing() {
    let scene = Scene { duration_s: 1.0, ..Default::default() };
    assert!(run(&scene, 5_800_000_000, Config::default()).is_empty());
}

#[test]
fn wifi_ofdm_carriers_and_hoppers_are_not_fpv() {
    let scene = Scene {
        duration_s: 0.6,
        interferers: vec![
            // Wi-Fi-like bursts.
            Interferer {
                offset_hz: -4.0e6,
                cnr_db: 25.0,
                kind: InterfererKind::Ofdm { bandwidth_hz: 8.0e6, burst_s: 0.0015, period_s: 0.004 },
            },
            // A continuous digital video link.
            Interferer {
                offset_hz: 5.0e6,
                cnr_db: 20.0,
                kind: InterfererKind::Ofdm { bandwidth_hz: 6.0e6, burst_s: 1.0, period_s: 1.0 },
            },
            Interferer { offset_hz: 0.4e6, cnr_db: 30.0, kind: InterfererKind::Carrier },
        ],
        ..Default::default()
    };
    let ev = run(&scene, 5_800_000_000, Config::default());
    assert!(ev.is_empty(), "{ev:?}");
}

#[test]
fn unconfirmed_fm_is_low_confidence_and_can_be_turned_off() {
    // A constant-envelope hopper sweeping 5 MHz: continuous and wide, but
    // no line sync.
    let scene = Scene {
        duration_s: 0.6,
        interferers: vec![Interferer {
            offset_hz: 1.0e6,
            cnr_db: 22.0,
            kind: InterfererKind::Hopper { span_hz: 5.0e6, hops: 64, dwell_s: 20e-6 },
        }],
        ..Default::default()
    };
    let ev = run(&scene, 5_800_000_000, Config::default());
    for e in detects(&ev) {
        assert!(!e.report.video);
        assert!(e.report.confidence <= 0.5, "confidence {}", e.report.confidence);
    }
    let strict = Config { video_required: true, ..Default::default() };
    assert!(run(&scene, 5_800_000_000, strict).is_empty());
}

#[test]
fn two_transmitters_in_one_capture() {
    // F2 5760 (PAL) and B3 5771 (NTSC), 11 MHz apart, around 5765.5 MHz.
    let scene = Scene {
        duration_s: 0.3,
        vtx: vec![
            Vtx { offset_hz: -5.5e6, deviation_hz: 3.0e6, ..Default::default() },
            Vtx { offset_hz: 5.5e6, deviation_hz: 3.0e6, standard: Standard::Ntsc, cnr_db: 14.0, ..Default::default() },
        ],
        ..Default::default()
    };
    let ev = run(&scene, 5_765_500_000, Config::default());
    let mut labels: Vec<(String, Option<Standard>)> =
        detects(&ev).iter().map(|e| (e.report.channel_label.clone().unwrap(), e.report.standard)).collect();
    labels.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(labels, [("B3".to_string(), Some(Standard::Ntsc)), ("F2".to_string(), Some(Standard::Pal))]);
}

#[test]
fn status_then_lost_when_the_vtx_switches_off() {
    let scene = Scene {
        duration_s: 1.0,
        vtx: vec![Vtx { offset_hz: 1.0e6, off_s: 0.5, ..Default::default() }],
        ..Default::default()
    };
    let cfg = Config { status_interval_s: 0.2, ..Default::default() };
    let ev = run(&scene, 5_799_000_000, cfg);
    let kinds: Vec<EventKind> = ev.iter().map(|e| e.kind).collect();
    assert_eq!(kinds.first(), Some(&EventKind::Detect));
    assert_eq!(kinds.last(), Some(&EventKind::Lost));
    assert!(kinds.iter().filter(|k| **k == EventKind::Status).count() >= 1, "{kinds:?}");
    assert_eq!(kinds.iter().filter(|k| **k == EventKind::Detect).count(), 1);
    let lost = &ev.last().unwrap().report;
    assert_eq!(lost.status, "lost");
    assert_eq!(lost.id, "5800");
}

#[test]
fn works_at_ten_megasamples() {
    let scene = Scene {
        sample_rate: 10e6,
        vtx: vec![Vtx { offset_hz: 0.0, deviation_hz: 3.0e6, standard: Standard::Ntsc, ..Default::default() }],
        ..Default::default()
    };
    let ev = run(&scene, 5_925_000_000, Config::default());
    let d = detects(&ev);
    assert_eq!(d.len(), 1, "{ev:?}");
    assert_eq!(d[0].report.channel_label.as_deref(), Some("E7"));
    assert_eq!(d[0].report.standard, Some(Standard::Ntsc));
}

#[test]
fn narrow_radio_sees_a_slice_and_still_confirms_video() {
    // 2.4 MS/s on the 1.2 GHz plan: the capture holds a slice of the
    // carrier, so there is no hump to find; the line-rate check decides.
    let scene = Scene {
        sample_rate: 2.4e6,
        duration_s: 0.3,
        vtx: vec![Vtx { offset_hz: -0.264e6, cnr_db: 25.0, ..Default::default() }],
        ..Default::default()
    };
    let ev = run(&scene, 1_280_264_000, Config::default());
    let d = detects(&ev);
    assert_eq!(d.len(), 1, "{ev:?}");
    assert_eq!(d[0].report.channel_label.as_deref(), Some("1G2-6"));
    assert!(d[0].report.clipped);
    let empty = Scene { sample_rate: 2.4e6, duration_s: 0.5, ..Default::default() };
    assert!(run(&empty, 1_280_264_000, Config::default()).is_empty());
}

/// A simulated radio the detector retunes: each read renders the scene as
/// seen from the current centre.
fn sweep(scene: &Scene, groups: &[&str], seconds: f64) -> (Vec<FpvEvent>, xng_mode_fpv::Status) {
    let fs = scene.sample_rate;
    let hops = scan::plan_for_groups(groups, fs).unwrap();
    let base = 5_800_000_000u64;
    let mut center = hops[0];
    let mut d = FpvDetector::new(fs, center, Config::default()).unwrap();
    d.set_scan(hops);
    let chunk_s = 0.01;
    let mut ev = Vec::new();
    let mut t = 0.0;
    let mut seed = 1;
    while t < seconds {
        let s = Scene { duration_s: chunk_s, seed, ..scene.clone() };
        seed += 1;
        let iq = generate_at(&s, center as f64 - base as f64);
        ev.extend(d.process(&iq));
        if let Some(next) = d.take_retune() {
            center = next;
            d.retuned(next);
        }
        t += chunk_s;
    }
    (ev, d.status())
}

#[test]
fn scanning_finds_transmitters_across_the_band() {
    // R1 5658 (PAL) and E8 5945 (NTSC), offsets from a nominal 5800 MHz.
    let scene = Scene {
        vtx: vec![
            Vtx { offset_hz: -142.0e6, ..Default::default() },
            Vtx { offset_hz: 145.0e6, standard: Standard::Ntsc, cnr_db: 12.0, ..Default::default() },
        ],
        ..Default::default()
    };
    let (ev, status) = sweep(&scene, &["5g8"], 6.0);
    let mut labels: Vec<String> = detects(&ev).iter().map(|e| e.report.channel_label.clone().unwrap()).collect();
    labels.sort();
    assert_eq!(labels, ["E8", "R1"], "{ev:?}");
    assert!(ev.iter().all(|e| e.kind != EventKind::Lost), "nothing lost while both stay on");
    assert!(status.scanning && status.sweeps >= 2, "sweeps {}", status.sweeps);
    assert!(status.sweep_s < 2.5, "a sweep took {} s", status.sweep_s);
    assert_eq!(status.active.len(), 2);
    // The band-scanner levels: the occupied channels stand out.
    let level = |label: &str| status.levels.iter().find(|l| l.label == label).unwrap().level_db;
    assert!(level("R1") > 10.0 && level("E8") > 5.0, "R1 {} E8 {}", level("R1"), level("E8"));
    assert!(level("F4") < 2.0, "F4 {}", level("F4"));
    assert!(status.levels.len() >= 39);
}

#[test]
fn scanning_an_empty_band_reports_nothing() {
    let (ev, status) = sweep(&Scene::default(), &["5g8"], 3.0);
    assert!(ev.is_empty(), "{ev:?}");
    assert!(status.sweeps >= 1);
}
