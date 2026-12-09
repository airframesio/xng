//! Frames decoded off the air from the public RUB-SysSec/DroneSecurity
//! sample captures (see PROVENANCE.md), kept here as byte vectors so the
//! record layout is pinned without needing the recordings.

use xng_mode_droneid::frame::{deframe, parse_record, Record, Transport};

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn record(hex: &str) -> Record {
    let mut block = unhex(hex);
    block.resize(173, 0);
    let framed = deframe(&block).expect("frame CRC");
    parse_record(&framed[1..framed.len() - 2]).expect("record")
}

/// Mavic Air 2 in flight, sequence 589.
const MAVIC_AIR_2: &str = "5810024d02f71f31574e4248333930303230314e310000915a13008b0289008d002500020000001c0033cc129ef84b80010000750289007d5a1300a95a13007e0289003a133131343336333535333231373135333433333600d49d";
/// The same flight, three bursts (1.8 s) later.
const MAVIC_AIR_2_LATER: &str = "5810025002f71f31574e4248333930303230314e310000915a13008b0289008d002d00000000001d004acc129ef84b80010000750289007d5a1300a95a13007e0289003a133131343336333535333231373135333433333600d762";
/// Mini 2 on the ground with no GPS fix and a researcher-set serial.
const MINI_2: &str = "5810021203131f5379735365635761734865726520000000000000000000000000000000000000000067255429bad57f0100001e038900195a130000000000000000003f00000000000000000000000000000000000000000057f5";
/// Mavic Air 2 flight purpose record as OcuSync sends it.
const MAVIC_AIR_2_PURPOSE: &str = "8d1131574e4248333930303230314e310000ccaa0200000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000ee7c";

#[test]
fn mavic_air_2_in_flight() {
    let Record::FlightInfo(f) = record(MAVIC_AIR_2) else {
        panic!("not flight info")
    };
    assert_eq!(f.version, 2);
    assert_eq!(f.sequence, 589);
    assert_eq!(f.serial, "1WNBH3900201N1");
    assert_eq!(f.product_type, 58);
    assert_eq!(f.uuid, "1143635532171534336");
    assert!(f.state.in_air() && f.state.motors_on() && f.state.gps_valid() && f.state.home_set());
    // Drone, pilot and home are within a few tens of metres of each other
    // on the Ruhr-Universität Bochum campus: the coordinate order of all
    // three pairs is right.
    let (p, a, h) = (f.position.unwrap(), f.pilot.unwrap(), f.home.unwrap());
    for q in [p, a, h] {
        assert!((q.lat - 51.4463).abs() < 0.0005, "lat {}", q.lat);
        assert!((q.lon - 7.2672).abs() < 0.0005, "lon {}", q.lon);
    }
    // 141 m is the site's elevation above sea level.
    assert_eq!(f.altitude_m(), Some(141.0));
    assert_eq!(f.height_m(), Some(3.7));
    assert_eq!(f.app_time_ms, Some(1_650_542_026_258));

    let j = f.to_json(Transport::OcuSync);
    assert_eq!(j["id"], "1WNBH3900201N1");
    assert_eq!(j["description"], "DJI Mavic Air 2");
    assert_eq!(j["status"], "airborne");
    assert_eq!(j["alt_baro_m"], 141.0);
    assert_eq!(j["height_m"], 3.7);
    assert_eq!(j["vspeed_mps"], 0.28);
    assert_eq!(j["heading_deg"], 227.4);
}

/// The height field is decimetres and the altitude field metres: over
/// 1.8 s the height rises 0.8 m at a reported 0.28 m/s climb while the
/// altitude does not move.
#[test]
fn height_and_altitude_units() {
    let Record::FlightInfo(a) = record(MAVIC_AIR_2) else {
        panic!()
    };
    let Record::FlightInfo(b) = record(MAVIC_AIR_2_LATER) else {
        panic!()
    };
    assert_eq!(b.sequence - a.sequence, 3);
    assert_eq!(a.altitude_raw, b.altitude_raw);
    let climbed = b.height_m().unwrap() - a.height_m().unwrap();
    assert!((climbed - 0.8).abs() < 1e-9, "climbed {climbed}");
    assert!(a.v_up > 0 && b.v_up > 0);
}

