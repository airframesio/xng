//! Aggregation rules that the sample captures do not exercise.

use chrono::{Duration, TimeZone, Utc};
use xng_odid::*;

fn msg(header: u8, f: impl FnOnce(&mut [u8; 25])) -> [u8; 25] {
    let mut b = [0u8; 25];
    b[0] = header;
    f(&mut b);
    b
}

fn basic(id_type: u8, id: &[u8]) -> [u8; 25] {
    msg(0x02, |b| {
        b[1] = id_type << 4 | 2;
        b[2..2 + id.len()].copy_from_slice(id);
    })
}

fn frame(sender: u8, messages: &[[u8; 25]]) -> Frame {
    Frame {
        transport: Transport::BtLegacy,
        sender: Some([0xAA, 0, 0, 0, 0, sender]),
        counter: None,
        messages: messages.iter().map(|m| parse_message(m).unwrap()).collect(),
    }
}

#[test]
fn id_preference_and_formats() {
    let mut t = Tracker::default();
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let uuid: Vec<u8> = (1..=16).collect();
    let s = t.update(&frame(1, &[basic(3, &uuid)]), now);
    assert_eq!(s.uas_id(), Some("01020304-0506-0708-090a-0b0c0d0e0f10"));
    // DRIP session ID: type byte 1, then the entity tag.
    let s = t.update(&frame(1, &[basic(4, &[1, 0x20, 0x01, 0x00, 0x3f])]), now);
    assert_eq!(s.basic_ids[1].session_id_type, Some(1));
    assert_eq!(s.basic_ids[1].id, "012001003f");
    assert_eq!(s.uas_id(), Some("01020304-0506-0708-090a-0b0c0d0e0f10"));
    // A serial number outranks both, whenever it arrives.
    let s = t.update(&frame(1, &[basic(1, b"1581F5FKD229N00C0123")]), now);
    assert_eq!(s.uas_id(), Some("1581F5FKD229N00C0123"));
    assert_eq!(s.serial(), Some("1581F5FKD229N00C0123"));
    assert_eq!(s.basic_ids[2].manufacturer_code.as_deref(), Some("1581"));
    assert_eq!(s.ua_type(), Some(UaType::HelicopterOrMultirotor));
    assert_eq!(s.basic_ids.len(), 3);
    // Same ID type again replaces, it does not add.
    let s = t.update(&frame(1, &[basic(1, b"1581F5FKD229N00C0999")]), now);
    assert_eq!((s.basic_ids.len(), s.serial()), (3, Some("1581F5FKD229N00C0999")));
}

#[test]
fn senders_are_separate_and_expire() {
    let mut t = Tracker::new(Duration::seconds(60));
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    t.update(&frame(1, &[basic(1, b"AAAA1A")]), now);
    t.update(&frame(2, &[basic(1, b"BBBB1B")]), now + Duration::seconds(50));
    assert_eq!(t.len(), 2);
    t.update(&frame(2, &[basic(1, b"BBBB1B")]), now + Duration::seconds(70));
    assert_eq!(t.len(), 1);
    assert_eq!(t.drones().next().unwrap().frames, 2);
}

fn auth_page(page: u8, last: u8, length: u8, ts: u32, fill: u8) -> [u8; 25] {
    msg(0x22, |b| {
        b[1] = 0x10 | page; // UAS ID signature
        if page == 0 {
            b[2] = last;
            b[3] = length;
            b[4..8].copy_from_slice(&ts.to_le_bytes());
            b[8..25].fill(fill);
        } else {
            b[2..25].fill(fill);
        }
    })
}

