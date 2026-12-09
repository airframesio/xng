//! Corpus tests: xng's reading of real and synthetic captures against
//! tshark's.
//!
//! The `.tshark.tsv` files next to the captures are the output of
//! `bench/rid-nan/tshark-ref.sh` (Wireshark 4.2.2's `wifi_nan` dissector):
//! one line per NAN frame with its addressing, service IDs, instance IDs,
//! service control, service info bytes, extension control, update
//! indicator and master preference. The tests require xng to produce the
//! same lines, so every field here is checked against an independent
//! implementation rather than against this crate's own expectations.
//!
//! * `odid_wifi_sample.pcap`: the public Open Drone ID sample capture
//!   (opendroneid/wireshark-dissector, Apache-2.0): an ESP32 transmitter
//!   on channel 6, 21 NAN Service Discovery Frames, 21 NAN sync beacons
//!   and 21 ordinary beacons.
//! * `synthetic.pcap`, `synthetic-malformed.pcap`: written by
//!   `bench/rid-nan/gen_corpus.py`, an independent Python encoder.

mod support;

use support::{read_pcap, tsv_line, CapFrame};
use xng_mode_rid_nan::{
    conformance, pack, parse_mpdu, Anomaly, CounterEvent, CounterTracker, FrameKind, RxInfo,
    RID_CLUSTER_ID,
};

fn load(name: &str) -> Vec<CapFrame> {
    let path = format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"));
    read_pcap(&std::fs::read(&path).unwrap()).unwrap()
}

fn golden(name: &str) -> Vec<String> {
    let path = format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).unwrap().lines().map(str::to_string).collect()
}

fn xng_lines(frames: &[CapFrame]) -> Vec<String> {
    frames
        .iter()
        .filter_map(|f| parse_mpdu(&f.mpdu).ok().map(|(h, n)| tsv_line(f.number, &h, &n)))
        .collect()
}

fn rx(f: &CapFrame) -> RxInfo {
    RxInfo { frequency_hz: f.frequency_hz, rate_kbps: f.rate_kbps }
}

#[test]
fn public_sample_matches_tshark_on_every_nan_frame() {
    let frames = load("odid_wifi_sample.pcap");
    assert_eq!(frames.len(), 63);
    let ours = xng_lines(&frames);
    let theirs = golden("odid_wifi_sample.tshark.tsv");
    assert_eq!(ours.len(), 42);
    assert_eq!(ours, theirs);
}

#[test]
fn synthetic_corpus_matches_tshark_on_every_nan_frame() {
    let ours = xng_lines(&load("synthetic.pcap"));
    let theirs = golden("synthetic.tshark.tsv");
    assert_eq!(ours.len(), 15);
    assert_eq!(ours, theirs);
}

#[test]
fn public_sample_yields_every_remote_id_frame_in_order() {
    let frames = load("odid_wifi_sample.pcap");
    let mut counters = CounterTracker::new();
    let (mut sdf, mut sync, mut types) = (0, 0, Vec::new());
    let mut sender = None;
    for f in &frames {
        let Ok((hdr, nan)) = parse_mpdu(&f.mpdu) else { continue };
        match nan.kind {
            FrameKind::SyncBeacon => {
                sync += 1;
                assert!(nan.advertises_remote_id());
                assert!(nan.remote_id().is_none());
                assert_eq!(nan.master_preference(), Some(254));
            }
            FrameKind::ServiceDiscovery => {
                sdf += 1;
                let rid = nan.remote_id().expect("every SDF in the sample carries Remote ID");
                assert_eq!(rid.service_update_indicator, Some(rid.message_counter));
                let s = pack::summarize(rid.odid).unwrap();
                assert_eq!((s.version, s.types.len(), s.trailing), (0, 1, 0));
                types.push(s.types[0]);
                counters.observe(hdr.addr2, rid.message_counter);
                sender = Some(hdr.addr2);
                // This transmitter departs from F3411 in two ways a strict
                // receiver trips over; both are reported, neither is fatal.
                assert_eq!(
                    conformance(&hdr, &nan, &rx(f)),
                    vec![Anomaly::ClusterIdNotF3411, Anomaly::NonOfdmRate]
                );
            }
            FrameKind::DiscoveryBeacon => panic!("no discovery beacons in the sample"),
        }
    }
    assert_eq!((sdf, sync), (21, 21));
    // Counters 0x22..=0x37 with 0x2e missing from the capture.
    let st = counters.stats(&sender.unwrap()).unwrap();
    assert_eq!((st.received, st.repeats, st.missed), (21, 0, 1));
    // Operator ID, Location x6, Self-ID, Location x2, System, ...
    assert_eq!(&types[..9], &[5, 1, 1, 1, 1, 1, 3, 1, 1]);
    assert_eq!(types.iter().filter(|t| **t == 4).count(), 2);
}

