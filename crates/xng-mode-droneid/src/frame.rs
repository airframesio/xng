//! DroneID message layouts: the flight telemetry record (versions 1 and
//! 2) and the flight purpose ("license") record, as carried in OcuSync
//! bursts and in the legacy Wi-Fi beacon element.

use serde_json::{json, Map, Value};

/// Message type of a flight telemetry record.
pub const TYPE_FLIGHT_INFO: u8 = 0x10;
/// Message type of a flight purpose record.
pub const TYPE_FLIGHT_PURPOSE: u8 = 0x11;

/// Coordinates are radians × 1e7; this many counts per degree.
const COUNTS_PER_DEGREE: f64 = 1.0e7 * std::f64::consts::PI / 180.0;
/// Height above takeoff is sent in decimetres; altitude in whole metres.
/// (Some references read both as feet. Off-air Mavic Air 2 frames settle
/// it: the altitude field holds the takeoff site's elevation in metres
/// and stays put while the height field climbs at the reported rate.)
const HEIGHT_COUNTS_PER_METRE: f64 = 10.0;

/// Which radio link carried a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    OcuSync,
    Wifi,
}

impl Transport {
    pub fn as_str(self) -> &'static str {
        match self {
            Transport::OcuSync => "ocusync",
            Transport::Wifi => "wifi",
        }
    }
}

/// The status word of a telemetry record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateInfo(pub u16);

impl StateInfo {
    pub fn serial_valid(self) -> bool {
        self.0 & 0x0001 != 0
    }
    /// The pilot switched identification broadcasts to private.
    pub fn private_mode(self) -> bool {
        self.0 & 0x0002 == 0
    }
    pub fn home_set(self) -> bool {
        self.0 & 0x0004 != 0
    }
    pub fn uuid_set(self) -> bool {
        self.0 & 0x0008 != 0
    }
    pub fn motors_on(self) -> bool {
        self.0 & 0x0010 != 0
    }
    pub fn in_air(self) -> bool {
        self.0 & 0x0020 != 0
    }
    pub fn gps_valid(self) -> bool {
        self.0 & 0x0040 != 0
    }
    pub fn altitude_valid(self) -> bool {
        self.0 & 0x0080 != 0
    }
    pub fn height_valid(self) -> bool {
        self.0 & 0x0100 != 0
    }
    pub fn horizontal_velocity_valid(self) -> bool {
        self.0 & 0x0200 != 0
    }
    pub fn vertical_velocity_valid(self) -> bool {
        self.0 & 0x0400 != 0
    }
    pub fn attitude_valid(self) -> bool {
        self.0 & 0x0800 != 0
    }

    /// A one-word flight status for display.
    pub fn status(self) -> &'static str {
        if self.in_air() {
            "airborne"
        } else if self.motors_on() {
            "motors_on"
        } else {
            "ground"
        }
    }
}

/// A latitude/longitude pair in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LatLon {
    pub lat: f64,
    pub lon: f64,
}

fn latlon(raw_lat: i32, raw_lon: i32) -> Option<LatLon> {
    if raw_lat == 0 && raw_lon == 0 {
        return None;
    }
    let lat = raw_lat as f64 / COUNTS_PER_DEGREE;
    let lon = raw_lon as f64 / COUNTS_PER_DEGREE;
    (lat.abs() <= 90.0 && lon.abs() <= 180.0).then_some(LatLon { lat, lon })
}

/// A flight telemetry record.
#[derive(Debug, Clone, PartialEq)]
pub struct FlightInfo {
    pub version: u8,
    pub sequence: u16,
    pub state: StateInfo,
    pub serial: String,
    /// Drone position; `None` when the record carries zeros.
    pub position: Option<LatLon>,
    /// Altitude field as sent.
    pub altitude_raw: i16,
    /// Height-above-takeoff field as sent.
    pub height_raw: i16,
    /// Velocity north / east / up, cm/s.
    pub v_north: i16,
    pub v_east: i16,
    pub v_up: i16,
    /// Attitude in hundredths of a degree; pitch and roll exist in version 1 only.
    pub pitch_raw: Option<i16>,
    pub roll_raw: Option<i16>,
    pub yaw_raw: i16,
    /// Pilot app clock, ms since the Unix epoch (version 2).
    pub app_time_ms: Option<u64>,
    /// Pilot (app) position (version 2).
    pub pilot: Option<LatLon>,
    pub home: Option<LatLon>,
    pub product_type: u8,
    pub uuid: String,
}