#[test]
fn auth_pages_reassemble_in_any_order() {
    let mut t = Tracker::default();
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    // 3 pages, 50 bytes: 17 + 23 + 10 of the last page.
    let s = t.update(&frame(1, &[auth_page(2, 0, 0, 0, 0xC2)]), now);
    assert_eq!(s.auth(), None, "nothing known before page 0");
    let s = t.update(&frame(1, &[auth_page(0, 2, 50, 86_400, 0xC0)]), now);
    let a = s.auth().unwrap();
    assert_eq!((a.complete, a.pages_received, a.pages_expected), (false, 2, 3));
    assert!(a.data.is_empty());
    let s = t.update(&frame(1, &[auth_page(1, 0, 0, 0, 0xC1)]), now);
    let a = s.auth().unwrap();
    assert!(a.complete);
    assert_eq!(a.auth_type, AuthType::UasIdSignature);
    assert_eq!(a.time.as_deref(), Some("2019-01-02T00:00:00Z"));
    assert_eq!(a.data.len(), 50);
    assert_eq!((&a.data[..17], &a.data[17..40], &a.data[40..]), (&[0xC0; 17][..], &[0xC1; 23][..], &[0xC2; 10][..]));

    // A new signature (different page 0) must not reuse the old pages.
    let s = t.update(&frame(1, &[auth_page(0, 2, 50, 86_460, 0xD0)]), now);
    let a = s.auth().unwrap();
    assert_eq!((a.complete, a.pages_received), (false, 1));
    t.update(&frame(1, &[auth_page(1, 0, 0, 0, 0xD1)]), now);
    assert!(t.update(&frame(1, &[auth_page(2, 0, 0, 0, 0xD2)]), now).auth().unwrap().complete);

    // The next signature's continuation page arriving before its page 0
    // must not be spliced into the finished one, nor lost when page 0 comes.
    let s = t.update(&frame(1, &[auth_page(1, 0, 0, 0, 0xE1)]), now);
    assert_eq!(s.auth(), None, "old page 0 is not paired with the new page 1");
    t.update(&frame(1, &[auth_page(2, 0, 0, 0, 0xE2)]), now);
    let a = t.update(&frame(1, &[auth_page(0, 2, 50, 86_520, 0xE0)]), now).auth().unwrap();
    assert!(a.complete);
    assert_eq!((a.data[0], a.data[17], a.data[40]), (0xE0, 0xE1, 0xE2));
}

#[test]
fn fix_time_resolves_the_hour_around_rollover() {
    let loc = |tenths: u16| {
        let b = msg(0x12, |b| b[21..23].copy_from_slice(&tenths.to_le_bytes()));
        match parse_message(&b).unwrap() {
            OdidMessage::Location(l) => l,
            _ => unreachable!(),
        }
    };
    let rx = Utc.with_ymd_and_hms(2026, 3, 1, 10, 0, 0).unwrap() + Duration::milliseconds(400);
    // Fix at 59:59.9, heard 0.5 s later, just after the hour turned.
    assert_eq!(loc(35_999).fix_time(rx).unwrap().to_rfc3339(), "2026-03-01T09:59:59.900+00:00");
    // Fix at 00:00.2 of the current hour.
    assert_eq!(loc(2).fix_time(rx).unwrap().to_rfc3339(), "2026-03-01T10:00:00.200+00:00");
    // A transmitter clock slightly ahead of ours is still this hour.
    assert_eq!(loc(30).fix_time(rx).unwrap().to_rfc3339(), "2026-03-01T10:00:03+00:00");
    // ... including when its fix falls just past an hour we have not reached.
    let before = Utc.with_ymd_and_hms(2026, 3, 1, 11, 59, 59).unwrap();
    assert_eq!(loc(0).fix_time(before).unwrap().to_rfc3339(), "2026-03-01T12:00:00+00:00");
    assert_eq!(loc(35_990).fix_time(before).unwrap().to_rfc3339(), "2026-03-01T11:59:59+00:00");
    // Half an hour "ahead" can only be the previous hour.
    assert_eq!(loc(18_000).fix_time(rx).unwrap().to_rfc3339(), "2026-03-01T09:30:00+00:00");
    assert_eq!(loc(0xFFFF).fix_time(rx), None);
    assert_eq!(loc(36_001).fix_time(rx), None);
}

fn location(lat: f64, lon: f64) -> [u8; 25] {
    msg(0x12, |b| {
        b[1] = 0x20;
        b[5..9].copy_from_slice(&((lat * 1e7).round() as i32).to_le_bytes());
        b[9..13].copy_from_slice(&((lon * 1e7).round() as i32).to_le_bytes());
    })
}

fn system_at(lat: f64, lon: f64) -> [u8; 25] {
    msg(0x42, |b| {
        b[2..6].copy_from_slice(&((lat * 1e7).round() as i32).to_le_bytes());
        b[6..10].copy_from_slice(&((lon * 1e7).round() as i32).to_le_bytes());
    })
}

