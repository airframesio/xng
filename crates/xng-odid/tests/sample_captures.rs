//! Decodes the Open Drone ID payloads of the opendroneid/wireshark-dissector
//! sample captures (Wi-Fi beacon, Wi-Fi NAN, Bluetooth 5 long range).
//!
//! The expected values below were worked out by hand from the bytes and the
//! field definitions of ASTM F3411-22a, not produced by this crate.

use chrono::{TimeZone, Utc};
use xng_odid::*;
use xng_types::{AppInfo, MessageBody, Mode, Provenance, StationIdentity};

fn unhex(h: &str) -> Vec<u8> {
    (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect()
}

fn frames() -> Vec<Frame> {
    include_str!("data/wireshark_samples.txt")
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let transport = match f[0] {
                "wifi_beacon" => Transport::WifiBeacon,
                "wifi_nan" => Transport::WifiNan,
                "bt_long_range" => Transport::BtLongRange,
                other => panic!("transport {other}"),
            };
            let sender = Some([0x02, 0, 0, 0, 0, transport as u8]);
            Frame::parse(transport, sender, f[1].parse().ok(), &unhex(f[2])).expect("sample decodes")
        })
        .collect()
}

fn close(a: Option<f32>, b: f32) -> bool {
    a.is_some_and(|a| (a - b).abs() < 1e-3)
}

#[test]
fn every_sample_frame_decodes() {
    let all = frames();
    assert_eq!(all.len(), 50);
    let of = |t: Transport| all.iter().filter(|f| f.transport == t).count();
    assert_eq!((of(Transport::WifiBeacon), of(Transport::WifiNan), of(Transport::BtLongRange)), (21, 21, 8));
    // Every beacon carries the full five-message set.
    for f in all.iter().filter(|f| f.transport == Transport::WifiBeacon) {
        let types: Vec<_> = f.messages.iter().map(OdidMessage::type_name).collect();
        assert_eq!(types, ["basic_id", "location", "self_id", "system", "operator_id"]);
    }
}

#[test]
fn wifi_beacon_pack_fields() {
    let f = &frames()[0];
    assert_eq!(f.counter, Some(208));

    let OdidMessage::BasicId(b) = &f.messages[0] else { panic!() };
    // This transmitter leaves the ID type at "none" but sends an ID.
    assert_eq!((b.version, b.id_type, b.ua_type), (0, IdType::None, UaType::None));
    assert_eq!(b.id, "MFG1A0123456789");

    // 10 00 5c 52 7e | bc ba 25 1b | a8 8c b4 b6 | 00 00 | aa 09 | 98 08 | 39 41 | 00 00 | 0a 00
    let OdidMessage::Location(l) = &f.messages[1] else { panic!() };
    assert_eq!((l.status, l.height_ref), (Status::Undeclared, HeightRef::OverTakeoff));
    assert!(close(l.track_deg, 92.0)); // 0x5c, east/west bit clear
    assert!(close(l.speed_mps, 20.5)); // 0x52 = 82 x 0.25
    assert_eq!(l.vspeed_mps, None); // 0x7e = 126 x 0.5 = 63: unknown
    assert!((l.lat.unwrap() - 45.5457468).abs() < 1e-9); // 0x1b25babc x 1e-7
    assert!((l.lon.unwrap() - -122.9681496).abs() < 1e-9); // 0xb6b48ca8 as i32 x 1e-7
    assert_eq!(l.alt_baro_m, None); // raw 0: unknown
    assert!(close(l.alt_geo_m, 237.0)); // 0x09aa = 2474 x 0.5 - 1000
    assert!(close(l.height_m, 100.0)); // 0x0898 = 2200 x 0.5 - 1000
    assert_eq!((l.h_acc, l.v_acc, l.baro_acc, l.speed_acc), (9, 3, 4, 1));
    assert!(close(l.h_acc_m, 30.0) && close(l.v_acc_m, 25.0) && close(l.baro_acc_m, 10.0) && close(l.speed_acc_mps, 10.0));
    assert!(close(l.timestamp_s, 0.0) && close(l.timestamp_acc_s, 1.0));

    let OdidMessage::SelfId(s) = &f.messages[2] else { panic!() };
    assert_eq!((s.desc_type, s.text.as_str()), (DescType::Text, "Recreational"));

    // 40 04 | a4 85 25 1b | 6e db b3 b6 | 01 00 | 32 | 00 00 | 00 00 | 15 | 00 00 | 00 00 00 00 | 00
    let OdidMessage::System(y) = &f.messages[3] else { panic!() };
    assert_eq!(y.operator_location_type, OperatorLocationType::Takeoff);
    assert_eq!(y.classification_type, ClassificationType::Eu); // 0x04 = type 1 in bits 2..4
    assert!((y.operator_lat.unwrap() - 45.5443876).abs() < 1e-9); // 0x1b2585a4
    assert!((y.operator_lon.unwrap() - -122.9726866).abs() < 1e-9); // 0xb6b3db6e
    assert_eq!((y.area_count, y.area_radius_m), (1, 500)); // 0x32 = 50 x 10 m
    assert_eq!((y.area_ceiling_m, y.area_floor_m), (None, None));
    assert_eq!((y.category_eu, y.class_eu), (CategoryEu::Open, ClassEu::Class4)); // 0x15
    assert_eq!(y.operator_alt_geo_m, None);
    assert_eq!(y.timestamp, None);

    let OdidMessage::OperatorId(o) = &f.messages[4] else { panic!() };
    assert_eq!((o.id_type, o.id.as_str()), (OperatorIdType::OperatorId, "GBR-OP-123ABCD"));
}

