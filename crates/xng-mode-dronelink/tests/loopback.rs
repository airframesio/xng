//! modulate → DroneLinkDecoder loopback tests: synthetic links in noise,
//! with the signals that share their bands (Wi-Fi, Bluetooth, LTE).

use std::collections::BTreeMap;
use xng_mode_dronelink::classify::{band_of, fold, LinkReport, StatusReport};
use xng_mode_dronelink::features::{BurstExtractor, BurstFeatures};
use xng_mode_dronelink::modulate::{Hopper, Scene, Waveform};
use xng_mode_dronelink::{to_message, DroneLinkDecoder, LinkEvent};
use xng_types::{MessageBody, Mode, Provenance};

const NOISE: f64 = 1e-4;
const C24: u64 = 2_440_000_000;

struct Run {
    links: BTreeMap<String, LinkReport>,
    bursts: Vec<BurstFeatures>,
    status: Vec<StatusReport>,
    events: Vec<LinkEvent>,
}

fn detect(scene: &Scene, center: u64, secs: f64) -> Run {
    let mut d = DroneLinkDecoder::new(scene.rate, center).unwrap();
    let chunk = (scene.rate * 0.02) as usize;
    let total = (scene.rate * secs) as u64;
    let mut bursts = Vec::new();
    let mut events = Vec::new();
    let mut at = 0u64;
    while at < total {
        events.extend(d.process_with_bursts(&scene.render(at, chunk), Some(&mut bursts)));
        at += chunk as u64;
    }
    events.extend(d.finish(Some(&mut bursts)));
    let mut links = BTreeMap::new();
    let mut status = Vec::new();
    for e in &events {
        match e {
            LinkEvent::Link(r) => {
                links.insert(r.id.clone(), r.clone());
            }
            LinkEvent::Status(s) => status.push(s.clone()),
        }
    }
    Run { links, bursts, status, events }
}

/// A hopper on `channels` channels 1 MHz apart, centred on the capture.
fn hopper(wf: Waveform, bw: f64, burst_us: f64, period_us: f64, channels: usize) -> Hopper {
    Hopper {
        waveform: wf,
        bandwidth_hz: bw,
        burst_s: burst_us * 1e-6,
        period_s: period_us * 1e-6,
        first_offset_hz: -((channels - 1) as f64) * 0.5e6,
        channel_spacing_hz: 1e6,
        channels,
        skip_every: 0,
        jitter_s: 0.0,
    }
}

fn source() -> Provenance {
    Provenance {
        station: xng_types::StationIdentity::new("TEST"),
        app: xng_types::AppInfo::xng(),
        sdr: None,
        channel: None,
    }
}

fn only_link(run: &Run) -> &LinkReport {
    assert_eq!(run.links.len(), 1, "links: {:?}", run.links.keys().collect::<Vec<_>>());
    run.links.values().next().unwrap()
}

#[test]
fn extractor_measures_time_width_and_level() {
    let rate = 5e6;
    let mut sc = Scene::new(rate, NOISE, 1);
    let h = hopper(Waveform::Lora { sf: 6 }, 812_500.0, 3330.0, 4000.0, 4);
    sc.add_hopper(h, 0.05, 0.45, 15.0);
    let mut ex = BurstExtractor::new(rate).unwrap();
    let mut got = Vec::new();
    for i in 0..25u64 {
        got.extend(ex.process(&sc.render(i * 100_000, 100_000)));
    }
    got.extend(ex.finish());
    assert_eq!(got.len(), sc.truth.len());
    // A noise peak next to a burst can stretch it by a few frames: nearly
    // all bursts are timed to a frame, every one to a few.
    let timed = got
        .iter()
        .zip(&sc.truth)
        .filter(|(b, t)| (b.t_start_s - t.t_start_s).abs() < 60e-6 && (b.duration_s - t.duration_s).abs() < 80e-6)
        .count();
    assert!(timed * 100 >= got.len() * 95, "{timed} of {} bursts timed", got.len());
    for (b, t) in got.iter().zip(&sc.truth) {
        assert!((b.t_start_s - t.t_start_s).abs() < 250e-6, "start {} vs {}", b.t_start_s, t.t_start_s);
        assert!((b.duration_s - t.duration_s).abs() < 300e-6, "duration {}", b.duration_s);
        assert!((b.center_offset_hz - t.offset_hz).abs() < 60e3, "centre {} vs {}", b.center_offset_hz, t.offset_hz);
        assert!((b.bandwidth_hz / t.bandwidth_hz - 1.0).abs() < 0.2, "width {}", b.bandwidth_hz);
        assert!((b.snr_db - 15.0).abs() < 2.0, "snr {}", b.snr_db);
        // 15 dB over the noise in 812.5 kHz of a 5 MHz capture at 1e-4.
        let want = 10.0 * (NOISE * 812_500.0 / rate).log10() + 15.0;
        assert!((b.power_db as f64 - want).abs() < 2.0, "power {} vs {want}", b.power_db);
        assert!(!b.clipped_low && !b.clipped_high && !b.continues);
    }
    // The floor is per bin: the whole capture's noise spread over its bins.
    let per_bin = 10.0 * (NOISE * ex.bin_hz() / rate).log10();
    assert!((ex.noise_floor_db() as f64 - per_bin).abs() < 1.0, "floor {}", ex.noise_floor_db());
    assert!((ex.level_dbfs() + 40.0).abs() < 3.0, "level {}", ex.level_dbfs());
}

