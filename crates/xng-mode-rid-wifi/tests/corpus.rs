//! End-to-end decode of the public Open Drone ID Wi-Fi beacon sample
//! (opendroneid/wireshark-dissector, Apache-2.0) and of the same frames
//! sent through the 802.11b DSSS modem.
//!
//! The expected values below are what Wireshark's Open Drone ID dissector
//! shows for the capture (see docs/notes/RID-WIFI.md for how the reference
//! outputs are produced and compared).

use serde_json::Value;
use xng_mode_rid_wifi::{RidWifiDecoder, RidWifiSdrDecoder};
use xng_types::{AppInfo, Message, MessageBody, Mode, Provenance, StationIdentity};
use xng_wifi::dsss::{modulate, SIGNAL_1M};
use xng_wifi::pcap::PcapReader;

fn prov() -> Provenance {
    Provenance {
        station: StationIdentity::new("TEST"),
        app: AppInfo::xng(),
        sdr: None,
        channel: None,
    }
}

fn sample() -> Vec<xng_wifi::WifiFrame> {
    let path = format!("{}/../xng-wifi/tests/data/odid_wifi_bcn_sample.pcap", env!("CARGO_MANIFEST_DIR"));
    PcapReader::open(path).unwrap().frames().map(Result::unwrap).collect()
}

fn details(m: &Message) -> &Value {
    match &m.body {
        MessageBody::Drone { protocol, kind, details } => {
            assert_eq!(protocol, "open_drone_id");
            assert_eq!(kind, "pack");
            details
        }
        other => panic!("not a drone message: {other:?}"),
    }
}

fn check_first(m: &Message) {
    assert_eq!(m.mode, Mode::RidWifi);
    assert_eq!(m.frequency_hz, 2_437_000_000);
    assert!(m.decode.crc_ok);
    let d = details(m);
    assert_eq!(d["transport"], "wifi_beacon");
    assert_eq!(d["sender"], "84:cc:a8:60:43:24");
    assert_eq!(d["counter"], 208);
    assert_eq!(d["description"], "Recreational");
    assert_eq!(d["operator"]["id"], "GBR-OP-123ABCD");
    assert!((d["lat"].as_f64().unwrap() - 45.5457468).abs() < 1e-7);
    assert!((d["lon"].as_f64().unwrap() + 122.9681496).abs() < 1e-7);
    assert_eq!(d["alt_geo_m"], 237.0);
    assert_eq!(d["height_m"], 100.0);
    assert_eq!(d["speed_mps"], 20.5);
    assert_eq!(d["track_deg"], 92.0);
    assert!((d["operator"]["lat"].as_f64().unwrap() - 45.5443876).abs() < 1e-7);
    assert_eq!(d["odid"]["basic_id"][0]["id"], "MFG1A0123456789");
    assert_eq!(d["odid"]["system"]["class_eu"], "c4");
    assert_eq!(d["link"]["ssid"], "GBR-OP-123ABCD");
    assert_eq!(d["link"]["bssid"], "84:cc:a8:60:43:24");
    assert_eq!(d["link"]["tx_channel"], 6);
    assert_eq!(d["link"]["frame"], "beacon");
}

#[test]
fn beacon_sample_decodes_every_frame() {
    let p = prov();
    let mut dec = RidWifiDecoder::new();
    dec.set_dedup(None);
    let msgs: Vec<Message> =
        sample().iter().flat_map(|f| dec.handle_frame(f, None, &p)).collect();
    assert_eq!(msgs.len(), 21, "one message per beacon");
    check_first(&msgs[0]);
    let d = details(&msgs[0]);
    assert_eq!(d["link"]["channel"], 6);
    assert_eq!(d["link"]["rate_kbps"], 1000);
    assert_eq!(d["link"]["rssi_unit"], "dBm");
    assert_eq!(msgs[0].signal.rssi_db, Some(-33.0));
    assert_eq!(msgs[0].timestamp.to_rfc3339(), "2021-05-21T21:52:11.161999+00:00");
    // The raw 802.11 frame travels with the message for re-decoding.
    assert_eq!(msgs[0].raw.as_ref().unwrap()[0], 0x80);

    // The drone moves: positions change across the capture and every one
    // lies within a few hundred metres of the operator.
    let pos: Vec<(f64, f64)> = msgs
        .iter()
        .map(|m| (details(m)["lat"].as_f64().unwrap(), details(m)["lon"].as_f64().unwrap()))
        .collect();
    let mut distinct = pos.clone();
    distinct.dedup();
    assert!(distinct.len() >= 10, "only {} distinct positions", distinct.len());
    assert!(pos.iter().all(|(la, lo)| (la - 45.5457).abs() < 0.01 && (lo + 122.968).abs() < 0.01));

    let s = dec.stats();
    assert_eq!((s.frames, s.beacons, s.rid_elements, s.messages), (21, 21, 21, 21));
    assert_eq!((s.bad_fcs, s.malformed, s.duplicates), (0, 0, 0));
    assert_eq!(dec.drones(), 1);
}