#[test]
fn unidentified_frames_are_not_aggregated() {
    let mut t = Tracker::default();
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let anon = |m: [u8; 25]| Frame { sender: None, ..frame(0, &[m]) };
    // An emergency Self-ID with no sender and no ID ...
    let s = t.update(&anon(msg(0x32, |b| b[1] = 1)), now);
    assert!(s.self_id.is_some());
    // ... must not attach itself to someone else's position.
    let s = t.update(&anon(location(45.0, 7.0)), now);
    assert!(s.self_id.is_none() && s.location.is_some());
    assert_eq!((t.len(), s.frames), (0, 1));
    // A sender-less frame that carries an ID is still tracked, by that ID.
    let pack = Frame { sender: None, ..frame(0, &[basic(1, b"AAAA1A"), location(45.0, 7.0)]) };
    t.update(&pack, now);
    assert_eq!(t.update(&pack, now).frames, 2);
}

#[test]
fn flags_impossible_position_jumps_only() {
    let mut t = Tracker::default();
    let t0 = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let at = |s: i64| t0 + Duration::seconds(s);
    // 0.001 degree of latitude is about 111 m: 111 m/s over one second is
    // fast but encodable, so it is not a jump.
    t.update(&frame(1, &[location(45.0, 7.0)]), at(0));
    let s = t.update(&frame(1, &[location(45.001, 7.0)]), at(1));
    assert!(s.anomalies.is_empty());
    // A position-less message in between must not reset the comparison.
    t.update(&frame(1, &[location(0.0, 0.0)]), at(2));
    // 0.1 degree (about 11 km) two seconds after the last fix: impossible.
    let s = t.update(&frame(1, &[location(45.101, 7.0)]), at(3));
    assert_eq!(s.anomalies, [Anomaly::PositionJump]);
    // The flag stays, and is not duplicated.
    t.update(&frame(1, &[location(45.0, 7.0)]), at(4));
    let s = t.update(&frame(1, &[location(45.0, 7.0)]), at(5));
    assert_eq!(s.anomalies, [Anomaly::PositionJump]);
    // The same 11 km over two minutes is ordinary flight.
    let mut t = Tracker::default();
    t.update(&frame(2, &[location(45.0, 7.0)]), at(0));
    let s = t.update(&frame(2, &[location(45.1, 7.0)]), at(120));
    assert!(s.anomalies.is_empty());
}

#[test]
fn flags_an_operator_implausibly_far_away() {
    let mut t = Tracker::default();
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    // Operator 2 km away: fine. In either message order.
    let s = t.update(&frame(1, &[system_at(45.018, 7.0), location(45.0, 7.0)]), now);
    assert!(s.anomalies.is_empty());
    // Operator one degree of latitude (111 km) away.
    let s = t.update(&frame(2, &[location(45.0, 7.0)]), now);
    assert!(s.anomalies.is_empty());
    let s = t.update(&frame(2, &[system_at(46.0, 7.0)]), now);
    assert_eq!(s.anomalies, [Anomaly::OperatorFar]);
}

#[test]
fn flags_frames_the_reference_decoder_would_reject() {
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let operator = msg(0x52, |b| b[2..5].copy_from_slice(b"OP1"));
    // One of each: fine. Two Basic IDs are allowed too.
    let mut t = Tracker::default();
    let s = t.update(&frame(1, &[basic(1, b"AAAA1A"), basic(2, b"REG"), operator, auth_page(0, 2, 50, 1, 0)]), now);
    assert!(s.anomalies.is_empty());
    // Two Operator IDs in one frame.
    let s = t.update(&frame(2, &[operator, operator]), now);
    assert_eq!(s.anomalies, [Anomaly::MalformedFrame]);
    // Page 0 claiming 66 pages, and one claiming more bytes than its pages hold.
    let s = t.update(&frame(3, &[auth_page(0, 0x41, 10, 1, 0)]), now);
    assert_eq!(s.anomalies, [Anomaly::MalformedFrame]);
    let s = t.update(&frame(4, &[auth_page(0, 1, 41, 1, 0)]), now);
    assert_eq!(s.anomalies, [Anomaly::MalformedFrame]);
    assert!(s.auth().is_some(), "still decoded and exposed");
    // Both of its pages hold 40 bytes, one short of the 41 it declares.
    let s = t.update(&frame(4, &[auth_page(1, 0, 0, 0, 1)]), now);
    let a = s.auth().unwrap();
    assert_eq!((a.pages_received, a.pages_expected, a.complete), (2, 2, false));
    assert!(a.data.is_empty());
}
