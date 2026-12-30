//! Wire decoding of the 25-byte messages and of message packs.

use alloc::{format, string::{String, ToString}, vec, vec::Vec};

use crate::fields::*;
use crate::{EPOCH_2019_UNIX_S, MESSAGE_LEN, MSG_TYPE_PACK, PACK_MAX_MESSAGES};

/// Why a buffer did not decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OdidError {
    /// Fewer bytes than the message (or pack) needs.
    TooShort { need: usize, got: usize },
    /// Header type nibble is not a defined message type.
    UnknownType(u8),
    /// A message pack where a single message was expected.
    UnexpectedPack,
    /// Pack header declares a message size other than 25.
    BadPackMessageSize(u8),
    /// Pack header declares no messages or more than the standard allows.
    BadPackCount(u8),
    /// A pack none of whose members decoded.
    EmptyPack,
}

impl core::fmt::Display for OdidError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            OdidError::TooShort { need, got } => write!(f, "need {need} bytes, got {got}"),
            OdidError::UnknownType(t) => write!(f, "unknown message type {t:#x}"),
            OdidError::UnexpectedPack => f.write_str("message pack where a single message was expected"),
            OdidError::BadPackMessageSize(s) => write!(f, "message pack with message size {s}"),
            OdidError::BadPackCount(n) => write!(f, "message pack with {n} messages"),
            OdidError::EmptyPack => f.write_str("message pack with no decodable message"),
        }
    }
}

impl core::error::Error for OdidError {}

/// Decode one 25-byte message. Bytes past the 25th are ignored (legacy
/// advertisements may be padded). A message pack is an error here; use
/// [`parse_messages`] when the buffer may hold one.
pub fn parse_message(bytes: &[u8]) -> Result<OdidMessage, OdidError> {
    if bytes.len() < MESSAGE_LEN {
        return Err(OdidError::TooShort { need: MESSAGE_LEN, got: bytes.len() });
    }
    let b: &[u8; MESSAGE_LEN] = bytes[..MESSAGE_LEN].try_into().expect("length checked");
    let version = b[0] & 0x0F;
    match b[0] >> 4 {
        0 => Ok(OdidMessage::BasicId(basic_id(version, b))),
        1 => Ok(OdidMessage::Location(location(version, b))),
        2 => Ok(OdidMessage::Auth(auth(version, b))),
        3 => Ok(OdidMessage::SelfId(SelfId {
            version,
            desc_type: DescType::from_code(b[1]),
            text: text(&b[2..25]),
        })),
        4 => Ok(OdidMessage::System(system(version, b))),
        5 => Ok(OdidMessage::OperatorId(OperatorId {
            version,
            id_type: OperatorIdType::from_code(b[1]),
            id: text(&b[2..22]),
        })),
        MSG_TYPE_PACK => Err(OdidError::UnexpectedPack),
        t => Err(OdidError::UnknownType(t)),
    }
}

/// Decode a single message or a message pack into its member messages, in
/// transmission order.
///
/// Receivers see damaged and non-conforming packs, so this keeps what is
/// usable: a pack cut short yields the members that arrived whole, and a
/// member of an unknown type is skipped without discarding the others. The
/// declared message size and count are still enforced.
pub fn parse_messages(bytes: &[u8]) -> Result<Vec<OdidMessage>, OdidError> {
    let Some(&header) = bytes.first() else {
        return Err(OdidError::TooShort { need: MESSAGE_LEN, got: 0 });
    };
    if header >> 4 != MSG_TYPE_PACK {
        return parse_message(bytes).map(|m| vec![m]);
    }
    if bytes.len() < 3 + MESSAGE_LEN {
        return Err(OdidError::TooShort { need: 3 + MESSAGE_LEN, got: bytes.len() });
    }
    if bytes[1] as usize != MESSAGE_LEN {
        return Err(OdidError::BadPackMessageSize(bytes[1]));
    }
    let count = bytes[2] as usize;
    if count == 0 || count > PACK_MAX_MESSAGES {
        return Err(OdidError::BadPackCount(bytes[2]));
    }
    let out: Vec<OdidMessage> = bytes[3..]
        .chunks_exact(MESSAGE_LEN)
        .take(count)
        .filter_map(|m| parse_message(m).ok())
        .collect();
    if out.is_empty() {
        return Err(OdidError::EmptyPack);
    }
    Ok(out)
}

