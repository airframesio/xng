//! French "signalement électronique" Remote ID beacon.
//!
//! France required this Wi-Fi beacon (arrêté du 27 décembre 2019, annexe)
//! from mid-2020, before EU Remote ID existed, and drones sold there still
//! send it, often alongside the ASTM element. The vendor element (OUI
//! `6A-5C-35`, type `0x01`) holds a list of type/length/value fields with
//! big-endian values:
//!
//! | type | len | meaning                                   |
//! |------|-----|-------------------------------------------|
//! | 1    | 1   | protocol version                          |
//! | 2    | 30  | French identifier (trigram + model + serial) |
//! | 3    | ≤20 | ANSI/CTA-2063 serial number               |
//! | 4, 5 | 4   | latitude, longitude, 1e-5 degree, signed  |
//! | 6    | 2   | altitude above mean sea level, m, signed  |
//! | 7    | 2   | height above take-off, m, signed          |
//! | 8, 9 | 4   | take-off latitude, longitude              |
//! | 10   | 1   | ground speed, m/s                         |
//! | 11   | 2   | true course, degrees 0..359               |

use alloc::string::{String, ToString};

use serde::Serialize;

/// A decoded French beacon. Absent fields were not in the frame.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FrenchBeacon {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u8>,
    /// 30-character French identifier: 3-character manufacturer trigram,
    /// 3-character model code, 24-character serial (zero padded).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_fr: Option<String>,
    /// ANSI/CTA-2063 physical serial number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_ansi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt_msl_m: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height_m: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_lat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_lon: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_mps: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_deg: Option<u16>,
}

fn text(v: &[u8]) -> Option<String> {
    let s: String = v
        .iter()
        .take_while(|b| **b != 0)
        .filter(|b| b.is_ascii_graphic() || **b == b' ')
        .map(|b| *b as char)
        .collect();
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn coord(v: &[u8], limit: f64) -> Option<f64> {
    let raw = i32::from_be_bytes(v.try_into().ok()?);
    let deg = raw as f64 * 1e-5;
    (deg.abs() <= limit).then_some(deg)
}

fn i16be(v: &[u8]) -> Option<i16> {
    Some(i16::from_be_bytes(v.try_into().ok()?))
}

impl FrenchBeacon {
    /// Decode the TLV list that follows the OUI type byte. Unknown types
    /// and fields of the wrong length are skipped; `None` when the list is
    /// malformed or identifies nothing.
    pub fn decode(mut tlv: &[u8]) -> Option<Self> {
        let mut b = FrenchBeacon::default();
        let mut fields = 0;
        while tlv.len() >= 2 {
            let (t, len) = (tlv[0], tlv[1] as usize);
            let v = tlv.get(2..2 + len)?;
            tlv = &tlv[2 + len..];
            fields += 1;
            match t {
                1 => b.version = v.first().copied(),
                2 => b.id_fr = text(v),
                3 => b.id_ansi = text(v),
                4 => b.lat = coord(v, 90.0),
                5 => b.lon = coord(v, 180.0),
                6 => b.alt_msl_m = i16be(v),
                7 => b.height_m = i16be(v),
                8 => b.home_lat = coord(v, 90.0),
                9 => b.home_lon = coord(v, 180.0),
                10 => b.speed_mps = v.first().copied().filter(|_| v.len() == 1),
                11 => {
                    b.track_deg = v
                        .try_into()
                        .ok()
                        .map(u16::from_be_bytes)
                        .filter(|d| *d < 360)
                }
                _ => fields -= 1,
            }
        }
        if !tlv.is_empty() || fields == 0 || (b.id_fr.is_none() && b.id_ansi.is_none()) {
            return None;
        }
        // 0,0 is what a module without a fix reports.
        if b.lat == Some(0.0) && b.lon == Some(0.0) {
            b.lat = None;
            b.lon = None;
        }
        if b.home_lat == Some(0.0) && b.home_lon == Some(0.0) {
            b.home_lat = None;
            b.home_lon = None;
        }
        Some(b)
    }

    /// The identifier to track this drone by.
    pub fn id(&self) -> Option<&str> {
        self.id_fr.as_deref().or(self.id_ansi.as_deref())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn sample_tlv() -> Vec<u8> {
        let mut t = vec![1, 1, 1];
        t.extend_from_slice(&[2, 30]);
        t.extend_from_slice(b"ILM000000000000000000000ABC123");
        t.extend_from_slice(&[4, 4]);
        t.extend_from_slice(&4_885_837i32.to_be_bytes()); // 48.85837 N
        t.extend_from_slice(&[5, 4]);
        t.extend_from_slice(&229_448i32.to_be_bytes()); // 2.29448 E
        t.extend_from_slice(&[6, 2]);
        t.extend_from_slice(&135i16.to_be_bytes());
        t.extend_from_slice(&[7, 2]);
        t.extend_from_slice(&(-3i16).to_be_bytes());
        t.extend_from_slice(&[8, 4]);
        t.extend_from_slice(&4_885_800i32.to_be_bytes());
        t.extend_from_slice(&[9, 4]);
        t.extend_from_slice(&(-229_400i32).to_be_bytes());
        t.extend_from_slice(&[10, 1, 12]);
        t.extend_from_slice(&[11, 2]);
        t.extend_from_slice(&271u16.to_be_bytes());
        t
    }

    #[test]
    fn decodes_every_field() {
        let b = FrenchBeacon::decode(&sample_tlv()).unwrap();
        assert_eq!(b.version, Some(1));
        assert_eq!(b.id(), Some("ILM000000000000000000000ABC123"));
        assert!((b.lat.unwrap() - 48.85837).abs() < 1e-9);
        assert!((b.lon.unwrap() - 2.29448).abs() < 1e-9);
        assert_eq!((b.alt_msl_m, b.height_m), (Some(135), Some(-3)));
        assert!((b.home_lon.unwrap() + 2.294).abs() < 1e-9);
        assert_eq!((b.speed_mps, b.track_deg), (Some(12), Some(271)));
    }

    #[test]
    fn malformed_and_anonymous_lists_rejected() {
        let mut t = sample_tlv();
        t.truncate(t.len() - 1);
        assert!(FrenchBeacon::decode(&t).is_none());
        assert!(FrenchBeacon::decode(&[]).is_none());
        assert!(FrenchBeacon::decode(&[1, 1, 1]).is_none(), "no identifier");
        assert!(FrenchBeacon::decode(&[99, 2, 0, 0]).is_none(), "only unknown types");
    }

    #[test]
    fn no_fix_and_out_of_range_values_dropped() {
        let mut t = vec![3, 5];
        t.extend_from_slice(b"SN123");
        t.extend_from_slice(&[4, 4, 0, 0, 0, 0, 5, 4, 0, 0, 0, 0]);
        t.extend_from_slice(&[11, 2]);
        t.extend_from_slice(&400u16.to_be_bytes());
        t.extend_from_slice(&[8, 4]);
        t.extend_from_slice(&i32::MAX.to_be_bytes());
        let b = FrenchBeacon::decode(&t).unwrap();
        assert_eq!(b.id(), Some("SN123"));
        assert_eq!((b.lat, b.lon, b.track_deg, b.home_lat), (None, None, None, None));
    }
}
