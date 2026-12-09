//! ADS-L application-layer payloads (EASA ADS-L 4 SRD860 Subpart G).
//!
//! Every decoder here takes the descrambled payload bytes that follow the
//! 5-byte ADS-L header and reads fields at the spec's bit offsets with
//! [`crate::bits`]. Issue 1 (protocol version 0) and Issue 2 (version 1)
//! share the Traffic layout but differ in a few special values; the decode is
//! told the protocol version so each packet is read by the rules it was
//! written under.

use crate::{bits, vr};
use serde::Serialize;
use serde_json::{json, Map, Value};

/// Payload Type Identifiers (§F.2.1). Bit 7 set marks a unicast payload.
pub const TYPE_TRAFFIC: u8 = 2;
pub const TYPE_STATUS: u8 = 3;
pub const TYPE_TRAFFIC_UPLINK: u8 = 4;
pub const TYPE_FISB_UPLINK: u8 = 5;
pub const TYPE_REMOTE_ID: u8 = 6;
/// OGN diagnostics / telemetry (0x42). Reserved by the spec for OGN; the
/// layout is defined by the OGN tracker firmware, not by EASA.
pub const TYPE_OGN_DIAGNOSTICS: u8 = 66;

/// Latitude LSB in degrees (§G.1.5): 1° / 93206.
pub const LAT_LSB_DEG: f64 = 1.0 / 93206.0;
/// Longitude LSB in degrees (§G.1.5): 1° / 46603.
pub const LON_LSB_DEG: f64 = 1.0 / 46603.0;
/// Ground-speed LSB in m/s (§G.1.8).
pub const SPEED_LSB_MPS: f64 = 0.25;
/// Altitude offset in metres (§G.1.7): the field counts up from −320 m.
pub const ALT_OFFSET_M: i32 = 320;
/// Vertical-rate LSB in m/s (§G.1.9).
pub const CLIMB_LSB_MPS: f64 = 0.125;
/// Ground-track LSB in degrees (§G.1.10): 360 / 512.
pub const TRACK_LSB_DEG: f64 = 360.0 / 512.0;

/// Traffic payload length in bytes (120 bits).
pub const TRAFFIC_BYTES: usize = 15;
/// Status payload length in bytes (56 bits).
pub const STATUS_BYTES: usize = 7;
/// One Traffic Uplink target record: 30-bit address, 2 reserved bits and a
/// 120-bit Traffic payload.
pub const UPLINK_RECORD_BYTES: usize = 19;

/// Human-readable name for an Address Mapping Table value (§F.2.2).
pub fn address_type_name(amt: u8) -> &'static str {
    match amt {
        0 => "random",
        5 => "icao",
        6 => "flarm",
        7 => "ogn",
        8 => "fanet",
        9..=63 => "manufacturer",
        _ => "reserved",
    }
}

/// Flight-state enumeration (§G.1.2).
pub fn flight_state_name(v: u8) -> &'static str {
    match v {
        0 => "undefined",
        1 => "on_ground",
        2 => "airborne",
        _ => "reserved",
    }
}

/// Aircraft-category enumeration (§G.1.3). Values 14..17 were added in
/// Issue 2; Issue 1 called 7 "hang-glider/paraglider".
pub fn aircraft_category_name(v: u8) -> &'static str {
    match v {
        0 => "none",
        1 => "light_fixed_wing",
        2 => "small_to_heavy_fixed_wing",
        3 => "light_rotorcraft",
        4 => "glider",
        5 => "lighter_than_air",
        6 => "ultralight",
        7 => "paraglider",
        8 => "skydiver",
        9 => "evtol_uam",
        10 => "gyrocopter",
        11 => "uas_open",
        12 => "uas_specific",
        13 => "uas_certified",
        14 => "model_plane",
        15 => "heavy_rotorcraft",
        16 => "hang_glider",
        17 => "paramotor",
        _ => "reserved",
    }
}

/// True for the unmanned categories (UAS open/specific/certified and model
/// planes), which the dashboard draws as drones.
pub fn is_unmanned(category: u8) -> bool {
    matches!(category, 11..=14)
}

/// Emergency-status enumeration (§G.1.4).
pub fn emergency_status_name(v: u8) -> &'static str {
    match v {
        0 => "undefined",
        1 => "no_emergency",
        2 => "general_emergency",
        3 => "lifeguard_medical",
        4 => "no_communications",
        5 => "unlawful_interference",
        6 => "downed_aircraft",
        _ => "reserved",
    }
}