#[test]
fn unchanged_repeats_are_suppressed_by_default() {
    let p = prov();
    let frames = sample();
    let mut dec = RidWifiDecoder::new();
    // The same beacon three times within a second, then again later.
    let mut f = frames[0].clone();
    let mut n = 0;
    for ms in [0, 200, 400, 1500] {
        f.timestamp = frames[0].timestamp + chrono::Duration::milliseconds(ms);
        n += dec.handle_frame(&f, None, &p).len();
    }
    assert_eq!(n, 2);
    assert_eq!(dec.stats().duplicates, 2);
    // New content from the same sender is never suppressed.
    assert_eq!(dec.handle_frame(&frames[5], None, &p).len(), 1);
}

#[test]
fn nan_sample_decodes_beacons_and_nan_action_frames() {
    // The NAN sample's transmitter sends Remote ID three ways: ordinary
    // beacons with the vendor element, NAN Service Discovery (action)
    // frames, and NAN sync beacons that carry no Remote ID payload. The
    // first two decode, each under its own transport, as one transmitter.
    let path = format!("{}/../xng-wifi/tests/data/odid_wifi_sample.pcap", env!("CARGO_MANIFEST_DIR"));
    let p = prov();
    let mut dec = RidWifiDecoder::new();
    dec.set_dedup(None);
    let mut from_action = 0;
    let mut msgs = Vec::new();
    for f in PcapReader::open(path).unwrap().frames() {
        let f = f.unwrap();
        let got = dec.handle_frame(&f, None, &p);
        if f.mac().is_some_and(|m| m.subtype == xng_wifi::SUBTYPE_ACTION) {
            from_action += got.len();
        }
        msgs.extend(got);
    }
    assert_eq!(from_action, 21);
    let s = dec.stats();
    assert_eq!(s.frames, 63);
    assert_eq!(s.nan_frames, 21);
    assert_eq!((s.rid_elements + s.nan_frames) as usize, msgs.len());
    assert!(s.beacons > s.rid_elements, "sync beacons carry no Remote ID");
    // These beacons carry packs of a single message, a different type
    // each time; the tracker still names the same transmitter throughout.
    let mut kinds = std::collections::BTreeSet::new();
    let mut nan = 0;
    for m in &msgs {
        let MessageBody::Drone { kind, details: d, .. } = &m.body else {
            panic!("not a drone message");
        };
        kinds.insert(kind.clone());
        assert_eq!(d["sender"], "84:cc:a8:60:43:24");
        if d["transport"] == "wifi_nan" {
            nan += 1;
            assert_eq!(d["link"]["frame"], "nan_sdf");
            assert_eq!(d["link"]["nan"]["cluster_id"], "50:6f:9a:01:01:79");
            assert_eq!(d["link"]["nan"]["instance_id"], 1);
            assert_eq!(
                d["link"]["nan"]["anomalies"],
                serde_json::json!(["cluster_id_not_f3411", "non_ofdm_rate"])
            );
        } else {
            assert_eq!(d["transport"], "wifi_beacon");
        }
    }
    assert_eq!(nan, 21);
    assert_eq!(dec.drones(), 1);
    assert!(kinds.len() >= 2, "{kinds:?}");
}

#[test]
fn french_and_astm_elements_in_one_beacon() {
    let p = prov();
    let mut frame = sample()[0].clone();
    // Append a French element to the real beacon.
    let mut tlv = vec![1, 1, 1, 2, 30];
    tlv.extend_from_slice(b"ILM000000000000000000000ABC123");
    tlv.extend_from_slice(&[4, 4]);
    tlv.extend_from_slice(&4_885_837i32.to_be_bytes());
    tlv.extend_from_slice(&[5, 4]);
    tlv.extend_from_slice(&229_448i32.to_be_bytes());
    tlv.extend_from_slice(&[8, 4]);
    tlv.extend_from_slice(&4_885_800i32.to_be_bytes());
    tlv.extend_from_slice(&[9, 4]);
    tlv.extend_from_slice(&229_400i32.to_be_bytes());
    tlv.extend_from_slice(&[7, 2, 0, 42, 10, 1, 9, 11, 2, 0, 90]);
    frame.data.extend_from_slice(&[221, (tlv.len() + 4) as u8, 0x6A, 0x5C, 0x35, 0x01]);
    frame.data.extend_from_slice(&tlv);

    let mut dec = RidWifiDecoder::new();
    let msgs = dec.handle_frame(&frame, None, &p);
    assert_eq!(msgs.len(), 2);
    check_first(&msgs[0]);
    let MessageBody::Drone { protocol, kind, details: d } = &msgs[1].body else {
        panic!("not a drone message");
    };
    assert_eq!((protocol.as_str(), kind.as_str()), ("french_rid", "beacon"));
    assert_eq!(d["id"], "ILM000000000000000000000ABC123");
    assert_eq!(d["manufacturer_code"], "ILM");
    assert!((d["lat"].as_f64().unwrap() - 48.85837).abs() < 1e-9);
    assert_eq!(d["height_m"], 42);
    assert_eq!(d["speed_mps"], 9);
    assert_eq!(d["track_deg"], 90);
    assert_eq!(d["operator"]["location_type"], "takeoff");
    assert_eq!(d["link"]["ssid"], "GBR-OP-123ABCD");
    assert_eq!(d["french_rid"]["version"], 1);
}

