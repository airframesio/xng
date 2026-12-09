//! Corpus tests: every capture in `tests/data` must decode to exactly what an
//! independent implementation (`tests/data/gen_fixtures.py`) and the Open
//! Drone ID reference C library say is in it.

use serde_json::Value;
use std::collections::BTreeMap;
use std::io::BufReader;
use xng_mode_rid_bt::adv::format_addr;
use xng_mode_rid_bt::{CaptureReader, CaptureStats, Origin, Phy, ReceiverStats, RidBtFrame, RidBtReceiver, Transport};

fn data(name: &str) -> String {
    format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn decode(name: &str) -> (Vec<RidBtFrame>, ReceiverStats, CaptureStats) {
    decode_path(&data(name))
}

fn decode_path(path: &str) -> (Vec<RidBtFrame>, ReceiverStats, CaptureStats) {
    let file = std::fs::File::open(path).unwrap();
    let mut reader = CaptureReader::new(BufReader::new(file)).unwrap();
    let mut rx = RidBtReceiver::new();
    let mut frames = Vec::new();
    while let Some(batch) = reader.next_batch().unwrap() {
        frames.extend(batch.iter().filter_map(|a| rx.push(a)));
    }
    (frames, rx.stats, reader.stats())
}

/// The public Open Drone ID long range sample (nRF Sniffer, LE Coded S=8,
/// AUX_ADV_IND on secondary channels), checked packet by packet.
#[test]
fn opendroneid_bt5_long_range_sample() {
    let expected: Vec<Value> = std::fs::read_to_string(data("odid_bt5_lr_sample.expected.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(expected.len(), 274);
    let (frames, stats, cap) = decode("odid_bt5_lr_sample.pcapng");

    // Every packet whose CRC the sniffer passed is a frame, in order, with
    // the same counter, payload, channel and signal level.
    let good: Vec<&Value> = expected.iter().filter(|e| e["crc_ok"] == true).collect();
    assert_eq!(good.len(), 244);
    assert_eq!(frames.len(), good.len());
    for (f, e) in frames.iter().zip(&good) {
        assert_eq!(f.counter as u64, e["counter"].as_u64().unwrap());
        assert_eq!(hex(&f.payload), e["payload"].as_str().unwrap());
        assert_eq!(f.channel.map(u64::from), e["channel"].as_u64());
        assert_eq!(f.rssi_dbm.map(|r| r as f64), e["rssi_dbm"].as_f64());
        assert_eq!(f.sender.map(|a| format_addr(&a)).as_deref(), Some("e0:7d:ea:eb:2f:1c"));
        assert_eq!(f.transport, Transport::Bt5LongRange);
        assert_eq!(f.phy, Phy::CodedS8);
        assert_eq!(f.origin, Origin::LinkLayer);
        // The reference C library saw this exact pack.
        assert!(e["c"].is_object(), "pack not in the C reference output");
    }
    assert!(frames.windows(2).all(|w| w[0].time < w[1].time));
    assert_eq!(frames[0].frequency_hz(), Some(2_424_000_000)); // channel 10

    // 30 packets failed the CRC; 28 of them still show the Remote ID header.
    assert_eq!(cap.records, 274);
    assert_eq!(cap.crc_bad, 30);
    assert_eq!(stats.crc_bad, 28);
    assert_eq!(stats.frames, 244);
    assert_eq!((stats.duplicates, stats.unknown_app, stats.truncated), (0, 0, 0));

    // The counter shows 34 broadcasts lost between the first and the last
    // good frame: the 30 damaged ones, less any before or after the good
    // span, plus those the sniffer never captured at all.
    let span = frames.last().unwrap().counter.wrapping_sub(frames[0].counter) as u64 + 256;
    assert_eq!(stats.missed, 34);
    assert_eq!(stats.missed + stats.frames, span + 1);
}

/// The CRC this crate computes agrees with the sniffer's own verdict on every
/// packet of the real capture, good and bad.
#[test]
fn crc_matches_the_sniffer_on_every_packet() {
    use xng_mode_rid_bt::ll::adv_crc_ok;
    let raw = std::fs::read(data("odid_bt5_lr_sample.pcapng")).unwrap();
    let (mut o, mut n, mut bad) = (0usize, 0, 0);
    while o + 8 <= raw.len() {
        let btype = u32::from_le_bytes(raw[o..o + 4].try_into().unwrap());
        let len = u32::from_le_bytes(raw[o + 4..o + 8].try_into().unwrap()) as usize;
        if btype == 6 {
            let cap = u32::from_le_bytes(raw[o + 20..o + 24].try_into().unwrap()) as usize;
            let p = &raw[o + 28..o + 28 + cap];
            // 17 bytes of sniffer headers, access address, coding indicator.
            let (pdu, crc) = p[22..].split_at(p.len() - 22 - 3);
            let flag = p[8] & 1 == 1;
            assert_eq!(adv_crc_ok(pdu, crc), flag, "packet {n}");
            n += 1;
            bad += !flag as u32;
        }
        o += len;
    }
    assert_eq!((n, bad), (274, 30));
}

fn check_synthetic(name: &str, transport: Transport, origin: Origin, missed: Option<u64>) {
    let all: Value = serde_json::from_str(&std::fs::read_to_string(data("synthetic.expected.json")).unwrap()).unwrap();
    let exp = &all[name];
    let want = exp["frames"].as_array().unwrap();
    let (frames, stats, _) = decode(name);
    assert_eq!(frames.len(), want.len(), "{name}: frame count");
    for (i, (f, e)) in frames.iter().zip(want).enumerate() {
        assert_eq!(f.sender.map(|a| hex(&a)).as_deref(), e["sender"].as_str(), "{name} #{i}");
        assert_eq!(f.counter as u64, e["counter"].as_u64().unwrap(), "{name} #{i}");
        assert_eq!(hex(&f.payload), e["payload"].as_str().unwrap(), "{name} #{i}");
        if let Some(r) = e["rssi_dbm"].as_f64() {
            assert_eq!(f.rssi_dbm.map(|x| x as f64), Some(r), "{name} #{i}");
        }
        assert_eq!(f.transport, transport, "{name} #{i}");
        assert_eq!(f.origin, origin, "{name} #{i}");
        assert!(f.sender_random);
    }
    if let Some(m) = missed {
        assert_eq!(stats.missed, m, "{name}: missed");
    }
    assert_eq!(stats.duplicates, exp["duplicates"].as_u64().unwrap(), "{name}: duplicates");
    assert_eq!(stats.crc_bad, exp["crc_bad"].as_u64().unwrap(), "{name}: bad CRC");
}

#[test]
fn bt4_legacy_sniffle_three_channels() {
    check_synthetic("bt4_legacy_sniffle.pcap", Transport::Bt4Legacy, Origin::LinkLayer, Some(0));
    let (frames, stats, cap) = decode("bt4_legacy_sniffle.pcap");
    // 24 events x 3 channels + 24 unrelated advertisements.
    assert_eq!((cap.records, stats.advertisements), (96, 96));
    assert_eq!(frames[0].channel, Some(37));
    assert_eq!(frames[0].frequency_hz(), Some(2_402_000_000));
    assert_eq!(frames[0].phy, Phy::Le1M);
    // Two drones, told apart by address.
    let mut by_sender = BTreeMap::new();
    for f in &frames {
        *by_sender.entry(f.sender.unwrap()).or_insert(0) += 1;
    }
    assert_eq!(by_sender.values().copied().collect::<Vec<_>>(), [12, 12]);
}

#[test]
fn bt4_legacy_bare_link_layer_checks_the_crc_itself() {
    // The one frame with a bad CRC shows up as one missed broadcast.
    check_synthetic("bt4_legacy_ll.pcap", Transport::Bt4Legacy, Origin::LinkLayer, Some(1));
    let (frames, _, cap) = decode("bt4_legacy_ll.pcap");
    assert_eq!(cap.crc_bad, 1);
    // Big-endian nanosecond pcap: timestamps survive.
    assert!((frames[1].time.unwrap() - frames[0].time.unwrap() - 0.11).abs() < 1e-6);
}

#[test]
fn bt4_legacy_btmon_trace() {
    check_synthetic("bt4_legacy_btmon.btsnoop", Transport::Bt4Legacy, Origin::Hci, Some(0));
    let (frames, _, cap) = decode("bt4_legacy_btmon.btsnoop");
    assert_eq!(cap.records, 48, "commands are read and ignored");
    assert!((frames[0].time.unwrap() - 1_760_000_000.0).abs() < 1e-3);
}

#[test]
fn bt4_legacy_android_snoop_log() {
    check_synthetic("bt4_legacy_android.btsnoop", Transport::Bt4Legacy, Origin::Hci, Some(0));
}

#[test]
fn bt5_long_range_host_reports_are_reassembled() {
    // These are 40 good packs of the real capture, whose counters already
    // skip the broadcasts lost on air.
    check_synthetic("bt5_lr_hci.pcap", Transport::Bt5LongRange, Origin::Hci, None);
    let (frames, _, cap) = decode("bt5_lr_hci.pcap");
    assert_eq!(cap.records, 80);
    assert!(frames.iter().all(|f| f.payload.len() == 228 && f.phy == Phy::Coded));
}

#[test]
fn bt4_legacy_old_nrf_sniffer_padding() {
    check_synthetic("bt4_legacy_nrf_v2.pcap", Transport::Bt4Legacy, Origin::LinkLayer, Some(0));
}

/// A capture cut off mid-record (a sniffer that was killed) still yields
/// everything before the cut, and garbage never panics.
#[test]
fn truncated_and_corrupt_input() {
    let raw = std::fs::read(data("odid_bt5_lr_sample.pcapng")).unwrap();
    for cut in [raw.len() - 1, raw.len() - 150, 1000, 300, 40] {
        // A cut inside the file header is an error, not a panic.
        let Ok(mut reader) = CaptureReader::new(&raw[..cut]) else { continue };
        let mut n = 0;
        while let Some(b) = reader.next_batch().unwrap() {
            n += b.len();
        }
        assert!(n <= 274);
        if cut > raw.len() - 200 {
            assert_eq!(n, 273);
        }
    }
    assert!(CaptureReader::new(&b"not a capture file"[..]).is_err());
    assert!(CaptureReader::new(&b""[..]).is_err());

    // Flip bytes all over each fixture: errors are fine, panics are not.
    for name in ["bt4_legacy_sniffle.pcap", "bt5_lr_hci.pcap", "bt4_legacy_btmon.btsnoop", "odid_bt5_lr_sample.pcapng"] {
        let raw = std::fs::read(data(name)).unwrap();
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        for _ in 0..300 {
            let mut bad = raw.clone();
            for _ in 0..8 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let i = (seed as usize) % bad.len();
                bad[i] ^= (seed >> 32) as u8;
            }
            let Ok(mut reader) = CaptureReader::new(&bad[..]) else { continue };
            let mut rx = RidBtReceiver::new();
            while let Ok(Some(batch)) = reader.next_batch() {
                for a in &batch {
                    rx.push(a);
                }
            }
        }
    }
}

/// End to end against the reference: every good pack of the real capture is
/// accepted or rejected exactly as `opendroneid-core-c` does, and yields the
/// same number of messages of each type.
#[test]
fn long_range_sample_decodes_like_the_c_library() {
    use xng_odid::OdidMessage as M;
    let expected: Vec<Value> = std::fs::read_to_string(data("odid_bt5_lr_sample.expected.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|e| e["crc_ok"] == true)
        .collect();
    let (frames, _, _) = decode("odid_bt5_lr_sample.pcapng");
    let (mut accepted, mut rejected) = (0, 0);
    for (f, e) in frames.iter().zip(&expected) {
        let c = &e["c"];
        let got = xng_odid::Frame::parse(xng_odid::Transport::BtLongRange, f.sender, Some(f.counter), &f.payload);
        // The C decoder returns the bytes consumed, or a negative error.
        if c["result"].as_i64().unwrap() <= 0 {
            assert!(got.is_err(), "counter {}: the C library rejects this pack", f.counter);
            rejected += 1;
            continue;
        }
        let msgs = got.unwrap_or_else(|e| panic!("counter {}: {e}", f.counter)).messages;
        let count = |pick: fn(&M) -> bool| msgs.iter().filter(|m| pick(m)).count() as u64;
        assert_eq!(count(|m| matches!(m, M::BasicId(_))), c["basic"].as_u64().unwrap());
        assert_eq!(count(|m| matches!(m, M::Location(_))), c["location"].as_u64().unwrap());
        assert_eq!(count(|m| matches!(m, M::Auth(_))), c["auth"].as_u64().unwrap());
        assert_eq!(count(|m| matches!(m, M::SelfId(_))), c["selfid"].as_u64().unwrap());
        assert_eq!(count(|m| matches!(m, M::System(_))), c["system"].as_u64().unwrap());
        assert_eq!(count(|m| matches!(m, M::OperatorId(_))), c["operator"].as_u64().unwrap());
        accepted += 1;
    }
    // 19 packs at the start of the capture announce zero messages.
    assert_eq!((accepted, rejected), (225, 19));
}

/// The whole path to normalized messages, as `xng decode --mode rid-bt` runs it.
#[test]
fn messages_follow_the_drone_schema() {
    use xng_types::{AppInfo, MessageBody, Mode, Provenance, StationIdentity};
    let source = Provenance { station: StationIdentity::new("TEST"), app: AppInfo::xng(), sdr: None, channel: None };
    let run = |name: &str| {
        let file = std::fs::File::open(data(name)).unwrap();
        let mut reader = CaptureReader::new(BufReader::new(file)).unwrap();
        let mut dec = xng_mode_rid_bt::RidBtDecoder::new();
        let mut out = Vec::new();
        while let Some(batch) = reader.next_batch().unwrap() {
            out.extend(batch.iter().filter_map(|a| dec.push(a, chrono::Utc::now(), &source)));
        }
        (out, dec.undecodable)
    };

    let (msgs, undecodable) = run("odid_bt5_lr_sample.pcapng");
    assert_eq!((msgs.len(), undecodable), (225, 19));
    let last = msgs.last().unwrap();
    assert_eq!(last.mode, Mode::RidBt);
    assert!(last.decode.crc_ok);
    assert_eq!(last.timestamp.format("%Y-%m-%dT%H:%M").to_string(), "2023-10-04T03:42");
    assert!(last.frequency_hz >= 2_404_000_000 && last.frequency_hz <= 2_478_000_000);
    assert_eq!(last.raw.as_ref().map(Vec::len), Some(228));
    let MessageBody::Drone { protocol, kind, details } = &last.body else { panic!("not a drone message") };
    assert_eq!((protocol.as_str(), kind.as_str()), ("open_drone_id", "pack"));
    assert_eq!(details["id"], "SSEVTFG93700070");
    assert_eq!(details["transport"], "bt_long_range");
    assert_eq!(details["sender"], "e0:7d:ea:eb:2f:1c");
    assert_eq!(details["operator"]["id"], "FIN87astrdge12kxyz8");
    assert_eq!(details["description"], "Drone ID demo");
    let link = &details["link"];
    assert_eq!(link["bearer"], "bluetooth");
    assert_eq!(link["advertising"], "extended");
    assert_eq!(link["phy"], "le_coded_s8");
    assert_eq!(link["address_type"], "public"); // TxAdd is clear in the capture
    assert_eq!(link["source"], "link_layer");
    assert!(link["channel"].as_u64().unwrap() <= 36);
    assert_eq!(last.signal.rssi_db.map(|r| r < -20.0 && r > -110.0), Some(true));

    // Bluetooth 4: one message per advertisement, so the identity arrives in
    // one frame and the position in another; the position still names its
    // aircraft.
    let (msgs, _) = run("bt4_legacy_btmon.btsnoop");
    assert_eq!(msgs.len(), 24);
    let located = msgs
        .iter()
        .filter_map(|m| match &m.body {
            MessageBody::Drone { kind, details, .. } if kind == "location" => Some(details),
            _ => None,
        })
        .next_back()
        .expect("a location message");
    assert_eq!(located["id"], "SSEVTFG93700070");
    assert_eq!(located["transport"], "bt_legacy");
    assert_eq!(located["link"]["advertising"], "legacy");
    assert_eq!(located["link"]["source"], "hci");
    assert!(located["link"].get("channel").is_none(), "a host trace has no channel");
    assert!(msgs.iter().all(|m| m.frequency_hz == 0));
}

/// Captures that live only in airframesio/xng-corpus (`iq/rid-bt/`), found
/// through `XNG_CORPUS`. Skipped when the corpus is not checked out, as in CI.
#[test]
fn xng_corpus_bt4_legacy_capture() {
    let Ok(root) = std::env::var("XNG_CORPUS") else {
        eprintln!("XNG_CORPUS not set: skipped");
        return;
    };
    let dir = format!("{root}/iq/rid-bt");
    let capture = format!("{dir}/cdc_ble_legacy_random2.pcap");
    let Ok(expected) = std::fs::read_to_string(format!("{dir}/cdc_ble_legacy_random2.expected.jsonl")) else {
        eprintln!("{dir}: capture not in the corpus: skipped");
        return;
    };
    // One line per frame, as printed by Mattbusel/remoteid's `frames`.
    let expected: Vec<Value> = expected.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let (frames, stats, cap) = decode_path(&capture);
    assert_eq!(frames.len(), expected.len());
    assert_eq!((cap.crc_bad, stats.duplicates, stats.missed), (0, 0, 0));
    let mut senders = BTreeMap::new();
    for (f, e) in frames.iter().zip(&expected) {
        let addr = format_addr(&f.sender.unwrap());
        assert_eq!(addr, e["addr"]);
        assert_eq!(f.counter as u64, e["counter"].as_u64().unwrap());
        assert_eq!(hex(&f.payload), e["payload_hex"]);
        assert_eq!(f.transport, Transport::Bt4Legacy);
        *senders.entry(addr).or_insert(0u32) += 1;
    }
    assert_eq!(senders.len(), 2);
}