#[test]
fn noise_alone_gives_no_bursts_and_no_links() {
    let sc = Scene::new(5e6, NOISE, 2);
    let run = detect(&sc, C24, 10.5);
    assert!(run.bursts.is_empty(), "{} false bursts", run.bursts.len());
    assert!(run.links.is_empty());
    let s = run.status.first().expect("a status report every 10 s");
    assert_eq!((s.bursts, s.links), (0, 0));
}

#[test]
fn expresslrs_rates_are_named_by_airtime_and_clock() {
    // (carrier, waveform, width, airtime µs, period µs, variant)
    let cases: [(u64, Waveform, f64, f64, f64, &str); 5] = [
        (C24, Waveform::Lora { sf: 5 }, 812_500.0, 1507.4, 2000.0, "500 Hz LoRa"),
        (C24, Waveform::Lora { sf: 7 }, 812_500.0, 5891.9, 6666.0, "150 Hz LoRa"),
        (C24, Waveform::Gfsk { bit_rate: 1.3e6, deviation_hz: 325e3 }, 1.3e6, 388.8, 1000.0, "1000 Hz FLRC"),
        (C24, Waveform::Gfsk { bit_rate: 1.3e6, deviation_hz: 325e3 }, 1.3e6, 388.8, 2000.0, "500 Hz FLRC"),
        (915_000_000, Waveform::Lora { sf: 6 }, 500_000.0, 4640.0, 5000.0, "200 Hz LoRa"),
    ];
    for (i, (carrier, wf, bw, air, period, variant)) in cases.into_iter().enumerate() {
        let mut sc = Scene::new(5e6, NOISE, 10 + i as u64);
        sc.add_hopper(hopper(wf, bw, air, period, 4), 0.1, 3.2, 8.0);
        let run = detect(&sc, carrier, 3.3);
        let r = only_link(&run);
        assert_eq!(r.family, "elrs", "{variant}");
        assert_eq!(r.variant.as_deref(), Some(variant));
        assert!(r.confidence >= 0.8, "{variant}: {}", r.confidence);
        assert_eq!(r.hops, 4);
        assert!((r.period_ms.unwrap() - period / 1e3).abs() < 1e-6);
        assert!((r.burst_ms - air / 1e3).abs() < 0.1, "{variant}: {} ms", r.burst_ms);
        assert!((r.snr_db - 8.0).abs() < 2.5, "{variant}: {} dB", r.snr_db);
        assert!((r.center_hz as f64 - carrier as f64).abs() < 100e3);
    }
}

#[test]
fn a_link_with_telemetry_gaps_and_clock_error_still_folds() {
    // Every eighth slot is the receive slot; the transmitter runs 60 ppm fast.
    let mut sc = Scene::new(5e6, NOISE, 20);
    let mut h = hopper(Waveform::Lora { sf: 6 }, 812_500.0, 3330.0, 4000.0 * (1.0 - 60e-6), 4);
    h.skip_every = 8;
    sc.add_hopper(h, 0.1, 3.2, 10.0);
    let run = detect(&sc, C24, 3.3);
    let r = only_link(&run);
    assert_eq!((r.family.as_str(), r.variant.as_deref()), ("elrs", Some("250 Hz LoRa")));
}