/// A flight purpose record: what the pilot entered about the flight.
#[derive(Debug, Clone, PartialEq)]
pub struct FlightPurpose {
    pub serial: String,
    pub drone_id: String,
    pub purpose: String,
}

/// A decoded DroneID record.
#[derive(Debug, Clone, PartialEq)]
pub enum Record {
    FlightInfo(FlightInfo),
    FlightPurpose(FlightPurpose),
    /// A type or version this decoder has no layout for.
    Unknown {
        msg_type: u8,
        version: u8,
    },
}

/// Why a transport block did not yield a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    TooShort,
    BadLength(u8),
    BadCrc { got: u16, want: u16 },
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::TooShort => write!(f, "frame too short"),
            FrameError::BadLength(l) => write!(f, "bad frame length {l}"),
            FrameError::BadCrc { got, want } => {
                write!(f, "frame CRC {got:04x}, expected {want:04x}")
            }
        }
    }
}

impl std::error::Error for FrameError {}

/// The frame check: reflected CRC-16/CCITT (polynomial 0x8408) seeded
/// with 0x3692.
pub fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0x3692;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x8408
            } else {
                crc >> 1
            };
        }
    }
    crc
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    /// Missing bytes read as zero, so a truncated record still yields its
    /// leading fields.
    fn take(&mut self, n: usize) -> Vec<u8> {
        let mut out = vec![0u8; n];
        let end = (self.pos + n).min(self.data.len());
        if self.pos < end {
            out[..end - self.pos].copy_from_slice(&self.data[self.pos..end]);
        }
        self.pos += n;
        out
    }
    fn rest(&mut self) -> &'a [u8] {
        let r = &self.data[self.pos.min(self.data.len())..];
        self.pos = self.data.len();
        r
    }
    fn u8(&mut self) -> u8 {
        self.take(1)[0]
    }
    fn u16(&mut self) -> u16 {
        let b = self.take(2);
        u16::from_le_bytes([b[0], b[1]])
    }
    fn i16(&mut self) -> i16 {
        self.u16() as i16
    }
    fn i32(&mut self) -> i32 {
        let b = self.take(4);
        i32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }
    fn u64(&mut self) -> u64 {
        let b = self.take(8);
        u64::from_le_bytes(b.try_into().unwrap())
    }
}