/// Navigation-integrity containment radius (§G.1.13).
pub fn nic_containment(v: u8) -> &'static str {
    match v {
        1 => "Rc >= 20 NM",
        2 => "Rc < 20 NM",
        3 => "Rc < 8 NM",
        4 => "Rc < 4 NM",
        5 => "Rc < 2 NM",
        6 => "Rc < 1 NM",
        7 => "Rc < 0.6 NM",
        8 => "Rc < 0.2 NM",
        9 => "Rc < 0.1 NM",
        10 => "Rc < 75 m",
        11 => "Rc < 25 m",
        12 => "Rc < 7.5 m",
        0 => "unknown",
        _ => "reserved",
    }
}

/// Horizontal position accuracy bound (§G.1.14).
pub fn horizontal_accuracy_bound(v: u8) -> &'static str {
    match v {
        1 => "< 0.5 NM",
        2 => "< 0.3 NM",
        3 => "< 0.1 NM",
        4 => "< 0.05 NM",
        5 => "< 30 m",
        6 => "< 10 m",
        7 => "< 3 m",
        _ => "unknown",
    }
}

/// Vertical position accuracy bound (§G.1.15).
pub fn vertical_accuracy_bound(v: u8) -> &'static str {
    match v {
        1 => "< 150 m",
        2 => "< 45 m",
        3 => "< 10 m",
        _ => "unknown",
    }
}

/// Velocity accuracy bound (§G.1.16).
pub fn velocity_accuracy_bound(v: u8) -> &'static str {
    match v {
        1 => "< 10 m/s",
        2 => "< 3 m/s",
        3 => "< 1 m/s",
        _ => "unknown",
    }
}

/// A decoded Traffic payload (§G.1; called iConspicuity in Issue 1).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Traffic {
    /// Time of the position fix in seconds within a 15 s window: quarter
    /// seconds since the full hour, modulo 60 (§G.1.1). `None` for the unused
    /// values 60..63.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp_s: Option<f64>,
    /// Flight state name (§G.1.2).
    pub flight_state: &'static str,
    /// Aircraft category name (§G.1.3).
    pub aircraft_category: &'static str,
    /// Aircraft category value (§G.1.3).
    pub aircraft_category_code: u8,
    /// Emergency status name (§G.1.4).
    pub emergency: &'static str,
    /// Latitude in degrees (WGS-84); `None` without a position fix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    /// Longitude in degrees (WGS-84); `None` without a position fix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    /// Geometric altitude above the WGS-84 ellipsoid, metres (§G.1.7).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt_hae_m: Option<i32>,
    /// Ground speed in m/s (§G.1.8).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ground_speed_mps: Option<f64>,
    /// Ground track in degrees clockwise from true north (§G.1.10). Absent
    /// when the ground speed is invalid, and in Issue 2 also when it is zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_deg: Option<f64>,
    /// Vertical rate in m/s, positive up (§G.1.9).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vertical_rate_mps: Option<f64>,
    /// Source Integrity Level, 0..3 (§G.1.11).
    pub sil: u8,
    /// Design assurance, 0..3 = none/D/C/B (§G.1.12).
    pub design_assurance: u8,
    /// Navigation integrity category, 0..12 (§G.1.13).
    pub nic: u8,
    /// Containment radius the NIC stands for.
    pub nic_containment: &'static str,
    /// Horizontal position accuracy, 0..7 (§G.1.14).
    pub horizontal_accuracy: u8,
    /// The accuracy bound that value stands for.
    pub horizontal_accuracy_bound: &'static str,
    /// Vertical position accuracy, 0..3 (§G.1.15).
    pub vertical_accuracy: u8,
    /// The accuracy bound that value stands for.
    pub vertical_accuracy_bound: &'static str,
    /// Velocity accuracy, 0..3 (§G.1.16).
    pub velocity_accuracy: u8,
    /// The accuracy bound that value stands for.
    pub velocity_accuracy_bound: &'static str,
}