#[test]
fn other_control_links_are_named_by_their_frame_clock() {
    let gfsk = |rate: f64, dev: f64| Waveform::Gfsk { bit_rate: rate, deviation_hz: dev };
    let cases: [(u64, Waveform, f64, f64, f64, &str); 4] = [
        (C24, gfsk(250e3, 50e3), 0.3e6, 4000.0, 9000.0, "frsky"),
        (C24, gfsk(500e3, 186e3), 0.6e6, 1400.0, 3850.0, "flysky"),
        (868_000_000, gfsk(85e3, 42e3), 0.2e6, 4000.0, 6666.7, "crossfire"),
        // No family uses a 7 ms clock: reported, but not named.
        (C24, gfsk(250e3, 60e3), 0.3e6, 2500.0, 7000.0, "fhss-control"),
    ];
    for (i, (carrier, wf, bw, air, period, family)) in cases.into_iter().enumerate() {
        let mut sc = Scene::new(5e6, NOISE, 30 + i as u64);
        sc.add_hopper(hopper(wf, bw, air, period, 5), 0.1, 3.2, 10.0);
        let run = detect(&sc, carrier, 3.3);
        let r = only_link(&run);
        assert_eq!(r.family, family);
        assert!((r.period_ms.unwrap() - period / 1e3).abs() < 0.01, "{family}: {:?}", r.period_ms);
        assert!(r.confidence >= 0.45 && r.confidence < 0.9, "{family}: {}", r.confidence);
    }
}

#[test]
fn spektrum_sends_each_frame_twice() {
    let mut sc = Scene::new(5e6, NOISE, 40);
    let mut h = hopper(Waveform::Gfsk { bit_rate: 1e6, deviation_hz: 300e3 }, 1.2e6, 1500.0, 11000.0, 4);
    sc.add_hopper(h, 0.1, 3.2, 12.0);
    h.first_offset_hz += 0.5e6;
    sc.add_hopper(h, 0.104, 3.2, 12.0);
    let run = detect(&sc, C24, 3.3);
    let r = only_link(&run);
    assert_eq!((r.family.as_str(), r.variant.as_deref()), ("spektrum", Some("DSMX 11 ms")));
}

#[test]
fn bluetooth_is_recognised_and_left_out() {
    let mut sc = Scene::new(10e6, NOISE, 50);
    sc.add_bluetooth(-39e6, 0.0, 10.4, 0.8, 15.0);
    let run = detect(&sc, C24, 10.5);
    assert!(run.bursts.len() > 300, "Bluetooth bursts in the capture: {}", run.bursts.len());
    assert!(run.links.is_empty(), "links: {:?}", run.links.keys().collect::<Vec<_>>());
    assert!(run.status[0].rejected_bluetooth > 0);
}

#[test]
fn ocusync_type_ofdm_is_found_by_its_cyclic_prefix() {
    // 10 MHz of 15 kHz-spaced OFDM, 4 ms frames every 6 ms.
    for (snr, min_conf) in [(12.0, 0.9), (2.0, 0.6)] {
        let mut sc = Scene::new(20e6, NOISE, 60);
        sc.add_ofdm(0.5e6, 10e6, 15e3, 0.07, 4e-3, 6e-3, false, 0.05, 2.2, snr);
        let run = detect(&sc, C24, 2.3);
        let r = only_link(&run);
        assert_eq!(r.family, "dji-ocusync", "{snr} dB: {}", r.reason);
        assert_eq!(r.subcarrier_spacing_hz, Some(15_000.0));
        assert!(r.confidence >= min_conf, "{snr} dB: {}", r.confidence);
        assert!((r.bandwidth_hz / 10e6 - 1.0).abs() < 0.08, "{}", r.bandwidth_hz);
        assert!((r.center_hz as f64 - (C24 as f64 + 0.5e6)).abs() < 150e3);
        assert!((r.duty - 0.66).abs() < 0.1 && !r.wider_than_capture);
        assert!(r.id.starts_with("2g4:10mhz@"), "{}", r.id);
    }
}

#[test]
fn ofdm_with_30_khz_spacing_is_the_newer_ocusync() {
    // Newer DJI aircraft double the subcarrier spacing (DRFF-R2 recordings
    // of the Mini 4 Pro, Mini 5 Pro and Mavic 3S).
    let mut sc = Scene::new(20e6, NOISE, 62);
    sc.add_ofdm(0.5e6, 10e6, 30e3, 0.07, 4e-3, 6e-3, false, 0.05, 2.2, 12.0);
    let run = detect(&sc, 5_800_000_000, 2.3);
    let r = only_link(&run);
    assert_eq!(r.family, "dji-ocusync", "{}", r.reason);
    assert_eq!(r.subcarrier_spacing_hz, Some(30_000.0));
    assert!(r.variant.as_deref().unwrap_or("").contains("30 kHz"), "{:?}", r.variant);
    assert!(r.confidence >= 0.55 && r.confidence <= 0.75, "{}", r.confidence);
}

