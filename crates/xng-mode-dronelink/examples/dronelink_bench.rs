//! Benchmark helper for `bench/dronelink`.
//!
//! dronelink_bench list
//! dronelink_bench sim <scenario> <out.cf32> <rate> <seconds> <snr_db> [seed]
//! dronelink_bench run <in.{cf32,cs16,cs8,cu8}> <rate> <center_hz> [bursts.jsonl]
//!
//! `sim` writes a synthetic capture of one scenario and prints, as JSON, the
//! carrier it stands for and the family a detector should name (`null` for
//! scenarios with no drone link). `run` feeds a capture through the detector
//! and prints one JSON object: the links found (last report of each), the
//! status counters and how much faster than real time it ran.

use num_complex::Complex;
use std::io::{BufWriter, Read, Write};
use xng_mode_dronelink::modulate::{Hopper, Scene, Waveform};
use xng_mode_dronelink::classify::TrackerConfig;
use xng_mode_dronelink::features::ExtractorConfig;
use xng_mode_dronelink::{DroneLinkDecoder, LinkEvent};

const NOISE: f64 = 1e-4;

struct Scenario {
    name: &'static str,
    center_hz: u64,
    family: Option<&'static str>,
    what: &'static str,
}

const SCENARIOS: [Scenario; 17] = [
    Scenario { name: "elrs24-500", center_hz: 2_440_000_000, family: Some("elrs"), what: "ExpressLRS 2.4 GHz 500 Hz LoRa" },
    Scenario { name: "elrs24-150", center_hz: 2_440_000_000, family: Some("elrs"), what: "ExpressLRS 2.4 GHz 150 Hz LoRa" },
    Scenario { name: "elrs24-f1000", center_hz: 2_440_000_000, family: Some("elrs"), what: "ExpressLRS 2.4 GHz 1000 Hz FLRC" },
    Scenario { name: "elrs900-200", center_hz: 915_000_000, family: Some("elrs"), what: "ExpressLRS 915 MHz 200 Hz LoRa" },
    Scenario { name: "elrs900-50", center_hz: 868_000_000, family: Some("elrs"), what: "ExpressLRS 868 MHz 50 Hz LoRa" },
    Scenario { name: "crossfire-150", center_hz: 868_000_000, family: Some("crossfire"), what: "Crossfire 150 Hz FSK" },
    Scenario { name: "frsky", center_hz: 2_440_000_000, family: Some("frsky"), what: "FrSky ACCST, 9 ms frames" },
    Scenario { name: "flysky", center_hz: 2_440_000_000, family: Some("flysky"), what: "FlySky AFHDS 2A, 3.85 ms frames" },
    Scenario { name: "spektrum", center_hz: 2_440_000_000, family: Some("spektrum"), what: "Spektrum DSMX, 11 ms frames sent twice" },
    Scenario { name: "fhss-7ms", center_hz: 2_440_000_000, family: Some("fhss-control"), what: "unknown hopper on a 7 ms clock" },
    Scenario { name: "ocusync-10", center_hz: 2_440_000_000, family: Some("dji-ocusync"), what: "10 MHz OFDM, 15 kHz spacing, 4 of 6 ms" },
    Scenario { name: "ocusync-20", center_hz: 5_800_000_000, family: Some("dji-ocusync"), what: "20 MHz OFDM, 15 kHz spacing, 4 of 6 ms" },
    Scenario { name: "ofdm-unknown", center_hz: 5_800_000_000, family: Some("ofdm-video"), what: "17 MHz OFDM, 43 kHz spacing, 8 of 10 ms" },
    Scenario { name: "wifi", center_hz: 2_437_000_000, family: None, what: "802.11 OFDM traffic" },
    Scenario { name: "bluetooth", center_hz: 2_440_000_000, family: None, what: "Bluetooth traffic" },
    Scenario { name: "lte", center_hz: 1_850_000_000, family: None, what: "LTE downlink (cellular band)" },
    Scenario { name: "noise", center_hz: 2_440_000_000, family: None, what: "noise only" },
];