impl Traffic {
    /// Decode a 15-byte Traffic payload written under `protocol_version`
    /// (0 = Issue 1, 1 = Issue 2).
    pub fn decode(p: &[u8], protocol_version: u8) -> Traffic {
        let issue2 = protocol_version >= 1;
        let timestamp_q = bits::get(p, 0, 6);
        let flight_state = bits::get(p, 6, 2) as u8;
        let category = bits::get(p, 8, 5) as u8;
        let emergency = bits::get(p, 13, 3) as u8;

        // No-fix sentinel: Issue 1 uses 0xFFFFFF, Issue 2 uses 0x800000. A
        // receiver cannot always tell which issue a transmitter follows (the
        // version field is only raised when the encoding differs for that
        // packet), so 0x800000 — far outside any valid latitude — counts in
        // both, while 0xFFFFFF (one LSB south-west of 0°/0°, a real place)
        // only counts for version 0.
        let lat_raw = bits::get(p, 16, 24);
        let lon_raw = bits::get(p, 40, 24);
        let no_fix = |raw: u32| raw == 0x80_0000 || (!issue2 && raw == 0xFF_FFFF);
        let lat_deg = bits::get_signed(p, 16, 24) as f64 * LAT_LSB_DEG;
        let lon_deg = bits::get_signed(p, 40, 24) as f64 * LON_LSB_DEG;
        let has_fix =
            !no_fix(lat_raw) && !no_fix(lon_raw) && lat_deg.abs() <= 90.0 && lon_deg.abs() <= 180.0;
        let (lat, lon) = if has_fix {
            (Some(lat_deg), Some(lon_deg))
        } else {
            (None, None)
        };

        // Issue 2 reserves the all-ones code of each field for "invalid".
        let speed_raw = bits::get(p, 64, 8);
        let ground_speed_mps = if issue2 && speed_raw == 0xFF {
            None
        } else {
            Some(vr::uns_decode(speed_raw, 6) as f64 * SPEED_LSB_MPS)
        };

        let alt_raw = bits::get(p, 72, 14);
        let alt_hae_m = if issue2 && alt_raw == 0x3FFF {
            None
        } else {
            Some(vr::uns_decode(alt_raw, 12) as i32 - ALT_OFFSET_M)
        };

        // 0x100 is "negative zero", which Issue 2 never sends and Issue 1
        // transmitters use for "no vertical rate"; 0x1FF is Issue 2's invalid.
        let climb_raw = bits::get(p, 86, 9);
        let vertical_rate_mps = if climb_raw == 0x100 || (issue2 && climb_raw == 0x1FF) {
            None
        } else {
            Some(vr::sign_decode(climb_raw, 6) as f64 * CLIMB_LSB_MPS)
        };

        let track_raw = bits::get(p, 95, 9);
        let track_deg = match ground_speed_mps {
            None => None,
            Some(v) if issue2 && v == 0.0 => None,
            Some(_) => Some(track_raw as f64 * TRACK_LSB_DEG),
        };

        let sil = bits::get(p, 104, 2) as u8;
        let design_assurance = bits::get(p, 106, 2) as u8;
        let nic = bits::get(p, 108, 4) as u8;
        let horizontal_accuracy = bits::get(p, 112, 3) as u8;
        let vertical_accuracy = bits::get(p, 115, 2) as u8;
        let velocity_accuracy = bits::get(p, 117, 2) as u8;

        Traffic {
            timestamp_s: (timestamp_q < 60).then_some(timestamp_q as f64 * 0.25),
            flight_state: flight_state_name(flight_state),
            aircraft_category: aircraft_category_name(category),
            aircraft_category_code: category,
            emergency: emergency_status_name(emergency),
            lat,
            lon,
            alt_hae_m,
            ground_speed_mps,
            track_deg,
            vertical_rate_mps,
            sil,
            design_assurance,
            nic,
            nic_containment: nic_containment(nic),
            horizontal_accuracy,
            horizontal_accuracy_bound: horizontal_accuracy_bound(horizontal_accuracy),
            vertical_accuracy,
            vertical_accuracy_bound: vertical_accuracy_bound(vertical_accuracy),
            velocity_accuracy,
            velocity_accuracy_bound: velocity_accuracy_bound(velocity_accuracy),
        }
    }
}

/// Reception-capability scale used by the Status payload (§G.2).
pub fn reception_name(v: u8) -> &'static str {
    match v {
        0 => "none",
        1 => "occasional",
        2 => "partial",
        _ => "full",
    }
}