#[test]
fn synthetic_frames_decode_as_built() {
    let frames = load("synthetic.pcap");
    let get = |n: usize| {
        let f = &frames[n - 1];
        let (h, nan) = parse_mpdu(&f.mpdu).unwrap();
        let a = conformance(&h, &nan, &rx(f));
        (h, nan, a)
    };
    // 1: fully conformant, five messages.
    let (h, nan, a) = get(1);
    assert_eq!(h.addr3, RID_CLUSTER_ID);
    assert!(a.is_empty(), "{a:?}");
    let rid = nan.remote_id().unwrap();
    assert_eq!(rid.message_counter, 1);
    assert_eq!(pack::summarize(rid.odid).unwrap().types, vec![0, 1, 3, 4, 5]);
    // 2: channel 149, nine messages.
    let (_, nan, a) = get(2);
    assert!(a.is_empty(), "{a:?}");
    assert_eq!(pack::summarize(nan.remote_id().unwrap().odid).unwrap().types.len(), 9);
    assert_eq!(frames[1].frequency_hz, Some(5_745_000_000));
    // 3: channel 44 is a discovery channel too.
    assert!(get(3).2.is_empty());
    // 4: Action No Ack is decoded and noted.
    assert_eq!(get(4).2, vec![Anomaly::ActionNoAck]);
    // 5: attributes ahead of the Service Descriptor.
    let (_, nan, a) = get(5);
    assert!(a.is_empty(), "{a:?}");
    assert_eq!(nan.remote_id().unwrap().message_counter, 5);
    // 6: Remote ID is the second service in the frame.
    let (_, nan, _) = get(6);
    assert_eq!(nan.service_descriptors().count(), 2);
    assert_eq!(nan.remote_id().unwrap().message_counter, 6);
    // 7: a NAN publish that is not Remote ID yields nothing.
    let (_, nan, a) = get(7);
    assert!(nan.remote_id().is_none() && !nan.advertises_remote_id() && a.is_empty());
    // 8: optional fields before the service info.
    let (_, nan, a) = get(8);
    assert_eq!(nan.remote_id().unwrap().message_counter, 8);
    assert_eq!(a, vec![Anomaly::ServiceControlNotPublishInfo]);
    // 9: no extension attribute.
    assert_eq!(get(9).2, vec![Anomaly::ExtensionMissing]);
    // 10: HT Control field; 11: FCS stripped.
    assert_eq!(get(10).0.body_offset, 28);
    assert_eq!(get(10).1.remote_id().unwrap().message_counter, 10);
    assert!(get(11).2.is_empty());
    assert_eq!(get(11).1.remote_id().unwrap().message_counter, 11);
    // 12: Wi-Fi Direct public action is not NAN.
    assert!(parse_mpdu(&frames[11].mpdu).is_err());
    // 13: a sync beacon advertising Remote ID; 14: a discovery beacon that does not.
    let (_, nan, _) = get(13);
    assert_eq!(nan.kind, FrameKind::SyncBeacon);
    assert!(nan.advertises_remote_id());
    let (_, nan, _) = get(14);
    assert_eq!(nan.kind, FrameKind::DiscoveryBeacon);
    assert!(!nan.advertises_remote_id());
    // 15: everything a strict receiver objects to, still decoded.
    let (_, nan, a) = get(15);
    assert_eq!(nan.remote_id().unwrap().message_counter, 15);
    assert_eq!(
        a,
        vec![
            Anomaly::NonOfdmRate,
            Anomaly::DestinationNotNanNetworkId,
            Anomaly::InstanceIdNotOne,
            Anomaly::ExtensionControlUnexpected,
            Anomaly::UpdateIndicatorNotCounter,
        ]
    );
    // 16: F3411-19 pack heard on channel 1.
    let (_, nan, a) = get(16);
    assert_eq!(pack::summarize(nan.remote_id().unwrap().odid).unwrap().version, 0);
    assert_eq!(a, vec![Anomaly::OffDiscoveryChannel]);
}

