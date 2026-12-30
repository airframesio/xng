//! Typed Open Drone ID messages and their enumerations.
//!
//! Values that the standard marks "invalid / no value / unknown" decode to
//! `None`, so a consumer never mistakes a sentinel (`-1000 m`, `255 m/s`,
//! `0xFFFF`) for a measurement.

use alloc::{format, string::String, vec::Vec};

use serde::{Serialize, Serializer};

/// An enumeration carried as a small integer code. Codes the standard
/// reserves are kept as `Reserved(code)` and serialize as `reserved_<code>`.
macro_rules! code_enum {
    ($(#[$m:meta])* $name:ident { $($code:literal => $var:ident = $s:literal),* $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($var,)* Reserved(u8) }
        impl $name {
            pub fn from_code(c: u8) -> Self {
                match c { $($code => Self::$var,)* o => Self::Reserved(o) }
            }
            pub fn code(&self) -> u8 {
                match self { $(Self::$var => $code,)* Self::Reserved(c) => *c }
            }
            /// Stable snake_case name; `reserved` for unassigned codes.
            pub fn as_str(&self) -> &'static str {
                match self { $(Self::$var => $s,)* Self::Reserved(_) => "reserved" }
            }
        }
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                match self {
                    Self::Reserved(c) => s.serialize_str(&format!("reserved_{c}")),
                    other => s.serialize_str(other.as_str()),
                }
            }
        }
    };
}

code_enum! {
    /// What kind of identifier a Basic ID message carries.
    IdType {
        0 => None = "none",
        1 => SerialNumber = "serial_number",
        2 => CaaRegistration = "caa_registration",
        3 => UtmUuid = "utm_uuid",
        4 => SpecificSession = "specific_session",
    }
}

code_enum! {
    /// Unmanned aircraft category.
    UaType {
        0 => None = "none",
        1 => Aeroplane = "aeroplane",
        2 => HelicopterOrMultirotor = "helicopter_or_multirotor",
        3 => Gyroplane = "gyroplane",
        4 => HybridLift = "hybrid_lift",
        5 => Ornithopter = "ornithopter",
        6 => Glider = "glider",
        7 => Kite = "kite",
        8 => FreeBalloon = "free_balloon",
        9 => CaptiveBalloon = "captive_balloon",
        10 => Airship = "airship",
        11 => FreeFallParachute = "free_fall_parachute",
        12 => Rocket = "rocket",
        13 => TetheredPoweredAircraft = "tethered_powered_aircraft",
        14 => GroundObstacle = "ground_obstacle",
        15 => Other = "other",
    }
}

code_enum! {
    /// Operational status in a Location message.
    Status {
        0 => Undeclared = "undeclared",
        1 => Ground = "ground",
        2 => Airborne = "airborne",
        3 => Emergency = "emergency",
        4 => RemoteIdSystemFailure = "remote_id_system_failure",
    }
}

code_enum! {
    /// Reference of the Location message's height field.
    HeightRef {
        0 => OverTakeoff = "over_takeoff",
        1 => OverGround = "over_ground",
    }
}

code_enum! {
    /// Authentication method of an Authentication message.
    AuthType {
        0 => None = "none",
        1 => UasIdSignature = "uas_id_signature",
        2 => OperatorIdSignature = "operator_id_signature",
        3 => MessageSetSignature = "message_set_signature",
        4 => NetworkRemoteId = "network_remote_id",
        5 => SpecificAuthentication = "specific_authentication",
    }
}

code_enum! {
    /// Meaning of the Self-ID text.
    DescType {
        0 => Text = "text",
        1 => Emergency = "emergency",
        2 => ExtendedStatus = "extended_status",
    }
}

code_enum! {
    /// How the operator position in a System message was obtained.
    OperatorLocationType {
        0 => Takeoff = "takeoff",
        1 => Dynamic = "dynamic",
        2 => Fixed = "fixed",
    }
}

code_enum! {
    /// Region whose classification scheme the System message uses.
    ClassificationType {
        0 => Undeclared = "undeclared",
        1 => Eu = "eu",
    }
}

