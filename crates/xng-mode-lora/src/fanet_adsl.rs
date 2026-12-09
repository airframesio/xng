//! FANET as the ADS-L mode reports it (an `ads-l` channel on a FANET
//! frequency also runs a LoRa receiver). The dedicated `fanet` mode uses
//! [`crate::fanet`], which decodes every frame type under its own schema.
//!
//! FANET (Flying Ad-hoc Network): LoRa tracking for paragliders, hang
//! gliders and other light aircraft.
//!
//! Written from the published protocol description (Skytraxx
//! `fanet-stm32` `protocol.md`): LoRa SF7, sync word 0xF1, 250 kHz at
//! 868.2 MHz in Europe, 500 kHz at 920.8 MHz in the Americas and
//! Australia. No code was taken from any implementation.
//!
//! Frame: header byte (extended header, forward, 6-bit type), source
//! address (manufacturer + 16-bit id, little endian), optional extended
//! header (ack, unicast with a 3-byte destination, 4-byte signature),
//! then the payload of the type.

use serde_json::{json, Map, Value};

/// LoRa sync word FANET uses (SX127x value; SX126x writes 0xF414).
pub const SYNC_WORD: u8 = 0xF1;
/// Europe: 868.2 MHz, 250 kHz.
pub const EU_FREQ_HZ: f64 = 868_200_000.0;
pub const EU_BW_HZ: f64 = 250_000.0;
/// Americas, Australia, New Zealand: 920.8 MHz, 500 kHz.
pub const US_FREQ_HZ: f64 = 920_800_000.0;
pub const US_BW_HZ: f64 = 500_000.0;
pub const SF: u8 = 7;

/// FANET channel settings for a carrier, if FANET is used there.
pub fn channel_for(carrier_hz: f64) -> Option<f64> {
    if (carrier_hz - EU_FREQ_HZ).abs() < 50_000.0 {
        Some(EU_BW_HZ)
    } else if (carrier_hz - US_FREQ_HZ).abs() < 50_000.0 {
        Some(US_BW_HZ)
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct Decoded {
    pub kind: String,
    pub details: Value,
}

const AIRCRAFT: [&str; 8] = [
    "other",
    "paraglider",
    "hang_glider",
    "balloon",
    "glider",
    "powered_aircraft",
    "helicopter",
    "uav",
];

fn manufacturer(id: u8) -> Option<&'static str> {
    Some(match id {
        0x01 => "Skytraxx",
        0x03 => "BitBroker.eu",
        0x04 => "AirWhere",
        0x05 => "Windline",
        0x06 => "Burnair.ch",
        0x07 => "SoftRF",
        0x08 => "GXAircom",
        0x09 => "Airtribune",
        0x0A => "FLARM",
        0x0B => "FlyBeeper",
        0x0C => "Leaf Vario",
        0x0D => "LYNKX",
        0x0E => "Syride",
        0x0F => "FlyBrief",
        0x10 => "alfapilot",
        0x11 => "FANET+",
        0x20 => "XC Tracer",
        0xBA => "Burnair",
        0xCB => "Cloudbuddy",
        0xE0 => "OGN Tracker",
        0xE4 => "4aviation",
        0xFA => "various",
        0xFB => "base station",
        0xFC | 0xFD => "unregistered",
        _ => return None,
    })
}

fn addr(b: &[u8]) -> String {
    format!("{:02X}:{:04X}", b[0], u16::from_le_bytes([b[1], b[2]]))
}

fn i24(b: &[u8]) -> i32 {
    let v = (b[0] as u32) | (b[1] as u32) << 8 | (b[2] as u32) << 16;
    ((v << 8) as i32) >> 8
}

/// Absolute position (6 bytes), degrees. `None` when out of range.
fn position(b: &[u8]) -> Option<(f64, f64)> {
    let lat = i24(&b[0..3]) as f64 / 93206.0;
    let lon = i24(&b[3..6]) as f64 / 46603.0;
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)).then_some((lat, lon))
}