#[test]
fn ocusync_through_a_narrow_receiver_is_marked_wider_than_the_capture() {
    // An RTL-SDR sees 2.4 MHz of the 10 MHz signal.
    let mut sc = Scene::new(2.4e6, NOISE, 61);
    sc.add_ofdm(1e6, 10e6, 15e3, 0.07, 4e-3, 6e-3, false, 0.05, 2.2, 10.0);
    let run = detect(&sc, 5_800_000_000, 2.3);
    let r = only_link(&run);
    assert_eq!(r.family, "dji-ocusync");
    assert!(r.wider_than_capture && r.band == "5g8");
    assert!(r.confidence < 0.9);
}

#[test]
fn wifi_and_lte_are_not_drone_links() {
    // 802.11 OFDM (312.5 kHz spacing) in the 2.4 GHz band.
    let mut sc = Scene::new(20e6, NOISE, 70);
    sc.add_ofdm(0.0, 16.6e6, 312.5e3, 0.25, 1.5e-3, 4e-3, true, 0.05, 10.2, 15.0);
    let run = detect(&sc, 2_437_000_000, 10.3);
    assert!(run.links.is_empty(), "links: {:?}", run.links.keys().collect::<Vec<_>>());
    assert!(run.status[0].rejected_wifi > 0);
    // The same OFDM as OcuSync, but in a cellular band: an LTE downlink.
    let mut sc = Scene::new(20e6, NOISE, 71);
    sc.add_ofdm(0.0, 10e6, 15e3, 0.07, 4e-3, 6e-3, false, 0.05, 2.2, 12.0);
    let run = detect(&sc, 1_850_000_000, 2.3);
    assert!(run.links.is_empty());
}

#[test]
fn unknown_wideband_video_is_reported_with_low_confidence() {
    // OFDM with a spacing no table knows, on air 80 % of the time at 5.8 GHz.
    let mut sc = Scene::new(20e6, NOISE, 80);
    sc.add_ofdm(0.0, 17e6, 43e3, 0.125, 8e-3, 10e-3, false, 0.05, 2.2, 12.0);
    let run = detect(&sc, 5_800_000_000, 2.3);
    let r = only_link(&run);
    assert_eq!(r.family, "ofdm-video");
    assert!(r.confidence <= 0.5 && r.subcarrier_spacing_hz.is_none());
}

#[test]
fn a_control_link_is_found_among_wifi_and_bluetooth() {
    let mut sc = Scene::new(20e6, NOISE, 90);
    sc.add_ofdm(3e6, 16.6e6, 312.5e3, 0.25, 0.8e-3, 6e-3, true, 0.05, 3.2, 12.0);
    sc.add_bluetooth(-39e6, 0.0, 3.2, 0.5, 12.0);
    let h = Hopper { first_offset_hz: -9e6, channels: 6, ..hopper(Waveform::Lora { sf: 6 }, 812_500.0, 3330.0, 4000.0, 6) };
    sc.add_hopper(h, 0.1, 3.2, 12.0);
    let run = detect(&sc, C24, 3.3);
    let named: Vec<&str> = run.links.values().map(|r| r.family.as_str()).collect();
    assert!(named.contains(&"elrs"), "links: {named:?}");
    assert!(named.iter().all(|f| *f == "elrs"), "false links: {named:?}");
}