#[test]
fn mini_2_without_gps() {
    let Record::FlightInfo(f) = record(MINI_2) else {
        panic!("not flight info")
    };
    assert_eq!(f.serial, "SysSecWasHere");
    assert_eq!(f.product_type, 63);
    assert_eq!(f.position, None);
    assert_eq!(f.home, None);
    assert!(!f.state.gps_valid() && !f.state.in_air() && f.state.motors_on());
    // The pilot's phone still reports where it is.
    let a = f.pilot.unwrap();
    assert!((a.lat - 51.4472).abs() < 0.0005 && (a.lon - 7.2665).abs() < 0.0005);
    let j = f.to_json(Transport::OcuSync);
    assert!(j.get("lat").is_none());
    assert_eq!(j["operator"]["lat"], 51.447198);
    assert_eq!(j["status"], "motors_on");
}

#[test]
fn ocusync_flight_purpose() {
    let Record::FlightPurpose(p) = record(MAVIC_AIR_2_PURPOSE) else {
        panic!("not flight purpose")
    };
    assert_eq!(p.serial, "1WNBH3900201N1");
    // The bytes after the serial are not text on this airframe.
    assert_eq!(p.drone_id, "");
    assert_eq!(p.purpose, "");
    let j = p.to_json(Transport::OcuSync);
    assert_eq!(j["id"], "1WNBH3900201N1");
    assert!(j.get("drone_name").is_none());
}

/// A beacon as a Wi-Fi-link DJI drone sends it, through the frame-level
/// decoder: one message per new record, repeats dropped.
#[test]
fn wifi_decoder_reports_each_record_once() {
    use xng_mode_droneid::frame::FlightInfoBuilder;
    use xng_mode_droneid::WifiDroneIdDecoder;
    use xng_types::{AppInfo, MessageBody, Mode, Provenance, StationIdentity};

    let beacon = |seq: u16| {
        let mut b = FlightInfoBuilder::default();
        b.info.sequence = seq;
        b.info.version = 1;
        b.info.product_type = 21;
        let mut f = vec![0x80, 0x00, 0x00, 0x00];
        f.extend([0xff; 6]);
        f.extend([0x60, 0x60, 0x1f, 0xaa, 0xbb, 0xcc]);
        f.extend([0x60, 0x60, 0x1f, 0xaa, 0xbb, 0xcc]);
        f.extend([0u8; 2 + 12]);
        let mut body = vec![0x26, 0x37, 0x12, 0x58, 0x62, 0x13];
        body.extend(b.typed_bytes());
        f.extend([221, body.len() as u8]);
        f.extend(body);
        f
    };
    let source = Provenance {
        station: StationIdentity::new("XX-TEST"),
        app: AppInfo::xng(),
        sdr: None,
        channel: None,
    };
    let mut dec = WifiDroneIdDecoder::new();
    let now = chrono::Utc::now();
    let mut msgs = Vec::new();
    for seq in [5, 5, 5, 6, 6] {
        msgs.extend(dec.handle_frame(&beacon(seq), now, Some(2_437_000_000), Some(-61.0), &source));
    }
    assert_eq!(msgs.len(), 2);
    assert_eq!(dec.stats().elements, 5);
    assert_eq!(dec.stats().repeats, 3);
    assert_eq!(dec.drones(), 1);
    let m = &msgs[0];
    assert_eq!(m.mode, Mode::DjiDroneid);
    assert_eq!(m.frequency_hz, 2_437_000_000);
    assert_eq!(m.signal.rssi_db, Some(-61.0));
    let MessageBody::Drone { protocol, kind, details } = &m.body else { panic!("not a drone body") };
    assert_eq!(protocol, "dji_droneid");
    assert_eq!(kind, "flight_info");
    assert_eq!(details["transport"], "wifi");
    assert_eq!(details["sender"], "60:60:1f:aa:bb:cc");
    assert_eq!(details["model"], "Spark");
    assert_eq!(details["sequence"], 5);
}