/// 7-bit magnitude with a scale bit (bit 7): unsigned.
fn scaled_u(b: u8, scale: f64) -> f64 {
    let v = (b & 0x7F) as f64;
    if b & 0x80 != 0 {
        v * scale
    } else {
        v
    }
}

/// 7-bit two's complement with a scale bit (bit 7).
fn scaled_s(b: u8, scale: f64) -> f64 {
    let raw = b & 0x7F;
    let v = if raw & 0x40 != 0 {
        raw as i32 - 128
    } else {
        raw as i32
    } as f64;
    if b & 0x80 != 0 {
        v * scale
    } else {
        v
    }
}

fn round(v: f64, places: i32) -> f64 {
    let m = 10f64.powi(places);
    (v * m).round() / m
}

fn text(b: &[u8]) -> Option<String> {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    let s = String::from_utf8_lossy(&b[..end]).to_string();
    // Names and messages are printable text; anything else is not FANET.
    (s.chars().all(|c| !c.is_control()) && !s.is_empty()).then_some(s)
}

fn put_position(d: &mut Map<String, Value>, b: &[u8]) -> Option<()> {
    let (lat, lon) = position(b.get(0..6)?)?;
    d.insert("lat".into(), json!(round(lat, 5)));
    d.insert("lon".into(), json!(round(lon, 5)));
    Some(())
}