#[test]
fn corrupt_and_malformed_input_is_counted_not_decoded() {
    let p = prov();
    let frames = sample();
    let mut dec = RidWifiDecoder::new();
    let mut bad = frames[0].clone();
    bad.fcs_ok = Some(false);
    assert!(dec.handle_frame(&bad, None, &p).is_empty());
    assert_eq!(dec.stats().bad_fcs, 1);
    // Truncate the frame inside the message pack: the element no longer
    // fits and is skipped; nothing panics.
    for cut in 40..frames[0].data.len() {
        let mut f = frames[0].clone();
        f.data.truncate(cut);
        let _ = dec.handle_frame(&f, None, &p);
    }
    // An element too short to hold a message is malformed.
    let mut f = frames[0].clone();
    let at = f.data.windows(4).position(|w| w == [0xfa, 0x0b, 0xbc, 0x0d]).unwrap();
    f.data.truncate(at + 4 + 9);
    f.data[at - 1] = 4 + 9;
    assert!(dec.handle_frame(&f, None, &p).is_empty());
    assert!(dec.stats().malformed >= 1);
}

#[test]
fn sdr_path_recovers_the_same_messages_synth_iq() {
    // Real beacon bytes through the DSSS modulator and receiver: the SDR
    // route must produce the same decode as the capture file route.
    let fs = 20e6;
    let p = prov();
    let frames = sample();
    let mut iq = vec![num_complex::Complex::new(0.0f32, 0.0); 4000];
    for f in &frames {
        iq.extend(modulate(&f.data, SIGNAL_1M, false, fs).into_iter().map(|x| x * 0.2));
        iq.extend(std::iter::repeat_n(num_complex::Complex::new(0.0f32, 0.0), 40_000));
    }
    iq.extend(std::iter::repeat_n(num_complex::Complex::new(0.0f32, 0.0), 500_000));
    let mut sdr = RidWifiSdrDecoder::new(fs).unwrap();
    sdr.set_dedup(None);
    let (mut msgs, mut seen, mut ok) = (Vec::new(), 0, 0);
    for chunk in iq.chunks(262_144) {
        let (m, s, o) = sdr.process(chunk, 2_437_000_000, &p);
        msgs.extend(m);
        seen += s;
        ok += o;
    }
    assert_eq!((seen, ok, msgs.len()), (21, 21, 21));
    check_first(&msgs[0]);
    let d = details(&msgs[0]);
    assert_eq!(d["link"]["phy"], "dsss");
    assert_eq!(d["link"]["rssi_unit"], "dBFS");
    assert_eq!(d["link"]["fcs"], "ok");
    assert_eq!(d["link"]["rate_kbps"], 1000);
    // 0.2 amplitude is -14 dBFS.
    assert!((msgs[0].signal.rssi_db.unwrap() + 14.0).abs() < 1.5);

    // And the decoded content matches the file route message for message.
    let mut file = RidWifiDecoder::new();
    file.set_dedup(None);
    for (f, m) in frames.iter().zip(&msgs) {
        let want = file.handle_frame(f, None, &p).remove(0);
        assert_eq!(details(m)["odid"], details(&want)["odid"]);
        assert_eq!(m.raw, want.raw);
    }
}

/// The full capture corpus lives in airframesio/xng-corpus under
/// `iq/rid-wifi/` (see bench/README.md). With `XNG_CORPUS` pointing at a
/// clone, every capture in its manifest must yield exactly the manifest's
/// number of Remote ID beacon elements. Skipped when the corpus is absent;
/// the two vendored samples above keep CI checking without it.
#[test]
fn xng_corpus_beacon_counts() {
    let Ok(root) = std::env::var("XNG_CORPUS") else {
        eprintln!("skip: XNG_CORPUS not set");
        return;
    };
    let dir = std::path::Path::new(&root).join("iq/rid-wifi");
    let Ok(manifest) = std::fs::read_to_string(dir.join("manifest.jsonl")) else {
        eprintln!("skip: {} has no manifest.jsonl", dir.display());
        return;
    };
    let mut files = 0;
    for line in manifest.lines().filter(|l| !l.trim().is_empty()) {
        let entry: Value = serde_json::from_str(line).expect("manifest line is JSON");
        let Some(want) = entry["gate"]["rid_wifi_beacons"].as_u64() else { continue };
        let file = entry["file"].as_str().expect("manifest entry names a file");
        let mut got = 0u64;
        for frame in PcapReader::open(dir.join(file)).unwrap().frames() {
            let frame = frame.unwrap();
            got += xng_mode_rid_wifi::beacon::extract(&frame)
                .iter()
                .filter(|b| matches!(b.payload, xng_mode_rid_wifi::beacon::Payload::Odid { .. }))
                .count() as u64;
        }
        assert_eq!(got, want, "{file}");
        files += 1;
    }
    assert!(files > 0, "manifest lists no rid-wifi captures");
}