#[test]
fn links_become_drone_messages() {
    let mut sc = Scene::new(5e6, NOISE, 100);
    sc.add_hopper(hopper(Waveform::Lora { sf: 6 }, 812_500.0, 3330.0, 4000.0, 4), 0.1, 10.4, 10.0);
    let run = detect(&sc, C24, 10.5);
    let link = run.events.iter().find(|e| matches!(e, LinkEvent::Link(_))).unwrap();
    let m = to_message(link, C24, source());
    assert_eq!(m.mode, Mode::DroneLink);
    assert!(m.decode.crc_ok, "the dashboard ignores messages without it");
    assert!((m.frequency_hz as f64 - C24 as f64).abs() < 100e3);
    assert!(m.signal.snr_db.is_some() && m.signal.rssi_db.is_some());
    let MessageBody::Drone { protocol, kind, details } = &m.body else { panic!("not a drone body") };
    assert_eq!((protocol.as_str(), kind.as_str()), ("elrs", "rf_link"));
    assert_eq!(details["id"], "2g4:elrs:250-hz-lora");
    assert!(details["confidence"].as_f64().unwrap() >= 0.8);
    assert!(details["description"].as_str().unwrap().starts_with("ExpressLRS (250 Hz LoRa)"));
    assert_eq!(details["hops"], 4);
    assert!(details.get("lat").is_none() && details.get("family").is_none());
    // A status report has no id, so it makes no drone entity.
    let status = run.events.iter().find(|e| matches!(e, LinkEvent::Status(_))).unwrap();
    let m = to_message(status, C24, source());
    let MessageBody::Drone { protocol, kind, details } = &m.body else { panic!() };
    assert_eq!((protocol.as_str(), kind.as_str()), ("capture", "status"));
    assert!(details.get("id").is_none() && details["links"] == 1);
    assert_eq!(m.frequency_hz, C24);
}

#[test]
fn fold_finds_a_packet_clock_and_bands_are_named() {
    let starts: Vec<f64> = (0..200).filter(|k| k % 7 != 3).map(|k| 0.3 + k as f64 * 4e-3 * (1.0 + 50e-6)).collect();
    assert!(fold(&starts, 4e-3, 60e-6).0 > 0.95);
    assert!(fold(&starts, 2e-3, 60e-6).0 > 0.95, "a submultiple folds too");
    assert!(fold(&starts, 3.85e-3, 60e-6).0 < 0.3);
    assert!(fold(&starts, 625e-6, 60e-6).0 < 0.4);
    // Two bursts per frame, 4 ms apart.
    let twice: Vec<f64> = (0..100).flat_map(|k| [k as f64 * 11e-3, k as f64 * 11e-3 + 4e-3]).collect();
    let (a, b) = fold(&twice, 11e-3, 60e-6);
    assert!((a - 0.5).abs() < 0.02 && (b - 0.5).abs() < 0.02, "{a} {b}");
    assert_eq!(band_of(2.44e9).map(|b| b.name), Some("2g4"));
    assert_eq!(band_of(915e6).map(|b| b.name), Some("915"));
    assert_eq!(band_of(5.8e9).map(|b| b.name), Some("5g8"));
    assert!(band_of(1.85e9).is_none() && band_of(137e6).is_none());
}

#[test]
fn a_recording_of_a_second_still_confirms_a_link() {
    // Too short for two evaluations a second apart: the end of the stream
    // is looked at in two halves instead.
    let mut sc = Scene::new(5e6, NOISE, 90);
    sc.add_hopper(hopper(Waveform::Lora { sf: 5 }, 812_500.0, 1507.4, 2000.0, 4), 0.0, 1.0, 8.0);
    let run = detect(&sc, C24, 0.9);
    let r = only_link(&run);
    assert_eq!((r.family.as_str(), r.variant.as_deref()), ("elrs", Some("500 Hz LoRa")));
    // A link that is only there in the second half is not confirmed.
    let mut sc = Scene::new(5e6, NOISE, 91);
    sc.add_hopper(hopper(Waveform::Lora { sf: 5 }, 812_500.0, 1507.4, 2000.0, 4), 0.5, 1.0, 8.0);
    let run = detect(&sc, C24, 0.9);
    assert!(run.links.is_empty(), "links: {:?}", run.links.keys().collect::<Vec<_>>());
    // Nor is one that stopped before the second half.
    let mut sc = Scene::new(5e6, NOISE, 94);
    sc.add_hopper(hopper(Waveform::Lora { sf: 5 }, 812_500.0, 1507.4, 2000.0, 4), 0.0, 0.3, 8.0);
    let run = detect(&sc, C24, 0.9);
    assert!(run.links.is_empty(), "links: {:?}", run.links.keys().collect::<Vec<_>>());
    // Short Wi-Fi and plain noise stay quiet.
    let mut sc = Scene::new(20e6, NOISE, 92);
    sc.add_ofdm(0.0, 16.6e6, 312.5e3, 0.25, 1.5e-3, 4e-3, true, 0.0, 1.0, 15.0);
    assert!(detect(&sc, 2_437_000_000, 0.9).links.is_empty());
    assert!(detect(&Scene::new(5e6, NOISE, 93), C24, 0.9).links.is_empty());
}