/// Decode a FANET frame (the LoRa payload). `None` when it is not one.
pub fn decode(frame: &[u8]) -> Option<Decoded> {
    let h = *frame.first()?;
    let src = frame.get(1..4)?;
    // Manufacturer 0x00/0xFF and id 0x0000/0xFFFF are reserved.
    if src[0] == 0x00 || src[0] == 0xFF {
        return None;
    }
    let ftype = h & 0x3F;
    let mut i = 4;
    let mut d = Map::new();
    d.insert("protocol".into(), json!("fanet"));
    d.insert("address".into(), json!(addr(src)));
    d.insert("manufacturer_id".into(), json!(src[0]));
    if let Some(m) = manufacturer(src[0]) {
        d.insert("manufacturer".into(), json!(m));
    }
    d.insert("forward".into(), json!(h & 0x40 != 0));
    if h & 0x80 != 0 {
        let ext = *frame.get(i)?;
        i += 1;
        if ext & 0x07 != 0 {
            // Reserved bits.
            return None;
        }
        let ack = ext >> 6;
        if ack == 3 {
            return None;
        }
        d.insert("ack_requested".into(), json!(ack != 0));
        if ext & 0x20 != 0 {
            d.insert("destination".into(), json!(addr(frame.get(i..i + 3)?)));
            i += 3;
        }
        if ext & 0x10 != 0 {
            let s = frame.get(i..i + 4)?;
            d.insert(
                "signature".into(),
                json!(u32::from_le_bytes([s[0], s[1], s[2], s[3]])),
            );
            i += 4;
        }
    }
    let p = frame.get(i..)?;
    let kind = match ftype {
        0 => {
            if !p.is_empty() || !d.contains_key("destination") {
                return None;
            }
            "ack"
        }
        1 => {
            if p.len() < 11 || p.len() > 13 {
                return None;
            }
            put_position(&mut d, p)?;
            let w = u16::from_le_bytes([p[6], p[7]]);
            d.insert("online_tracking".into(), json!(w & 0x8000 != 0));
            let at = ((w >> 12) & 7) as usize;
            d.insert("aircraft_type".into(), json!(at));
            d.insert("aircraft_type_name".into(), json!(AIRCRAFT[at]));
            let alt = (w & 0x7FF) as f64 * if w & 0x800 != 0 { 4.0 } else { 1.0 };
            d.insert("altitude_m".into(), json!(alt));
            d.insert(
                "speed_kmh".into(),
                json!(round(scaled_u(p[8], 5.0) * 0.5, 1)),
            );
            d.insert(
                "climb_mps".into(),
                json!(round(scaled_s(p[9], 5.0) * 0.1, 1)),
            );
            d.insert(
                "heading_deg".into(),
                json!(round(p[10] as f64 * 360.0 / 256.0, 1)),
            );
            if let Some(&t) = p.get(11) {
                d.insert(
                    "turn_rate_dps".into(),
                    json!(round(scaled_s(t, 4.0) * 0.25, 2)),
                );
            }
            if let Some(&q) = p.get(12) {
                d.insert("qne_offset_m".into(), json!(scaled_s(q, 4.0)));
            }
            "tracking"
        }
        2 => {
            d.insert("name".into(), json!(text(p)?));
            "name"
        }
        3 => {
            let (&sub, rest) = p.split_first()?;
            d.insert("subtype".into(), json!(sub));
            d.insert("text".into(), json!(text(rest)?));
            "message"
        }
        4 => {
            let (&f, mut rest) = p.split_first()?;
            d.insert("internet_gateway".into(), json!(f & 0x80 != 0));
            d.insert("remote_config".into(), json!(f & 0x04 != 0));
            if f & 0x01 != 0 {
                rest = rest.get(1..)?;
            }
            // A position comes first unless the frame only advertises.
            if f & 0x7A != 0 || rest.len() >= 6 {
                put_position(&mut d, rest)?;
                rest = &rest[6..];
            }
            let mut take = |n: usize| -> Option<&[u8]> {
                let (a, b) = (rest.get(..n)?, rest.get(n..)?);
                rest = b;
                Some(a)
            };
            if f & 0x40 != 0 {
                d.insert(
                    "temperature_c".into(),
                    json!(take(1)?[0] as i8 as f64 * 0.5),
                );
            }
            if f & 0x20 != 0 {
                let w = take(3)?;
                d.insert(
                    "wind_heading_deg".into(),
                    json!(round(w[0] as f64 * 360.0 / 256.0, 1)),
                );
                d.insert(
                    "wind_speed_kmh".into(),
                    json!(round(scaled_u(w[1], 5.0) * 0.2, 1)),
                );
                d.insert(
                    "wind_gust_kmh".into(),
                    json!(round(scaled_u(w[2], 5.0) * 0.2, 1)),
                );
            }
            if f & 0x10 != 0 {
                d.insert(
                    "humidity_pct".into(),
                    json!(round(take(1)?[0] as f64 * 0.4, 1)),
                );
            }
            if f & 0x08 != 0 {
                let b = take(2)?;
                let v = u16::from_le_bytes([b[0], b[1]]) as f64;
                d.insert("pressure_hpa".into(), json!(round(v / 10.0 + 430.0, 1)));
            }
            if f & 0x02 != 0 {
                d.insert(
                    "battery_pct".into(),
                    json!(round((take(1)?[0] & 0x0F) as f64 * 100.0 / 15.0, 0)),
                );
            }
            "service"
        }
        5 => {
            d.insert("payload_hex".into(), json!(hex(p)));
            "landmark"
        }
        7 => {
            if p.len() != 7 {
                return None;
            }
            put_position(&mut d, p)?;
            let t = p[6] >> 4;
            d.insert("ground_type".into(), json!(t));
            let name = match t {
                0 => "other",
                1 => "walking",
                2 => "vehicle",
                3 => "bike",
                4 => "boat",
                8 => "need_ride",
                9 => "landed_well",
                12 => "need_technical_support",
                13 => "need_medical_help",
                14 => "distress_call",
                15 => "distress_call_automatic",
                _ => "unknown",
            };
            d.insert("ground_type_name".into(), json!(name));
            d.insert("online_tracking".into(), json!(p[6] & 1 != 0));
            "ground_tracking"
        }
        8 => {
            let b = p.get(0..3)?;
            d.insert("device_type".into(), json!(b[0]));
            build_date(&mut d, u16::from_le_bytes([b[1], b[2]]));
            "hw_info"
        }
        9 => {
            if p.len() != 11 {
                return None;
            }
            put_position(&mut d, p)?;
            let w = u16::from_le_bytes([p[6], p[7]]);
            d.insert("confidence".into(), json!(((w >> 12) & 7) as f64 / 7.0));
            let alt = (w & 0x7FF) as f64 * if w & 0x800 != 0 { 4.0 } else { 1.0 };
            d.insert("altitude_m".into(), json!(alt));
            d.insert(
                "climb_mps".into(),
                json!(round(scaled_s(p[8], 5.0) * 0.1, 1)),
            );
            d.insert(
                "wind_speed_kmh".into(),
                json!(round(scaled_u(p[9], 5.0) * 0.5, 1)),
            );
            d.insert(
                "wind_heading_deg".into(),
                json!(round(p[10] as f64 * 360.0 / 256.0, 1)),
            );
            "thermal"
        }
        0x0A => {
            let (&f, mut rest) = p.split_first()?;
            if f & 0x01 != 0 {
                rest = rest.get(1..)?;
            }
            if f & 0x40 != 0 {
                let b = rest.get(0..3)?;
                d.insert("device_type".into(), json!(b[0]));
                build_date(&mut d, u16::from_le_bytes([b[1], b[2]]));
                rest = &rest[3..];
            }
            if f & 0x20 != 0 {
                let b = rest.get(0..3)?;
                let icao = (b[0] as u32) | (b[1] as u32) << 8 | (b[2] as u32) << 16;
                d.insert("icao".into(), json!(format!("{icao:06X}")));
                rest = &rest[3..];
            }
            if f & 0x10 != 0 {
                let b = rest.get(0..2)?;
                d.insert("uptime_min".into(), json!(u16::from_le_bytes([b[0], b[1]])));
                rest = &rest[2..];
            }
            if f & 0x08 != 0 {
                let b = rest.get(0..4)?;
                d.insert("rssi_dbm".into(), json!(b[0] as i32 - 50 - 50));
                d.insert("rssi_of".into(), json!(addr(&b[1..4])));
            }
            "hw_info"
        }
        // 6 is remote configuration (in development); others are unused.
        _ => return None,
    };
    d.insert("type".into(), json!(ftype));
    Some(Decoded {
        kind: kind.into(),
        details: Value::Object(d),
    })
}