code_enum! {
    /// EU operation category (when the classification type is EU).
    CategoryEu {
        0 => Undeclared = "undeclared",
        1 => Open = "open",
        2 => Specific = "specific",
        3 => Certified = "certified",
    }
}

code_enum! {
    /// EU aircraft class (when the classification type is EU).
    ClassEu {
        0 => Undeclared = "undeclared",
        1 => Class0 = "c0",
        2 => Class1 = "c1",
        3 => Class2 = "c2",
        4 => Class3 = "c3",
        5 => Class4 = "c4",
        6 => Class5 = "c5",
        7 => Class6 = "c6",
    }
}

code_enum! {
    /// Kind of identifier in an Operator ID message.
    OperatorIdType {
        0 => OperatorId = "operator_id",
    }
}

/// Upper bound of the horizontal position error for an accuracy code, m.
pub fn horizontal_accuracy_m(code: u8) -> Option<f32> {
    const M: [f32; 12] =
        [18_520.0, 7_408.0, 3_704.0, 1_852.0, 926.0, 555.6, 185.2, 92.6, 30.0, 10.0, 3.0, 1.0];
    (1..=12).contains(&code).then(|| M[code as usize - 1])
}

/// Upper bound of the vertical (geodetic or barometric) error for a code, m.
pub fn vertical_accuracy_m(code: u8) -> Option<f32> {
    const M: [f32; 6] = [150.0, 45.0, 25.0, 10.0, 3.0, 1.0];
    (1..=6).contains(&code).then(|| M[code as usize - 1])
}

/// Upper bound of the speed error for an accuracy code, m/s.
pub fn speed_accuracy_mps(code: u8) -> Option<f32> {
    const M: [f32; 4] = [10.0, 3.0, 1.0, 0.3];
    (1..=4).contains(&code).then(|| M[code as usize - 1])
}

/// Basic ID: one identifier of the aircraft and its category.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BasicId {
    /// Protocol version nibble of the message header (2 = F3411-22a).
    pub version: u8,
    pub id_type: IdType,
    pub ua_type: UaType,
    /// The identifier as text: the serial number or registration as sent, a
    /// UTM UUID in canonical 8-4-4-4-12 form, or a session ID as hex.
    pub id: String,
    /// Manufacturer code of an ANSI/CTA-2063-A serial number (its first four
    /// characters), when the serial number is well formed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manufacturer_code: Option<String>,
    /// Scheme of a specific session ID (its first byte): 1 = IETF DRIP,
    /// 2 = IEEE 1609.2 HashedID8.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id_type: Option<u8>,
    /// The 20 identifier bytes exactly as received.
    #[serde(serialize_with = "hex")]
    pub id_raw: [u8; 20],
}

/// Location/vector: position, motion and their accuracies.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Location {
    pub version: u8,
    pub status: Status,
    pub height_ref: HeightRef,
    /// Track over ground, degrees clockwise from true north (0..360).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_deg: Option<f32>,
    /// Ground speed, m/s.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_mps: Option<f32>,
    /// Vertical speed, m/s, positive up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vspeed_mps: Option<f32>,
    /// WGS-84 latitude, degrees. Absent when no position is reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    /// Barometric altitude (1013.25 hPa reference), m.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt_baro_m: Option<f32>,
    /// Geodetic altitude (WGS-84 height above ellipsoid), m.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt_geo_m: Option<f32>,
    /// Height above the takeoff point or the ground (see `height_ref`), m.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height_m: Option<f32>,
    /// Horizontal accuracy code and its upper bound in metres.
    pub h_acc: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h_acc_m: Option<f32>,
    pub v_acc: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub v_acc_m: Option<f32>,
    pub baro_acc: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baro_acc_m: Option<f32>,
    pub speed_acc: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_acc_mps: Option<f32>,
    /// Time of the position fix, seconds after the full UTC hour.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp_s: Option<f32>,
    /// Timestamp accuracy, seconds (0.1 to 1.5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp_acc_s: Option<f32>,
}