fn le_u16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le_i32(b: &[u8]) -> i32 {
    i32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn le_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Altitude fields: 0.5 m steps offset by -1000 m; raw 0 means no value.
fn altitude(raw: u16) -> Option<f32> {
    (raw != 0).then(|| raw as f32 * 0.5 - 1000.0)
}

/// A latitude/longitude pair in 1e-7 degree steps. Both zero means no
/// position; values outside the globe are dropped.
fn lat_lon(lat: i32, lon: i32) -> (Option<f64>, Option<f64>) {
    let (la, lo) = (lat as f64 * 1e-7, lon as f64 * 1e-7);
    if (lat == 0 && lon == 0) || la.abs() > 90.0 || lo.abs() > 180.0 {
        (None, None)
    } else {
        (Some(la), Some(lo))
    }
}

/// Fixed-width text field: up to the first NUL, control characters removed,
/// trailing padding trimmed. The standard asks for ASCII; other bytes are
/// kept as UTF-8 where valid.
fn text(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end])
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Manufacturer code of a well-formed ANSI/CTA-2063-A serial number: four
/// characters of manufacturer code, one length character (1-9, A-F), then
/// exactly that many serial characters, all digits or capitals without O
/// and I.
fn cta2063_manufacturer(serial: &str) -> Option<String> {
    let ok = |c: u8| c.is_ascii_digit() || (c.is_ascii_uppercase() && c != b'O' && c != b'I');
    let s = serial.as_bytes();
    if s.len() < 6 || !s.iter().all(|&c| ok(c)) {
        return None;
    }
    let len = (s[4] as char).to_digit(16).filter(|n| *n >= 1)? as usize;
    (s.len() == 5 + len).then(|| serial[..4].to_string())
}

fn basic_id(version: u8, b: &[u8; MESSAGE_LEN]) -> BasicId {
    let id_type = IdType::from_code(b[1] >> 4);
    let id_raw: [u8; 20] = b[2..22].try_into().expect("20 bytes");
    let mut manufacturer_code = None;
    let mut session_id_type = None;
    let id = match id_type {
        IdType::UtmUuid => {
            let h = hex(&id_raw[..16]);
            format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
        }
        IdType::SpecificSession => {
            session_id_type = Some(id_raw[0]);
            let end = id_raw.iter().rposition(|&c| c != 0).map_or(1, |p| p + 1).max(1);
            hex(&id_raw[..end])
        }
        IdType::None if id_raw.iter().all(|&c| c == 0) => String::new(),
        _ => {
            let s = text(&id_raw);
            if id_type == IdType::SerialNumber {
                manufacturer_code = cta2063_manufacturer(&s);
            }
            s
        }
    };
    BasicId {
        version,
        id_type,
        ua_type: UaType::from_code(b[1] & 0x0F),
        id,
        manufacturer_code,
        session_id_type,
        id_raw,
    }
}

fn location(version: u8, b: &[u8; MESSAGE_LEN]) -> Location {
    let flags = b[1];
    // Track: 0..179 in the byte, plus 180 when the east/west bit is set.
    let track = b[2] as u16 + if flags & 0x02 != 0 { 180 } else { 0 };
    // Speed: 0.25 m/s steps, or 0.75 m/s steps above 63.75 m/s when the
    // multiplier bit is set. 255 m/s is the "unknown" sentinel.
    let speed = if flags & 0x01 != 0 { b[3] as f32 * 0.75 + 255.0 * 0.25 } else { b[3] as f32 * 0.25 };
    let vspeed = b[4] as i8 as f32 * 0.5;
    let (lat, lon) = lat_lon(le_i32(&b[5..9]), le_i32(&b[9..13]));
    let (h_acc, v_acc) = (b[19] & 0x0F, b[19] >> 4);
    let (speed_acc, baro_acc) = (b[20] & 0x0F, b[20] >> 4);
    let ts = le_u16(&b[21..23]);
    let ts_acc = b[23] & 0x0F;
    Location {
        version,
        status: Status::from_code(flags >> 4),
        height_ref: HeightRef::from_code((flags >> 2) & 1),
        track_deg: (track <= 360).then_some(track as f32),
        // Beyond the encodable ranges lie only the "unknown" sentinels
        // (255 m/s, 63 m/s) and values the standard does not define.
        speed_mps: (speed <= 254.25).then_some(speed),
        vspeed_mps: (vspeed.abs() <= 62.0).then_some(vspeed),
        lat,
        lon,
        alt_baro_m: altitude(le_u16(&b[13..15])),
        alt_geo_m: altitude(le_u16(&b[15..17])),
        height_m: altitude(le_u16(&b[17..19])),
        h_acc,
        h_acc_m: horizontal_accuracy_m(h_acc),
        v_acc,
        v_acc_m: vertical_accuracy_m(v_acc),
        baro_acc,
        baro_acc_m: vertical_accuracy_m(baro_acc),
        speed_acc,
        speed_acc_mps: speed_accuracy_mps(speed_acc),
        // Tenths of a second after the hour; anything past 3600 s is invalid.
        timestamp_s: (ts <= 36_000).then(|| ts as f32 / 10.0),
        timestamp_acc_s: (ts_acc != 0).then(|| ts_acc as f32 * 0.1),
    }
}