fn build_date(d: &mut Map<String, Value>, w: u16) {
    let year = 2019 + ((w >> 9) & 0x3F);
    let month = (w >> 5) & 0x0F;
    let day = w & 0x1F;
    d.insert(
        "firmware_date".into(),
        json!(format!("{year:04}-{month:02}-{day:02}")),
    );
    d.insert("firmware_experimental".into(), json!(w & 0x8000 != 0));
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Encode a tracking frame (tests and the synthetic capture generator).
#[allow(clippy::too_many_arguments)]
pub fn encode_tracking(
    manufacturer: u8,
    id: u16,
    lat: f64,
    lon: f64,
    aircraft: u8,
    alt_m: u16,
    speed_kmh: f64,
    climb_mps: f64,
    heading_deg: f64,
) -> Vec<u8> {
    let mut f = vec![0x01, manufacturer];
    f.extend_from_slice(&id.to_le_bytes());
    let la = (lat * 93206.0).round() as i32;
    let lo = (lon * 46603.0).round() as i32;
    f.extend_from_slice(&la.to_le_bytes()[..3]);
    f.extend_from_slice(&lo.to_le_bytes()[..3]);
    let (alt, alt_scale) = if alt_m > 0x7FF {
        ((alt_m / 4).min(0x7FF), 0x800)
    } else {
        (alt_m, 0)
    };
    let w: u16 = 0x8000 | ((aircraft as u16 & 7) << 12) | alt_scale | alt;
    f.extend_from_slice(&w.to_le_bytes());
    let sp = (speed_kmh * 2.0).round() as i32;
    f.push(if sp > 127 {
        0x80 | ((sp / 5).min(127) as u8)
    } else {
        sp as u8
    });
    let cl = (climb_mps * 10.0).round() as i32;
    f.push(if (-64..=63).contains(&cl) {
        (cl as u8) & 0x7F
    } else {
        0x80 | (((cl / 5).clamp(-64, 63)) as u8 & 0x7F)
    });
    f.push(((heading_deg.rem_euclid(360.0)) * 256.0 / 360.0).round() as u32 as u8);
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracking_round_trip() {
        let f = encode_tracking(0x07, 0x1234, 46.5183, 6.5666, 1, 1850, 36.5, -1.4, 271.0);
        let d = decode(&f).unwrap();
        assert_eq!(d.kind, "tracking");
        let v = &d.details;
        assert_eq!(v["address"], "07:1234");
        assert_eq!(v["manufacturer"], "SoftRF");
        assert_eq!(v["aircraft_type_name"], "paraglider");
        assert!((v["lat"].as_f64().unwrap() - 46.5183).abs() < 2e-5);
        assert!((v["lon"].as_f64().unwrap() - 6.5666).abs() < 3e-5);
        // 1850 m fits the 11-bit field unscaled (the x4 scale starts above 2047 m).
        assert_eq!(v["altitude_m"], 1850.0);
        assert_eq!(v["speed_kmh"], 36.5);
        assert_eq!(v["climb_mps"], -1.4);
        assert!((v["heading_deg"].as_f64().unwrap() - 270.7).abs() < 0.8);
    }

    #[test]
    fn spec_scalings() {
        // Altitude word: online, type 4 (glider), x4 scale, 0x7FF.
        let mut f = vec![0x01, 0x01, 0x01, 0x00];
        f.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        f.extend_from_slice(&0xCFFFu16.to_le_bytes());
        f.extend_from_slice(&[0xFF, 0xC0, 0x40]);
        let d = decode(&f).unwrap().details;
        assert_eq!(d["aircraft_type_name"], "glider");
        assert_eq!(d["altitude_m"], 8188.0);
        // Speed 127 x5 x0.5 = 317.5 km/h (the spec's maximum).
        assert_eq!(d["speed_kmh"], 317.5);
        // Climb 0x40 = -64, x5, x0.1 = -32 m/s.
        assert_eq!(d["climb_mps"], -32.0);
        assert_eq!(d["heading_deg"], 90.0);
    }

    #[test]
    fn name_message_service_ground() {
        let mut n = vec![0x02, 0xFC, 0x34, 0x12];
        n.extend_from_slice(b"Kevin E");
        assert_eq!(decode(&n).unwrap().details["name"], "Kevin E");

        let mut m = vec![0x03, 0xFC, 0x34, 0x12, 0x00];
        m.extend_from_slice(b"landed ok");
        assert_eq!(decode(&m).unwrap().details["text"], "landed ok");

        // Service: temperature + wind + pressure, with a position.
        let mut s = vec![0x04, 0x01, 0x01, 0x00, 0x40 | 0x20 | 0x08];
        s.extend_from_slice(&[0; 6]);
        s.push(0xF6); // -5 * 0.5 = -5.0 C
        s.extend_from_slice(&[64, 50, 0x80 | 20]);
        s.extend_from_slice(&5830u16.to_le_bytes()); // 1013.0 hPa
        let d = decode(&s).unwrap().details;
        assert_eq!(d["temperature_c"], -5.0);
        assert_eq!(d["wind_heading_deg"], 90.0);
        assert_eq!(d["wind_speed_kmh"], 10.0);
        assert_eq!(d["wind_gust_kmh"], 20.0);
        assert_eq!(d["pressure_hpa"], 1013.0);

        let mut g = vec![0x07, 0xFC, 0x34, 0x12];
        g.extend_from_slice(&[0; 6]);
        g.push(0xE1);
        let d = decode(&g).unwrap();
        assert_eq!(d.kind, "ground_tracking");
        assert_eq!(d.details["ground_type_name"], "distress_call");
    }

    #[test]
    fn rejects_non_fanet() {
        assert!(decode(&[0x01, 0x00, 0x01, 0x02]).is_none()); // reserved manufacturer
        assert!(decode(&[0x06, 0x01, 0x01, 0x00, 1, 2, 3]).is_none()); // type 6
        assert!(decode(&[0x02, 0x01, 0x01, 0x00, 0x01, 0x02]).is_none()); // control chars
    }
}