/// Names of the other e-conspicuity systems, in Status bitmap bit order
/// (§G.2). Bit 6 only has a meaning in the receive bitmap.
const ECONSPICUITY_SYSTEMS: [&str; 7] = [
    "flarm",
    "pilotaware",
    "fanet",
    "ogn_tracker",
    "adsb_1090",
    "adsb_uat",
    "mode_s",
];

fn systems(bitmap: u8, count: usize) -> Vec<&'static str> {
    ECONSPICUITY_SYSTEMS
        .iter()
        .take(count)
        .enumerate()
        .filter(|(i, _)| bitmap & (1 << i) != 0)
        .map(|(_, n)| *n)
        .collect()
}

/// A decoded Status payload (§G.2, Issue 2): what the device can receive and
/// transmit, so that peers can pick a protocol version and band it will hear.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Status {
    /// Highest protocol version the sender can receive and transmit.
    pub max_protocol_version: u8,
    /// M-band reception capability.
    pub m_band_receive: &'static str,
    /// O-band LDR reception capability.
    pub o_band_ldr_receive: &'static str,
    /// O-band HDR reception capability.
    pub o_band_hdr_receive: &'static str,
    /// ADS-L 4 Mobile (cellular) status.
    pub mobile: &'static str,
    /// Other e-conspicuity systems the device receives.
    pub receives: Vec<&'static str>,
    /// Other e-conspicuity systems the device transmits.
    pub transmits: Vec<&'static str>,
    /// Transponder capability.
    pub transponder: &'static str,
    /// The device processes Traffic Uplink packets.
    pub traffic_uplink_client: bool,
    /// The device processes FIS-B Uplink packets.
    pub fisb_client: bool,
}

impl Status {
    /// Decode a 7-byte Status payload.
    pub fn decode(p: &[u8]) -> Status {
        Status {
            max_protocol_version: bits::get(p, 0, 4) as u8,
            m_band_receive: reception_name(bits::get(p, 4, 2) as u8),
            o_band_ldr_receive: reception_name(bits::get(p, 6, 2) as u8),
            o_band_hdr_receive: reception_name(bits::get(p, 8, 2) as u8),
            mobile: match bits::get(p, 10, 2) {
                0 => "none",
                1 => "offline",
                2 => "online",
                _ => "reserved",
            },
            receives: systems(bits::get(p, 12, 8) as u8, 7),
            transmits: systems(bits::get(p, 20, 8) as u8, 6),
            transponder: match bits::get(p, 28, 2) {
                0 => "none",
                1 => "mode_c",
                2 => "mode_s",
                _ => "reserved",
            },
            traffic_uplink_client: bits::get(p, 30, 1) != 0,
            fisb_client: bits::get(p, 31, 1) != 0,
        }
    }
}

/// One target relayed by a ground station in a Traffic Uplink (§G.3).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct UplinkTarget {
    /// 24-bit address of the original sender, upper-case hex.
    pub address: String,
    /// Address-type name of the original sender.
    pub address_type: &'static str,
    /// Address Mapping Table value of the original sender.
    pub address_table: u8,
    /// The target's Traffic payload, forwarded unchanged.
    #[serde(flatten)]
    pub traffic: Traffic,
}

/// Decode the target records of a Traffic Uplink payload. The count comes
/// from the payload length; trailing padding (0..3 bytes) is ignored.
pub fn decode_traffic_uplink(p: &[u8], protocol_version: u8) -> Vec<UplinkTarget> {
    p.chunks_exact(UPLINK_RECORD_BYTES)
        .map(|rec| {
            let amt = bits::get(rec, 0, 6) as u8;
            UplinkTarget {
                address: format!("{:06X}", bits::get(rec, 6, 24)),
                address_type: address_type_name(amt),
                address_table: amt,
                traffic: Traffic::decode(&rec[4..], protocol_version),
            }
        })
        .collect()
}

/// The fixed header of a FIS-B Uplink payload (§G.4): the UAT ground-uplink
/// header of RTCA DO-358B A.1.1 without its slot and site fields. The
/// application data that follows is carried through undecoded.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FisbUplink {
    /// Ground station latitude, degrees; `None` unless flagged valid.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub station_lat: Option<f64>,
    /// Ground station longitude, degrees; `None` unless flagged valid.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub station_lon: Option<f64>,
    /// The station's clock is coupled to UTC.
    pub utc_coupled: bool,
    /// The application data is valid for operational use.
    pub app_data_valid: bool,
    /// FIS-B application data (DO-358B A.1.2 frames), hex.
    pub app_data: String,
}