fn auth(version: u8, b: &[u8; MESSAGE_LEN]) -> AuthPage {
    let page = b[1] & 0x0F;
    let auth_type = AuthType::from_code(b[1] >> 4);
    if page == 0 {
        AuthPage {
            version,
            auth_type,
            page,
            last_page: Some(b[2]),
            length: Some(b[3]),
            timestamp: Some(le_u32(&b[4..8])),
            data: b[8..25].to_vec(),
        }
    } else {
        AuthPage { version, auth_type, page, last_page: None, length: None, timestamp: None, data: b[2..25].to_vec() }
    }
}

fn system(version: u8, b: &[u8; MESSAGE_LEN]) -> System {
    let (operator_lat, operator_lon) = lat_lon(le_i32(&b[2..6]), le_i32(&b[6..10]));
    let ts = le_u32(&b[20..24]);
    System {
        version,
        operator_location_type: OperatorLocationType::from_code(b[1] & 0x03),
        classification_type: ClassificationType::from_code((b[1] >> 2) & 0x07),
        operator_lat,
        operator_lon,
        area_count: le_u16(&b[10..12]),
        area_radius_m: b[12] as u16 * 10,
        area_ceiling_m: altitude(le_u16(&b[13..15])),
        area_floor_m: altitude(le_u16(&b[15..17])),
        category_eu: CategoryEu::from_code(b[17] >> 4),
        class_eu: ClassEu::from_code(b[17] & 0x0F),
        operator_alt_geo_m: altitude(le_u16(&b[18..20])),
        timestamp: (ts != 0).then_some(ts),
        time: (ts != 0)
            .then(|| chrono::DateTime::from_timestamp(EPOCH_2019_UNIX_S + ts as i64, 0))
            .flatten()
            .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cta2063_serials() {
        assert_eq!(cta2063_manufacturer("1581F5FKD229N00C0123").as_deref(), Some("1581"));
        assert_eq!(cta2063_manufacturer("MFR1C123456789ABC").as_deref(), Some("MFR1"));
        // Wrong declared length, forbidden letters, lower case.
        assert_eq!(cta2063_manufacturer("MFR1C1234"), None);
        assert_eq!(cta2063_manufacturer("MFO1212"), None);
        assert_eq!(cta2063_manufacturer("mfr1212"), None);
    }

    #[test]
    fn rejects_short_and_unknown() {
        assert_eq!(parse_message(&[0u8; 24]), Err(OdidError::TooShort { need: 25, got: 24 }));
        assert_eq!(parse_message(&[0x62; 25]), Err(OdidError::UnknownType(6)));
        assert_eq!(parse_message(&[0xF2; 25]), Err(OdidError::UnexpectedPack));
        assert!(parse_messages(&[]).is_err());
    }

    #[test]
    fn pack_rules() {
        let mut pack = vec![0xF2, 25, 2];
        let mut self_id = [0u8; 25];
        self_id[0] = 0x32;
        self_id[2..7].copy_from_slice(b"hello");
        pack.extend_from_slice(&self_id);
        pack.extend_from_slice(&[0x72; 25]); // undefined type: skipped
        let msgs = parse_messages(&pack).unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(matches!(&msgs[0], OdidMessage::SelfId(s) if s.text == "hello"));

        // Declared 3, only 1 whole message arrived.
        let mut cut = vec![0xF2, 25, 3];
        cut.extend_from_slice(&self_id);
        cut.extend_from_slice(&self_id[..10]);
        assert_eq!(parse_messages(&cut).unwrap().len(), 1);

        assert_eq!(parse_messages(&[&[0xF2, 24, 1][..], &self_id].concat()), Err(OdidError::BadPackMessageSize(24)));
        assert_eq!(parse_messages(&[&[0xF2, 25, 10][..], &self_id].concat()), Err(OdidError::BadPackCount(10)));
        assert_eq!(parse_messages(&[&[0xF2, 25, 0][..], &self_id].concat()), Err(OdidError::BadPackCount(0)));
        assert_eq!(parse_messages(&[&[0xF2, 25, 1][..], &[0x72; 25]].concat()), Err(OdidError::EmptyPack));
    }

    #[test]
    fn location_sentinels_decode_to_none() {
        let mut b = [0u8; 25];
        b[0] = 0x12;
        b[1] = 0x23; // airborne, EW set, speed multiplier set
        b[2] = 181; // 361 degrees: unknown
        b[3] = 255; // 255 m/s: unknown
        b[4] = 126; // 63 m/s: unknown
        b[21] = 0xFF;
        b[22] = 0xFF;
        let OdidMessage::Location(l) = parse_message(&b).unwrap() else { panic!() };
        assert_eq!(l.status, Status::Airborne);
        assert_eq!((l.track_deg, l.speed_mps, l.vspeed_mps), (None, None, None));
        assert_eq!((l.lat, l.lon, l.alt_geo_m, l.height_m, l.timestamp_s), (None, None, None, None, None));
    }
}