#[test]
fn bluetooth_long_range_pack_fields() {
    let all = frames();
    let f = all.iter().find(|f| f.transport == Transport::BtLongRange && f.messages.len() == 5).unwrap();
    let OdidMessage::BasicId(b) = &f.messages[0] else { panic!() };
    assert_eq!((b.id_type, b.ua_type), (IdType::SerialNumber, UaType::HelicopterOrMultirotor));
    assert_eq!(b.id, "SSEVTFG93700070");
    // Not a CTA-2063-A serial: the length character 'T' is not a hex digit.
    assert_eq!(b.manufacturer_code, None);

    // 10 23 b5 ff 7e | 00.. | 00.. | 62 07 | 00 00 | cf 07 | 00 50 | 00 00 | 01 00
    let OdidMessage::Location(l) = &f.messages[1] else { panic!() };
    assert_eq!(l.status, Status::Airborne);
    assert_eq!(l.track_deg, None); // 0xb5 = 181, + 180 = 361: unknown
    assert_eq!(l.speed_mps, None); // 0xff with the multiplier bit: 255 m/s, unknown
    assert_eq!(l.vspeed_mps, None);
    assert_eq!((l.lat, l.lon), (None, None)); // 0, 0: no position
    assert!(close(l.alt_baro_m, -55.0)); // 0x0762 = 1890 x 0.5 - 1000
    assert_eq!(l.alt_geo_m, None);
    assert!(close(l.height_m, -0.5) || close(l.height_m, 0.0)); // 0x07cf or 0x07d0
    assert_eq!((l.h_acc, l.v_acc, l.baro_acc, l.speed_acc), (0, 0, 5, 0));
    assert!(close(l.timestamp_acc_s, 0.1));

    let OdidMessage::System(y) = &f.messages[3] else { panic!() };
    assert_eq!((y.operator_lat, y.operator_lon), (None, None));
    assert_eq!(y.classification_type, ClassificationType::Eu);
    assert_eq!((y.category_eu, y.class_eu), (CategoryEu::Open, ClassEu::Class0)); // 0x11

    let OdidMessage::OperatorId(o) = &f.messages[4] else { panic!() };
    assert_eq!(o.id, "FIN87astrdge12kxyz8");
}

/// The NAN capture sends one message per frame: the tracker must put the
/// aircraft back together, and each normalized message must carry the
/// identity even when its frame held only a position.
#[test]
fn tracker_reassembles_single_message_frames() {
    let mut tracker = Tracker::default();
    let t0 = Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 1).unwrap();
    let prov = Provenance {
        station: StationIdentity::new("T"),
        app: AppInfo::xng(),
        sdr: None,
        channel: None,
    };
    let mut last = None;
    for (i, f) in frames().iter().filter(|f| f.transport == Transport::WifiNan).enumerate() {
        let now = t0 + chrono::Duration::milliseconds(250 * i as i64);
        let state = tracker.update(f, now);
        last = Some(to_message(Mode::Extern, f, &state, now, 2_437_000_000, Some(-61.0), None, prov.clone()));
    }
    assert_eq!(tracker.len(), 1);
    let state = tracker.drones().next().unwrap();
    assert_eq!(state.frames, 21);
    assert!(state.location.is_some() && state.system.is_some() && state.self_id.is_some());
    assert_eq!(state.operator_id.as_ref().unwrap().id, "GBR-OP-123ABCD");
    // No Basic ID in this capture: the sender address is the track key.
    assert_eq!(state.uas_id(), None);

    let m = last.unwrap();
    assert_eq!(m.frequency_hz, 2_437_000_000);
    assert_eq!(m.signal.rssi_db, Some(-61.0));
    let MessageBody::Drone { protocol, kind, details } = &m.body else { panic!() };
    assert_eq!((protocol.as_str(), kind.as_str()), ("open_drone_id", "location"));
    assert_eq!(details["id"], "02:00:00:00:00:02");
    assert_eq!(details["transport"], "wifi_nan");
    assert_eq!(details["counter"], 56);
    assert_eq!(details["description"], "Recreational");
    assert_eq!(details["operator"]["id"], "GBR-OP-123ABCD");
    assert!((details["operator"]["lat"].as_f64().unwrap() - 45.5443876).abs() < 1e-9);
    // 10 00 79 52 7e a6 99 25 1b 55 ed b3 b6 ...
    assert!((details["lat"].as_f64().unwrap() - 45.5448998).abs() < 1e-9); // 0x1b2599a6
    assert!((details["lon"].as_f64().unwrap() - -122.9722283).abs() < 1e-9); // 0xb6b3ed55
    assert_eq!(details["track_deg"], 121.0);
    assert_eq!(details["speed_mps"], 20.5);
    assert_eq!(details["alt_geo_m"], 237.0);
    // Fix time 0.0 s past the hour, received at 12:00:06: this hour.
    assert_eq!(details["fix_time"], "2026-12-08T12:00:00.000Z");
    // The frame held only a Location message.
    assert!(details["odid"]["location"].is_object());
    assert!(details["odid"].get("system").is_none());
}