impl FisbUplink {
    /// Decode a FIS-B Uplink payload; `None` if shorter than its header.
    pub fn decode(p: &[u8]) -> Option<FisbUplink> {
        if p.len() < 8 {
            return None;
        }
        // UAT angular weighted binary: LSB = 360 / 2^24 degrees. Latitude is
        // a 23-bit and longitude a 24-bit two's-complement value.
        const LSB: f64 = 360.0 / 16_777_216.0;
        let valid = bits::get(p, 47, 1) != 0;
        let lat = bits::get_signed(p, 0, 23) as f64 * LSB;
        let lon = bits::get_signed(p, 23, 24) as f64 * LSB;
        Some(FisbUplink {
            station_lat: valid.then_some(lat),
            station_lon: valid.then_some(lon),
            utc_coupled: bits::get(p, 48, 1) != 0,
            app_data_valid: bits::get(p, 50, 1) != 0,
            app_data: hex(&p[8..]),
        })
    }
}

/// OGN info-record keys, by info type (OGN tracker firmware).
const OGN_INFO_KEYS: [&str; 15] = [
    "pilot",
    "manufacturer",
    "model",
    "type",
    "serial",
    "registration",
    "id",
    "class",
    "task",
    "base",
    "ice",
    "pilot_id",
    "hardware",
    "software",
    "crew",
];