fn build(name: &str, rate: f64, secs: f64, snr: f64, seed: u64) -> Option<Scene> {
    let mut sc = Scene::new(rate, NOISE, seed);
    // As many 1 MHz channels as fit 80 % of the capture, at most 40.
    let channels = (((rate * 0.8) / 1e6) as usize).clamp(2, 40);
    let hop = |wf: Waveform, bw: f64, air_us: f64, period_us: f64| Hopper {
        waveform: wf,
        bandwidth_hz: bw,
        burst_s: air_us * 1e-6,
        period_s: period_us * 1e-6,
        first_offset_hz: -((channels - 1) as f64) * 0.5e6,
        channel_spacing_hz: 1e6,
        channels,
        skip_every: 8,
        jitter_s: 0.0,
    };
    let gfsk = |r: f64, d: f64| Waveform::Gfsk { bit_rate: r, deviation_hz: d };
    let (t0, t1) = (0.05, secs - 0.05);
    match name {
        "elrs24-500" => drop(sc.add_hopper(hop(Waveform::Lora { sf: 5 }, 812_500.0, 1507.4, 2000.0), t0, t1, snr)),
        "elrs24-150" => drop(sc.add_hopper(hop(Waveform::Lora { sf: 7 }, 812_500.0, 5891.9, 6666.0), t0, t1, snr)),
        "elrs24-f1000" => drop(sc.add_hopper(hop(gfsk(1.3e6, 325e3), 1.3e6, 388.8, 1000.0), t0, t1, snr)),
        "elrs900-200" => drop(sc.add_hopper(hop(Waveform::Lora { sf: 6 }, 500e3, 4640.0, 5000.0), t0, t1, snr)),
        "elrs900-50" => drop(sc.add_hopper(hop(Waveform::Lora { sf: 8 }, 500e3, 19580.0, 20000.0), t0, t1, snr)),
        "crossfire-150" => drop(sc.add_hopper(hop(gfsk(85e3, 42e3), 0.2e6, 4000.0, 6666.7), t0, t1, snr)),
        "frsky" => drop(sc.add_hopper(hop(gfsk(250e3, 50e3), 0.3e6, 4000.0, 9000.0), t0, t1, snr)),
        "flysky" => drop(sc.add_hopper(hop(gfsk(500e3, 186e3), 0.6e6, 1400.0, 3850.0), t0, t1, snr)),
        "spektrum" => {
            let mut h = hop(gfsk(1e6, 300e3), 1.2e6, 1500.0, 11000.0);
            h.skip_every = 0;
            sc.add_hopper(h, t0, t1, snr);
            h.first_offset_hz += 0.5e6;
            sc.add_hopper(h, t0 + 4e-3, t1, snr);
        }
        "fhss-7ms" => drop(sc.add_hopper(hop(gfsk(250e3, 60e3), 0.3e6, 2500.0, 7000.0), t0, t1, snr)),
        "ocusync-10" => drop(sc.add_ofdm(0.5e6, 10e6, 15e3, 0.07, 4e-3, 6e-3, false, t0, t1, snr)),
        "ocusync-20" => drop(sc.add_ofdm(0.0, 20e6, 15e3, 0.07, 4e-3, 6e-3, false, t0, t1, snr)),
        "ofdm-unknown" => drop(sc.add_ofdm(0.0, 17e6, 43e3, 0.125, 8e-3, 10e-3, false, t0, t1, snr)),
        "wifi" => drop(sc.add_ofdm(0.0, 16.6e6, 312.5e3, 0.25, 1.5e-3, 4e-3, true, t0, t1, snr)),
        "bluetooth" => drop(sc.add_bluetooth(-39e6, 0.0, t1, 0.8, snr)),
        "lte" => drop(sc.add_ofdm(0.0, 10e6, 15e3, 0.07, 4e-3, 6e-3, false, t0, t1, snr)),
        "noise" => {}
        _ => return None,
    }
    Some(sc)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("list") => {
            let v: Vec<_> = SCENARIOS
                .iter()
                .map(|s| serde_json::json!({"name": s.name, "center_hz": s.center_hz, "family": s.family, "what": s.what}))
                .collect();
            println!("{}", serde_json::to_string(&v).unwrap());
        }
        Some("sim") if args.len() >= 7 => sim(&args),
        Some("run") if args.len() >= 5 => run(&args),
        _ => {
            eprintln!("usage: dronelink_bench list | sim <scenario> <out.cf32> <rate> <seconds> <snr_db> [seed] | run <in> <rate> <center_hz> [bursts.jsonl]");
            std::process::exit(2);
        }
    }
}

fn sim(a: &[String]) {
    let rate: f64 = a[4].parse().unwrap();
    let secs: f64 = a[5].parse().unwrap();
    let snr: f64 = a[6].parse().unwrap();
    let seed: u64 = a.get(7).map(|s| s.parse().unwrap()).unwrap_or(1);
    let Some(info) = SCENARIOS.iter().find(|s| s.name == a[2]) else {
        eprintln!("unknown scenario {} (see `list`)", a[2]);
        std::process::exit(2);
    };
    let sc = build(&a[2], rate, secs, snr, seed).unwrap();
    let mut w = BufWriter::new(std::fs::File::create(&a[3]).unwrap());
    let chunk = (rate * 0.05) as usize;
    let total = (rate * secs) as u64;
    let mut at = 0u64;
    while at < total {
        let n = chunk.min((total - at) as usize);
        for s in sc.render(at, n) {
            w.write_all(&s.re.to_le_bytes()).unwrap();
            w.write_all(&s.im.to_le_bytes()).unwrap();
        }
        at += n as u64;
    }
    println!(
        "{}",
        serde_json::json!({"scenario": info.name, "center_hz": info.center_hz, "family": info.family,
            "rate": rate, "seconds": secs, "snr_db": snr, "bursts": sc.truth.len()})
    );
}