/// Printable text up to the first NUL.
fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    bytes[..end]
        .iter()
        .map(|&b| {
            if (0x20..0x7f).contains(&b) {
                b as char
            } else {
                '?'
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Parse the body of a telemetry record, starting at its version byte.
pub fn parse_flight_info(body: &[u8]) -> Option<FlightInfo> {
    // Up to and including the drone position.
    if body.len() < 29 {
        return None;
    }
    let mut r = Reader::new(body);
    let version = r.u8();
    if version != 1 && version != 2 {
        return None;
    }
    let sequence = r.u16();
    let state = StateInfo(r.u16());
    let serial = text(&r.take(16));
    let raw_lon = r.i32();
    let raw_lat = r.i32();
    let altitude_raw = r.i16();
    let height_raw = r.i16();
    let v_north = r.i16();
    let v_east = r.i16();
    let v_up = r.i16();
    let (pitch_raw, roll_raw) = if version == 1 {
        (Some(r.i16()), Some(r.i16()))
    } else {
        (None, None)
    };
    let yaw_raw = r.i16();
    let (app_time_ms, pilot) = if version == 2 {
        let t = r.u64();
        let lat = r.i32();
        let lon = r.i32();
        (Some(t).filter(|&t| t != 0), latlon(lat, lon))
    } else {
        (None, None)
    };
    let home_lon = r.i32();
    let home_lat = r.i32();
    let product_type = r.u8();
    let uuid_len = (r.u8() as usize).min(20);
    let uuid = text(&r.take(uuid_len));
    Some(FlightInfo {
        version,
        sequence,
        state,
        serial,
        position: latlon(raw_lat, raw_lon),
        altitude_raw,
        height_raw,
        v_north,
        v_east,
        v_up,
        pitch_raw,
        roll_raw,
        yaw_raw,
        app_time_ms,
        pilot,
        home: latlon(home_lat, home_lon),
        product_type,
        uuid,
    })
}

/// Parse the body of a flight purpose record (after the type byte).
pub fn parse_flight_purpose(body: &[u8]) -> Option<FlightPurpose> {
    if body.len() < 17 {
        return None;
    }
    let mut r = Reader::new(body);
    let serial = text(&r.take(16));
    let id_len = r.u8() as usize;
    let id = r.take(10);
    let purpose_len = r.u8() as usize;
    let rest = r.rest();
    // OcuSync drones send this record with the serial alone and binary
    // filler after it; only take the text fields when they are text.
    let printable = |b: &[u8]| b.iter().all(|&c| (0x20..0x7f).contains(&c));
    let drone_id = if id_len <= 10 && printable(&id[..id_len]) {
        text(&id[..id_len])
    } else {
        String::new()
    };
    let purpose_bytes = &rest[..purpose_len.min(rest.len())];
    let purpose = if drone_id.is_empty() && id_len != 0 || !printable(purpose_bytes) {
        String::new()
    } else {
        text(purpose_bytes)
    };
    Some(FlightPurpose {
        serial,
        drone_id,
        purpose,
    })
}

/// Parse a record from its type byte onwards.
pub fn parse_record(typed: &[u8]) -> Option<Record> {
    let (&msg_type, body) = typed.split_first()?;
    match msg_type {
        TYPE_FLIGHT_INFO => Some(match parse_flight_info(body) {
            Some(f) => Record::FlightInfo(f),
            None => Record::Unknown {
                msg_type,
                version: body.first().copied().unwrap_or(0),
            },
        }),
        TYPE_FLIGHT_PURPOSE => parse_flight_purpose(body).map(Record::FlightPurpose),
        _ => Some(Record::Unknown {
            msg_type,
            version: body.first().copied().unwrap_or(0),
        }),
    }
}

/// Split a decoded OcuSync transport block into its frame bytes (length,
/// record and CRC) after checking the length and the CRC-16.
pub fn deframe(block: &[u8]) -> Result<&[u8], FrameError> {
    let len = *block.first().ok_or(FrameError::TooShort)? as usize;
    if len < 2 {
        return Err(FrameError::BadLength(len as u8));
    }
    // The length byte counts everything between itself and the CRC.
    let end = len + 3;
    if block.len() < end {
        return Err(FrameError::TooShort);
    }
    let want = crc16(&block[..len + 1]);
    let got = u16::from_le_bytes([block[len + 1], block[len + 2]]);
    if got != want {
        return Err(FrameError::BadCrc { got, want });
    }
    Ok(&block[..end])
}

/// Marketing name of a DroneID product type code.
pub fn product_name(code: u8) -> Option<&'static str> {
    Some(match code {
        1 => "Inspire 1",
        2 | 3 => "Phantom 3 series",
        4 => "Phantom 3 Standard",
        5 => "Matrice 100",
        6 => "ACE ONE",
        7 => "WooKong-M",
        8 => "Naza",
        9 => "A2",
        10 => "A3",
        11 => "Phantom 4",
        12 => "Agras MG-1",
        14 => "Matrice 600",
        15 => "Phantom 3 4K",
        16 => "Mavic Pro",
        17 => "Inspire 2",
        18 => "Phantom 4 Pro",
        20 => "N2",
        21 => "Spark",
        23 => "Matrice 600 Pro",
        24 => "Mavic Air",
        25 => "Matrice 200",
        26 => "Phantom 4 series",
        27 => "Phantom 4 Advanced",
        28 => "Matrice 210",
        30 => "Matrice 210 RTK",
        31 => "A3 AG",
        32 => "Agras MG-2",
        34 => "Agras MG-1A",
        35 => "Phantom 4 RTK",
        36 => "Phantom 4 Pro V2.0",
        38 => "Agras MG-1P",
        40 => "Agras MG-1P RTK",
        41 => "Mavic 2",
        44 => "Matrice 200 V2 series",
        51 => "Mavic 2 Enterprise",
        53 => "Mavic Mini",
        58 => "Mavic Air 2",
        59 => "Phantom 4 Multispectral",
        60 => "Matrice 300 RTK",
        61 => "DJI FPV",
        63 => "Mini 2",
        64 => "Agras T10",
        65 => "Agras T30",
        66 => "Air 2S",
        67 => "Matrice 30",
        68 => "Mavic 3",
        69 => "Mavic 2 Enterprise Advanced",
        70 => "Mini SE",
        _ => return None,
    })
}

fn round(v: f64, places: i32) -> f64 {
    let m = 10f64.powi(places);
    (v * m).round() / m
}

fn put_pos(o: &mut Map<String, Value>, key: &str, p: Option<LatLon>) {
    if let Some(p) = p {
        o.insert(
            key.into(),
            json!({ "lat": round(p.lat, 6), "lon": round(p.lon, 6) }),
        );
    }
}

impl FlightInfo {
    /// Altitude above sea level in metres, when the record flags it valid.
    pub fn altitude_m(&self) -> Option<f64> {
        self.state
            .altitude_valid()
            .then_some(self.altitude_raw as f64)
    }

    /// Height above the takeoff point in metres, when flagged valid.
    pub fn height_m(&self) -> Option<f64> {
        self.state
            .height_valid()
            .then(|| self.height_raw as f64 / HEIGHT_COUNTS_PER_METRE)
    }

    /// The key a receiver tracks this drone by: the serial number, else
    /// the pilot account UUID.
    pub fn id(&self) -> Option<&str> {
        if !self.serial.is_empty() {
            Some(&self.serial)
        } else if !self.uuid.is_empty() {
            Some(&self.uuid)
        } else {
            None
        }
    }

    pub fn to_json(&self, transport: Transport) -> Value {
        let mut o = Map::new();
        o.insert("id".into(), json!(self.id().unwrap_or("unknown")));
        o.insert("transport".into(), json!(transport.as_str()));
        o.insert("version".into(), json!(self.version));
        o.insert("sequence".into(), json!(self.sequence));
        if !self.serial.is_empty() {
            o.insert("serial".into(), json!(self.serial));
        }
        match product_name(self.product_type) {
            Some(name) => {
                o.insert("model".into(), json!(name));
                o.insert("description".into(), json!(format!("DJI {name}")));
            }
            None => {
                o.insert(
                    "description".into(),
                    json!(format!("DJI product {}", self.product_type)),
                );
            }
        }
        o.insert("product_type".into(), json!(self.product_type));
        // Every DroneID product so far is a multirotor.
        o.insert("ua_type".into(), json!("helicopter_or_multirotor"));
        o.insert("status".into(), json!(self.state.status()));
        if let Some(p) = self.position {
            o.insert("lat".into(), json!(round(p.lat, 6)));
            o.insert("lon".into(), json!(round(p.lon, 6)));
        }
        if let Some(a) = self.altitude_m() {
            o.insert("alt_baro_m".into(), json!(round(a, 1)));
        }
        if let Some(h) = self.height_m() {
            o.insert("height_m".into(), json!(round(h, 1)));
        }
        if self.state.horizontal_velocity_valid() {
            let (n, e) = (self.v_north as f64 / 100.0, self.v_east as f64 / 100.0);
            o.insert("speed_mps".into(), json!(round(n.hypot(e), 2)));
            if n != 0.0 || e != 0.0 {
                o.insert(
                    "track_deg".into(),
                    json!(round(e.atan2(n).to_degrees().rem_euclid(360.0), 1)),
                );
            }
            o.insert("v_north_mps".into(), json!(round(n, 2)));
            o.insert("v_east_mps".into(), json!(round(e, 2)));
        }
        if self.state.vertical_velocity_valid() {
            o.insert(
                "vspeed_mps".into(),
                json!(round(self.v_up as f64 / 100.0, 2)),
            );
        }
        o.insert(
            "heading_deg".into(),
            json!(round((self.yaw_raw as f64 / 100.0).rem_euclid(360.0), 1)),
        );
        if self.state.attitude_valid() {
            if let Some(p) = self.pitch_raw {
                o.insert("pitch_deg".into(), json!(round(p as f64 / 100.0, 1)));
            }
            if let Some(r) = self.roll_raw {
                o.insert("roll_deg".into(), json!(round(r as f64 / 100.0, 1)));
            }
        }
        put_pos(&mut o, "operator", self.pilot);
        put_pos(&mut o, "home", self.home);
        if let Some(t) = self.app_time_ms {
            o.insert("app_time_ms".into(), json!(t));
        }
        if !self.uuid.is_empty() {
            o.insert("uuid".into(), json!(self.uuid));
        }
        o.insert("altitude_raw".into(), json!(self.altitude_raw));
        o.insert("height_raw".into(), json!(self.height_raw));
        o.insert("state_info".into(), json!(self.state.0));
        o.insert(
            "state".into(),
            json!({
                "serial_valid": self.state.serial_valid(),
                "private_mode": self.state.private_mode(),
                "home_set": self.state.home_set(),
                "uuid_set": self.state.uuid_set(),
                "motors_on": self.state.motors_on(),
                "in_air": self.state.in_air(),
                "gps_valid": self.state.gps_valid(),
                "altitude_valid": self.state.altitude_valid(),
                "height_valid": self.state.height_valid(),
                "horizontal_velocity_valid": self.state.horizontal_velocity_valid(),
                "vertical_velocity_valid": self.state.vertical_velocity_valid(),
                "attitude_valid": self.state.attitude_valid(),
            }),
        );
        Value::Object(o)
    }
}

impl FlightPurpose {
    pub fn to_json(&self, transport: Transport) -> Value {
        let id = if self.serial.is_empty() {
            "unknown"
        } else {
            &self.serial
        };
        let mut o = Map::new();
        o.insert("id".into(), json!(id));
        o.insert("transport".into(), json!(transport.as_str()));
        if !self.serial.is_empty() {
            o.insert("serial".into(), json!(self.serial));
        }
        if !self.drone_id.is_empty() {
            o.insert("drone_name".into(), json!(self.drone_id));
        }
        if !self.purpose.is_empty() {
            o.insert("flight_purpose".into(), json!(self.purpose));
        }
        Value::Object(o)
    }
}

impl Record {
    /// Message kind: `flight_info`, `flight_purpose` or `unknown`.
    pub fn kind(&self) -> &'static str {
        match self {
            Record::FlightInfo(_) => "flight_info",
            Record::FlightPurpose(_) => "flight_purpose",
            Record::Unknown { .. } => "unknown",
        }
    }

    pub fn to_json(&self, transport: Transport) -> Value {
        match self {
            Record::FlightInfo(f) => f.to_json(transport),
            Record::FlightPurpose(p) => p.to_json(transport),
            Record::Unknown { msg_type, version } => json!({
                "id": "unknown",
                "transport": transport.as_str(),
                "msg_type": msg_type,
                "version": version,
            }),
        }
    }
}

/// Builds telemetry records, for the loopback modulator and tests.
#[derive(Debug, Clone)]
pub struct FlightInfoBuilder {
    pub info: FlightInfo,
}

impl Default for FlightInfoBuilder {
    fn default() -> Self {
        Self {
            info: FlightInfo {
                version: 2,
                sequence: 1,
                state: StateInfo(0x1FF7),
                serial: "XNGTEST0000001".into(),
                position: Some(LatLon {
                    lat: 37.6188,
                    lon: -122.3756,
                }),
                altitude_raw: 100,
                height_raw: 500,
                v_north: 300,
                v_east: -400,
                v_up: 50,
                pitch_raw: None,
                roll_raw: None,
                yaw_raw: 9000,
                app_time_ms: Some(1_700_000_000_000),
                pilot: Some(LatLon {
                    lat: 37.6150,
                    lon: -122.3800,
                }),
                home: Some(LatLon {
                    lat: 37.6151,
                    lon: -122.3801,
                }),
                product_type: 63,
                uuid: "1234567890123456789".into(),
            },
        }
    }
}

fn raw_coord(deg: f64) -> [u8; 4] {
    ((deg * COUNTS_PER_DEGREE).round() as i32).to_le_bytes()
}

impl FlightInfoBuilder {
    /// The record from its type byte onwards.
    pub fn typed_bytes(&self) -> Vec<u8> {
        let f = &self.info;
        let zero = LatLon { lat: 0.0, lon: 0.0 };
        let mut b = vec![TYPE_FLIGHT_INFO, f.version];
        b.extend(f.sequence.to_le_bytes());
        b.extend(f.state.0.to_le_bytes());
        let mut serial = f.serial.as_bytes().to_vec();
        serial.resize(16, 0);
        b.extend(serial);
        let p = f.position.unwrap_or(zero);
        b.extend(raw_coord(p.lon));
        b.extend(raw_coord(p.lat));
        b.extend(f.altitude_raw.to_le_bytes());
        b.extend(f.height_raw.to_le_bytes());
        b.extend(f.v_north.to_le_bytes());
        b.extend(f.v_east.to_le_bytes());
        b.extend(f.v_up.to_le_bytes());
        if f.version == 1 {
            b.extend(f.pitch_raw.unwrap_or(0).to_le_bytes());
            b.extend(f.roll_raw.unwrap_or(0).to_le_bytes());
        }
        b.extend(f.yaw_raw.to_le_bytes());
        if f.version == 2 {
            b.extend(f.app_time_ms.unwrap_or(0).to_le_bytes());
            let a = f.pilot.unwrap_or(zero);
            b.extend(raw_coord(a.lat));
            b.extend(raw_coord(a.lon));
        }
        let h = f.home.unwrap_or(zero);
        b.extend(raw_coord(h.lon));
        b.extend(raw_coord(h.lat));
        b.push(f.product_type);
        let mut uuid = f.uuid.as_bytes().to_vec();
        uuid.truncate(20);
        b.push(uuid.len() as u8);
        uuid.resize(20, 0);
        b.extend(uuid);
        b
    }

    /// The OcuSync frame: length byte, record and CRC-16.
    pub fn frame(&self) -> Vec<u8> {
        let typed = self.typed_bytes();
        let mut f = vec![typed.len() as u8];
        f.extend(typed);
        let crc = crc16(&f);
        f.extend(crc.to_le_bytes());
        f
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_matches_reflected_ccitt() {
        // With a zero seed this is CRC-16/KERMIT (check 0x2189); the seed
        // only changes the starting register.
        fn kermit(data: &[u8]) -> u16 {
            let mut crc: u16 = 0;
            for &b in data {
                crc ^= b as u16;
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0x8408
                    } else {
                        crc >> 1
                    };
                }
            }
            crc
        }
        assert_eq!(kermit(b"123456789"), 0x2189);
        assert_ne!(crc16(b"123456789"), 0x2189);
    }

    #[test]
    fn v2_frame_roundtrip() {
        let b = FlightInfoBuilder::default();
        let frame = b.frame();
        assert_eq!(frame.len(), 91);
        assert_eq!(frame[0], 88);
        let mut block = frame.clone();
        block.resize(173, 0);
        let framed = deframe(&block).unwrap();
        assert_eq!(framed, &frame[..]);
        let Record::FlightInfo(f) = parse_record(&framed[1..framed.len() - 2]).unwrap() else {
            panic!("not flight info");
        };
        assert_eq!(f.serial, "XNGTEST0000001");
        assert_eq!(f.sequence, 1);
        let p = f.position.unwrap();
        assert!((p.lat - 37.6188).abs() < 1e-5 && (p.lon + 122.3756).abs() < 1e-5);
        let a = f.pilot.unwrap();
        assert!((a.lat - 37.6150).abs() < 1e-5 && (a.lon + 122.3800).abs() < 1e-5);
        let h = f.home.unwrap();
        assert!((h.lat - 37.6151).abs() < 1e-5 && (h.lon + 122.3801).abs() < 1e-5);
        assert_eq!(f.product_type, 63);
        assert_eq!(f.uuid, "1234567890123456789");
        assert_eq!(f.app_time_ms, Some(1_700_000_000_000));

        let j = f.to_json(Transport::OcuSync);
        assert_eq!(j["id"], "XNGTEST0000001");
        assert_eq!(j["model"], "Mini 2");
        assert_eq!(j["ua_type"], "helicopter_or_multirotor");
        assert_eq!(j["status"], "airborne");
        assert_eq!(j["speed_mps"], 5.0);
        assert_eq!(j["track_deg"], 306.9);
        assert_eq!(j["vspeed_mps"], 0.5);
        assert_eq!(j["heading_deg"], 90.0);
        assert_eq!(j["alt_baro_m"], 100.0);
        assert_eq!(j["height_m"], 50.0);
        assert_eq!(j["operator"]["lat"], 37.615);
        assert_eq!(j["transport"], "ocusync");
    }

    #[test]
    fn v1_has_attitude_and_no_pilot() {
        let mut b = FlightInfoBuilder::default();
        b.info.version = 1;
        b.info.pitch_raw = Some(-250);
        b.info.roll_raw = Some(125);
        let typed = b.typed_bytes();
        let Record::FlightInfo(f) = parse_record(&typed).unwrap() else {
            panic!()
        };
        assert_eq!(f.version, 1);
        assert_eq!(f.pitch_raw, Some(-250));
        assert_eq!(f.roll_raw, Some(125));
        assert_eq!(f.pilot, None);
        assert!(f.home.is_some());
        assert_eq!(f.to_json(Transport::Wifi)["pitch_deg"], -2.5);
    }

    #[test]
    fn bad_crc_and_length_are_rejected() {
        let mut block = FlightInfoBuilder::default().frame();
        block.resize(173, 0);
        block[30] ^= 0x01;
        assert!(matches!(deframe(&block), Err(FrameError::BadCrc { .. })));
        assert_eq!(deframe(&[0u8; 173]), Err(FrameError::BadLength(0)));
        assert_eq!(deframe(&[200u8; 100]), Err(FrameError::TooShort));
    }

    #[test]
    fn zero_position_is_absent() {
        let mut b = FlightInfoBuilder::default();
        b.info.position = None;
        b.info.pilot = None;
        let Record::FlightInfo(f) = parse_record(&b.typed_bytes()).unwrap() else {
            panic!()
        };
        assert_eq!(f.position, None);
        let j = f.to_json(Transport::OcuSync);
        assert!(j.get("lat").is_none() && j.get("operator").is_none());
    }

    #[test]
    fn flight_purpose_record() {
        let mut body = vec![TYPE_FLIGHT_PURPOSE];
        let mut serial = b"0ABCDEF123456789".to_vec();
        serial.resize(16, 0);
        body.extend(serial);
        body.push(5);
        body.extend(b"MYDRN\0\0\0\0\0");
        body.push(7);
        body.extend(b"mapping-and-junk");
        let Record::FlightPurpose(p) = parse_record(&body).unwrap() else {
            panic!()
        };
        assert_eq!(p.serial, "0ABCDEF123456789");
        assert_eq!(p.drone_id, "MYDRN");
        assert_eq!(p.purpose, "mapping");
    }

    #[test]
    fn unknown_types_are_reported() {
        assert_eq!(
            parse_record(&[0x42, 9, 0, 0]),
            Some(Record::Unknown {
                msg_type: 0x42,
                version: 9
            })
        );
        assert_eq!(parse_record(&[]), None);
    }
}