/// Decode an OGN diagnostics payload (type 0x42) into JSON fields.
///
/// This payload is outside the EASA specification: the layout is the one the
/// OGN tracker firmware transmits. The device-telemetry and info records are
/// decoded; the flight and GNSS records are reported by name with their bytes.
pub fn decode_ogn_diagnostics(p: &[u8]) -> Map<String, Value> {
    let mut o = Map::new();
    let sub = bits::get(p, 6, 2);
    let low6 = bits::get(p, 0, 6);
    match sub {
        0 => {
            o.insert("record".into(), json!("telemetry"));
            if low6 < 60 {
                o.insert("timestamp_s".into(), json!(low6 as f64 * 0.25));
            }
            let b = &p[1..];
            o.insert("satellites".into(), json!(bits::get(b, 0, 4)));
            o.insert("gnss_dop".into(), json!(bits::get(b, 4, 5) as f64 * 0.25));
            o.insert("gnss_snr_db".into(), json!(bits::get(b, 9, 5) + 10));
            o.insert("gnss_fix_quality".into(), json!(bits::get(b, 14, 2)));
            let height_diff = bits::get_signed(b, 16, 10);
            let pressure = bits::get(b, 26, 14);
            let temperature = bits::get_signed(b, 40, 8);
            let humidity = bits::get(b, 48, 6);
            if pressure != 0 {
                o.insert("pressure_hpa".into(), json!(round2(pressure as f64 * 0.08)));
            }
            if height_diff != -512 {
                o.insert("hae_minus_pressure_alt_m".into(), json!(height_diff));
            }
            if temperature != -128 {
                o.insert("temperature_c".into(), json!(temperature as f64 * 0.5));
            }
            if humidity != 0 {
                o.insert("humidity_pct".into(), json!((humidity * 100 + 32) >> 6));
            }
            let voltage = vr::uns_decode(bits::get(b, 56, 10), 8);
            o.insert("battery_v".into(), json!(round2(voltage as f64 * 0.004)));
            o.insert(
                "battery_pct".into(),
                json!((bits::get(b, 66, 6) * 100 + 32) >> 6),
            );
            let rx_rate = vr::uns_decode(bits::get(b, 72, 6), 4);
            o.insert("rx_rate_hz".into(), json!(rx_rate as f64 * 0.25));
            o.insert(
                "rx_noise_dbm".into(),
                json!(bits::get(b, 78, 6) as i32 - 120),
            );
            o.insert("tx_power_dbm".into(), json!(bits::get(b, 84, 4) + 10));
        }
        1 => {
            o.insert("record".into(), json!("info"));
            let key = OGN_INFO_KEYS
                .get(low6 as usize)
                .map(|k| k.to_string())
                .unwrap_or_else(|| format!("info_{low6}"));
            let text: String = p[1..]
                .iter()
                .take_while(|&&c| c != 0)
                .filter(|c| c.is_ascii_graphic() || **c == b' ')
                .map(|&c| c as char)
                .collect();
            o.insert("info_key".into(), json!(key));
            o.insert("info_value".into(), json!(text.trim()));
        }
        2 => {
            o.insert("record".into(), json!("flight"));
            o.insert("data".into(), json!(hex(&p[1..])));
        }
        _ => {
            o.insert("record".into(), json!("gnss"));
            o.insert("data".into(), json!(hex(&p[1..])));
        }
    }
    o
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Lower-case hex of a byte slice.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pack `(value, width)` fields LSB-first, the inverse of `bits::get`.
    fn pack(fields: &[(u32, usize)]) -> Vec<u8> {
        let mut acc: u128 = 0;
        let mut off = 0;
        for &(v, w) in fields {
            acc |= (v as u128) << off;
            off += w;
        }
        (0..off.div_ceil(8))
            .map(|i| (acc >> (8 * i)) as u8)
            .collect()
    }

    fn traffic(speed: u32, alt: u32, climb: u32, lat: u32) -> Vec<u8> {
        pack(&[
            (40, 6),
            (2, 2),
            (11, 5),
            (1, 3),
            (lat, 24),
            (100, 24),
            (speed, 8),
            (alt, 14),
            (climb, 9),
            (128, 9),
            (0, 16),
        ])
    }

    #[test]
    fn issue2_invalid_codes_blank_the_field() {
        let t = Traffic::decode(&traffic(0xFF, 0x3FFF, 0x1FF, 0x80_0000), 1);
        assert_eq!(t.ground_speed_mps, None);
        assert_eq!(t.alt_hae_m, None);
        assert_eq!(t.vertical_rate_mps, None);
        assert_eq!(t.track_deg, None, "no track without a valid speed");
        assert_eq!((t.lat, t.lon), (None, None));
        assert_eq!(t.aircraft_category, "uas_open");
    }

    #[test]
    fn issue1_reads_the_same_codes_as_values() {
        // Issue 1 has no invalid codes for speed and altitude: all-ones is
        // just the top of the range (spec worked examples 238 m/s, 61112 m).
        let t = Traffic::decode(&traffic(0xFF, 0x3FFF, 0x1FF, 1000), 0);
        assert_eq!(t.ground_speed_mps, Some(238.0));
        assert_eq!(t.alt_hae_m, Some(61112));
        assert_eq!(t.vertical_rate_mps, Some(-119.0));
        assert_eq!(t.track_deg, Some(90.0));
        assert!(t.lat.is_some());
        // ...and its no-fix sentinel is 0xFFFFFF.
        let t = Traffic::decode(&traffic(0, 0x140, 0, 0xFF_FFFF), 0);
        assert_eq!((t.lat, t.lon), (None, None));
        assert_eq!(t.alt_hae_m, Some(0));
    }

    #[test]
    fn issue2_zero_speed_has_no_track() {
        let t = Traffic::decode(&traffic(0, 0x528, 0x048, 1000), 1);
        assert_eq!(t.ground_speed_mps, Some(0.0));
        assert_eq!(t.track_deg, None);
        assert_eq!(t.alt_hae_m, Some(1000));
        assert_eq!(t.vertical_rate_mps, Some(10.0));
    }

    #[test]
    fn status_fields() {
        let p = pack(&[
            (1, 4),           // max protocol version
            (3, 2),           // M-band full
            (1, 2),           // LDR occasional
            (0, 2),           // HDR none
            (2, 2),           // mobile online
            (0b0101_0101, 8), // rx: flarm, fanet, adsb_1090, mode_s
            (0b0000_1001, 8), // tx: flarm, ogn_tracker
            (2, 2),           // Mode-S transponder
            (1, 1),
            (0, 1),
            (0, 24),
        ]);
        assert_eq!(p.len(), STATUS_BYTES);
        let s = Status::decode(&p);
        assert_eq!(s.max_protocol_version, 1);
        assert_eq!(s.m_band_receive, "full");
        assert_eq!(s.o_band_ldr_receive, "occasional");
        assert_eq!(s.o_band_hdr_receive, "none");
        assert_eq!(s.mobile, "online");
        assert_eq!(s.receives, ["flarm", "fanet", "adsb_1090", "mode_s"]);
        assert_eq!(s.transmits, ["flarm", "ogn_tracker"]);
        assert_eq!(s.transponder, "mode_s");
        assert!(s.traffic_uplink_client);
        assert!(!s.fisb_client);
    }

    #[test]
    fn uplink_records_split_on_19_bytes_and_ignore_padding() {
        let mut p = Vec::new();
        for addr in [0x3C5EE2u32, 0xDD1234] {
            let mut rec = pack(&[(5, 6), (addr, 24), (0, 2)]);
            rec.extend(traffic(0xC4, 0x528, 0x048, 4_427_285));
            assert_eq!(rec.len(), UPLINK_RECORD_BYTES);
            p.extend(rec);
        }
        p.push(0); // padding to 4n + 3
        let t = decode_traffic_uplink(&p, 1);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].address, "3C5EE2");
        assert_eq!(t[1].address, "DD1234");
        assert_eq!(t[1].address_type, "icao");
        assert_eq!(t[0].traffic.ground_speed_mps, Some(120.0));
        assert!((t[0].traffic.lat.unwrap() - 47.5).abs() < 1e-4);
    }

    #[test]
    fn ogn_info_record_reads_key_and_text() {
        let mut p = vec![(1 << 6) | 5];
        p.extend(b"D-KABC\0\0\0\0\0\0\0\0");
        let o = decode_ogn_diagnostics(&p);
        assert_eq!(o["record"], "info");
        assert_eq!(o["info_key"], "registration");
        assert_eq!(o["info_value"], "D-KABC");
    }

    #[test]
    fn ogn_telemetry_record() {
        let mut p = pack(&[(8, 6), (0, 2)]);
        p.extend(pack(&[
            (9, 4),       // satellites
            (6, 5),       // DOP 1.5
            (20, 5),      // SNR 30 dB
            (1, 2),       // fix quality
            (0x3F6, 10),  // height diff -10 m
            (12_500, 14), // 1000.0 hPa
            (43, 8),      // 21.5 C
            (32, 6),      // 50 %
            (0, 2),
            (250, 10), // 1.00 V raw, exponent 0
            (64 - 1, 6),
            (8, 6),
            (20, 6),
            (4, 4),
            (0, 24),
        ]));
        assert_eq!(p.len(), TRAFFIC_BYTES);
        let o = decode_ogn_diagnostics(&p);
        assert_eq!(o["record"], "telemetry");
        assert_eq!(o["timestamp_s"], 2.0);
        assert_eq!(o["satellites"], 9);
        assert_eq!(o["gnss_dop"], 1.5);
        assert_eq!(o["gnss_snr_db"], 30);
        assert_eq!(o["pressure_hpa"], 1000.0);
        assert_eq!(o["hae_minus_pressure_alt_m"], -10);
        assert_eq!(o["temperature_c"], 21.5);
        assert_eq!(o["humidity_pct"], 50);
        assert_eq!(o["battery_v"], 1.0);
        assert_eq!(o["battery_pct"], 98);
        assert_eq!(o["rx_rate_hz"], 2.0);
        assert_eq!(o["rx_noise_dbm"], -100);
        assert_eq!(o["tx_power_dbm"], 14);
    }

    #[test]
    fn fisb_header() {
        // Station at 45°N, 90°W, valid, UTC coupled, app data valid.
        let lat = (45.0 / 360.0 * 16_777_216.0) as u32; // 23-bit
        let lon = ((-90.0f64 / 360.0 * 16_777_216.0) as i32 as u32) & 0xFF_FFFF;
        let mut p = pack(&[
            (lat, 23),
            (lon, 24),
            (1, 1),
            (1, 1),
            (0, 1),
            (1, 1),
            (0, 13),
        ]);
        assert_eq!(p.len(), 8);
        p.extend([0xDE, 0xAD]);
        let f = FisbUplink::decode(&p).unwrap();
        assert_eq!(f.station_lat, Some(45.0));
        assert_eq!(f.station_lon, Some(-90.0));
        assert!(f.utc_coupled && f.app_data_valid);
        assert_eq!(f.app_data, "dead");
        assert!(FisbUplink::decode(&p[..5]).is_none());
    }
}