fn run(a: &[String]) {
    let rate: f64 = a[3].parse().unwrap();
    let center: u64 = a[4].parse::<f64>().unwrap() as u64;
    // Sample format: DRONELINK_FORMAT, else the file extension.
    let ext = std::env::var("DRONELINK_FORMAT")
        .unwrap_or_else(|_| a[2].rsplit('.').next().unwrap_or("cf32").to_string())
        .to_ascii_lowercase();
    let bytes_per = match ext.as_str() {
        "cs16" => 4,
        "cs8" | "cu8" => 2,
        _ => 8,
    };
    let mut f = std::fs::File::open(&a[2]).unwrap();
    // A link is reported after two evaluations in a row, one second apart.
    // A recording shorter than that is evaluated three times over its length
    // so the same rule can be met.
    let length_s = f.metadata().map(|m| m.len() as f64 / bytes_per as f64 / rate).unwrap_or(f64::MAX);
    let mut tr = TrackerConfig::default();
    if length_s < 4.0 * tr.interval_s {
        tr.interval_s = (length_s / 3.0).max(0.1);
    }
    let mut d = DroneLinkDecoder::with_config(rate, center, ExtractorConfig::default(), tr).unwrap();
    let mut buf = vec![0u8; bytes_per * (1 << 18)];
    let mut iq: Vec<Complex<f32>> = Vec::with_capacity(1 << 18);
    let mut bursts = Vec::new();
    let mut events = Vec::new();
    let mut samples = 0u64;
    let mut busy = std::time::Duration::ZERO;
    loop {
        let mut got = 0;
        while got < buf.len() {
            let n = f.read(&mut buf[got..]).unwrap();
            if n == 0 {
                break;
            }
            got += n;
        }
        if got < bytes_per {
            break;
        }
        iq.clear();
        for c in buf[..got - got % bytes_per].chunks_exact(bytes_per) {
            iq.push(match ext.as_str() {
                "cs16" => Complex::new(
                    i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0,
                    i16::from_le_bytes([c[2], c[3]]) as f32 / 32768.0,
                ),
                "cs8" => Complex::new(c[0] as i8 as f32 / 128.0, c[1] as i8 as f32 / 128.0),
                "cu8" => Complex::new((c[0] as f32 - 127.5) / 127.5, (c[1] as f32 - 127.5) / 127.5),
                _ => Complex::new(
                    f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                    f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                ),
            });
        }
        samples += iq.len() as u64;
        let t = std::time::Instant::now();
        events.extend(d.process_with_bursts(&iq, Some(&mut bursts)));
        busy += t.elapsed();
    }
    let t = std::time::Instant::now();
    events.extend(d.finish(Some(&mut bursts)));
    busy += t.elapsed();
    if let Some(path) = a.get(5) {
        let mut w = BufWriter::new(std::fs::File::create(path).unwrap());
        for b in &bursts {
            writeln!(w, "{}", serde_json::to_string(b).unwrap()).unwrap();
        }
    }
    let mut links = std::collections::BTreeMap::new();
    let mut first = std::collections::BTreeMap::new();
    let mut rejected = (0u32, 0u32, 0u32, 0u32);
    for e in &events {
        match e {
            LinkEvent::Link(r) => {
                first.entry(r.id.clone()).or_insert(r.last_seen_s);
                links.insert(r.id.clone(), r.clone());
            }
            LinkEvent::Status(s) => {
                rejected.0 += s.rejected_wifi;
                rejected.1 += s.rejected_bluetooth;
                rejected.2 += s.rejected_analog_video;
                rejected.3 += s.unclassified;
            }
        }
    }
    let seconds = samples as f64 / rate;
    let links: Vec<_> = links
        .values()
        .map(|r| {
            let mut v = serde_json::to_value(r).unwrap();
            v["reported_after_s"] = serde_json::json!(first[&r.id]);
            v
        })
        .collect();
    println!(
        "{}",
        serde_json::json!({
            "seconds": seconds,
            "bursts": bursts.len(),
            "links": links,
            "rejected": {"wifi": rejected.0, "bluetooth": rejected.1, "analog_video": rejected.2, "unclassified": rejected.3},
            "realtime_factor": if busy.as_secs_f64() > 0.0 { seconds / busy.as_secs_f64() } else { 0.0 },
        })
    );
}