impl Location {
    #[cfg(feature = "std")]
    /// The fix time as an absolute UTC instant, taking the hour from the
    /// reception time: the latest hour that does not put the fix in the
    /// future (allowing a few seconds of clock difference). A fix sent just
    /// before the hour and received just after it lands in the previous hour.
    pub fn fix_time(&self, received: chrono::DateTime<chrono::Utc>) -> Option<chrono::DateTime<chrono::Utc>> {
        const CLOCK_SLACK_MS: i64 = 5_000;
        let ts = self.timestamp_s?;
        let rx = received.timestamp_millis();
        let hour_ms = 3_600_000;
        // The hour is taken at the latest instant the fix may lie (reception
        // plus the slack), so a fix stamped just after the hour by a clock
        // slightly ahead of ours is not pushed an hour back.
        let latest = rx + CLOCK_SLACK_MS;
        let in_hour = latest.div_euclid(hour_ms) * hour_ms + (ts as f64 * 1000.0).round() as i64;
        let fix = if in_hour <= latest { in_hour } else { in_hour - hour_ms };
        chrono::DateTime::from_timestamp_millis(fix)
    }
}

/// One page of an Authentication message. Up to 16 pages carry one
/// signature; [`crate::Tracker`] reassembles them.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuthPage {
    pub version: u8,
    pub auth_type: AuthType,
    /// Page number, 0..=15.
    pub page: u8,
    /// Index of the last page (page 0 only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_page: Option<u8>,
    /// Total authentication data length in bytes (page 0 only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub length: Option<u8>,
    /// Signing time, seconds since 2019-01-01T00:00:00Z (page 0 only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<u32>,
    /// This page's data bytes: 17 on page 0, 23 on later pages.
    #[serde(serialize_with = "hex")]
    pub data: Vec<u8>,
}

/// Self-ID: free text describing the flight, or an emergency/status note.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SelfId {
    pub version: u8,
    pub desc_type: DescType,
    pub text: String,
}

/// System: operator position, group/area operation and classification.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct System {
    pub version: u8,
    pub operator_location_type: OperatorLocationType,
    pub classification_type: ClassificationType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator_lat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator_lon: Option<f64>,
    /// Number of aircraft in the area (1 for a single aircraft).
    pub area_count: u16,
    /// Radius of the cylindrical operating area, m.
    pub area_radius_m: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_ceiling_m: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_floor_m: Option<f32>,
    pub category_eu: CategoryEu,
    pub class_eu: ClassEu,
    /// Operator geodetic altitude, m.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator_alt_geo_m: Option<f32>,
    /// System time, seconds since 2019-01-01T00:00:00Z.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<u32>,
    /// `timestamp` as an ISO-8601 UTC instant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
}

/// Operator ID: the registration of the pilot or operator.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OperatorId {
    pub version: u8,
    pub id_type: OperatorIdType,
    pub id: String,
}

/// One decoded Open Drone ID message.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OdidMessage {
    BasicId(BasicId),
    Location(Location),
    Auth(AuthPage),
    SelfId(SelfId),
    System(System),
    OperatorId(OperatorId),
}

impl OdidMessage {
    /// Message type name, as used for `kind` and the `odid` details keys.
    pub fn type_name(&self) -> &'static str {
        match self {
            OdidMessage::BasicId(_) => "basic_id",
            OdidMessage::Location(_) => "location",
            OdidMessage::Auth(_) => "auth",
            OdidMessage::SelfId(_) => "self_id",
            OdidMessage::System(_) => "system",
            OdidMessage::OperatorId(_) => "operator_id",
        }
    }

    /// Message type nibble of the header byte.
    pub fn type_code(&self) -> u8 {
        match self {
            OdidMessage::BasicId(_) => 0,
            OdidMessage::Location(_) => 1,
            OdidMessage::Auth(_) => 2,
            OdidMessage::SelfId(_) => 3,
            OdidMessage::System(_) => 4,
            OdidMessage::OperatorId(_) => 5,
        }
    }
}

fn hex<S: Serializer, B: AsRef<[u8]>>(bytes: &B, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&bytes.as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>())
}