#[test]
fn malformed_frames_are_survived_and_reported() {
    let frames = load("synthetic-malformed.pcap");
    assert_eq!(frames.len(), 11);
    let get = |n: usize| {
        let f = &frames[n - 1];
        parse_mpdu(&f.mpdu).map(|(h, nan)| {
            let a = conformance(&h, &nan, &rx(f));
            (nan, a)
        })
    };
    // 1: cut inside the pack: the bytes that arrived are handed on, flagged.
    let (nan, a) = get(1).unwrap();
    assert!(nan.truncated);
    assert!(nan.remote_id().is_some());
    assert!(a.contains(&Anomaly::Truncated) && a.contains(&Anomaly::MalformedPack));
    // 2: cut inside the descriptor header: NAN, but no service to report.
    let (nan, _) = get(2).unwrap();
    assert!(nan.truncated && nan.remote_id().is_none());
    // 3: cut inside the action header.
    assert!(get(3).is_err());
    // 4: service info length larger than the attribute.
    let (nan, a) = get(4).unwrap();
    assert!(nan.remote_id_descriptor().unwrap().truncated);
    assert!(a.contains(&Anomaly::Truncated));
    // 5: pack promises nine messages and holds one.
    assert!(get(5).unwrap().1.contains(&Anomaly::MalformedPack));
    // 6, 7: counter only, and no service info: no payload, flagged.
    for n in [6, 7] {
        let (nan, a) = get(n).unwrap();
        assert!(nan.remote_id().is_none());
        assert!(a.contains(&Anomaly::MalformedPack), "frame {n}: {a:?}");
    }
    // 8: attribute length far past the frame.
    let (nan, _) = get(8).unwrap();
    assert!(nan.truncated && nan.remote_id().is_none());
    // 9: bytes after the pack.
    let (nan, a) = get(9).unwrap();
    assert!(nan.remote_id().is_some());
    assert_eq!(a, vec![Anomaly::TrailingBytes]);
    // 10: beacon with a cut NAN element still shows its master indication.
    let (nan, _) = get(10).unwrap();
    assert!(nan.truncated);
    assert_eq!(nan.master_preference(), Some(254));
    // 11: an SDF with no attributes.
    let (nan, a) = get(11).unwrap();
    assert!(nan.attributes.is_empty() && a.is_empty());
}

#[test]
fn counter_gap_in_the_sample_is_one_missed_frame() {
    let frames = load("odid_wifi_sample.pcap");
    let mut t = CounterTracker::new();
    let mut gaps = Vec::new();
    for f in &frames {
        if let Ok((h, nan)) = parse_mpdu(&f.mpdu) {
            if let Some(rid) = nan.remote_id() {
                if let CounterEvent::Missed(n) = t.observe(h.addr2, rid.message_counter) {
                    gaps.push((rid.message_counter, n));
                }
            }
        }
    }
    assert_eq!(gaps, vec![(0x2f, 1)]);
}

/// No input may panic the parser: every prefix of every corpus frame, and
/// every single-byte corruption of the Remote ID frames.
#[test]
fn truncations_and_corruptions_never_panic() {
    for name in ["odid_wifi_sample.pcap", "synthetic.pcap", "synthetic-malformed.pcap"] {
        for f in load(name) {
            for n in 0..=f.mpdu.len() {
                if let Ok((h, nan)) = parse_mpdu(&f.mpdu[..n]) {
                    let _ = conformance(&h, &nan, &rx(&f));
                    let _ = xng_mode_rid_nan::link_json(&h, &nan, &rx(&f));
                }
            }
            let mut m = f.mpdu.clone();
            for i in 0..m.len() {
                for v in [0x00, 0xFF, m[i] ^ 0x80, m[i].wrapping_add(1)] {
                    let keep = m[i];
                    m[i] = v;
                    if let Ok((h, nan)) = parse_mpdu(&m) {
                        let _ = nan.remote_id();
                        let _ = conformance(&h, &nan, &rx(&f));
                    }
                    m[i] = keep;
                }
            }
        }
    }
}
