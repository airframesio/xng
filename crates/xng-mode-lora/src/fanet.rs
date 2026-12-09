//! FANET (Flying Ad-hoc Network) frame decoder.
//!
//! FANET rides on LoRa (SF7, sync word 0xF1; 250 kHz at 868.2 MHz in
//! Europe, 500 kHz at 920.8 MHz in the Americas/Oceania) and is spoken by
//! paraglider/hang-glider instruments, UAV trackers, weather stations and
//! ground stations. Every frame type of the public specification is
//! decoded here: ACK, tracking, name, message, service (weather),
//! landmarks, remote configuration, ground tracking, both hardware-info
//! formats and thermals. See PROVENANCE.md for the sources.

use serde_json::{json, Map, Value};

/// LoRa sync word FANET uses (SX127x register value; 0xF4 0x14 on SX126x).
pub const SYNC_WORD: u8 = 0xF1;

// Channel plan and the tracking encoder shared with the ADS-L path.
pub use crate::fanet_adsl::{channel_for, encode_tracking, EU_BW_HZ, EU_FREQ_HZ, SF, US_BW_HZ, US_FREQ_HZ};

/// Frame type numbers.
pub mod frame_type {
    pub const ACK: u8 = 0;
    pub const TRACKING: u8 = 1;
    pub const NAME: u8 = 2;
    pub const MESSAGE: u8 = 3;
    pub const SERVICE: u8 = 4;
    pub const LANDMARKS: u8 = 5;
    pub const REMOTE_CONFIG: u8 = 6;
    pub const GROUND_TRACKING: u8 = 7;
    pub const HW_INFO_OLD: u8 = 8;
    pub const THERMAL: u8 = 9;
    pub const HW_INFO: u8 = 0x0A;
}

/// A decoded FANET frame.
#[derive(Debug, Clone)]
pub struct Decoded {
    /// `tracking`, `ground_tracking`, `name`, `message`, `service`,
    /// `landmarks`, `remote_config`, `hw_info`, `thermal`, `ack` or
    /// `type_N` for a type the specification does not define.
    pub kind: String,
    pub details: Value,
}

/// A FANET address: one manufacturer byte and a 16-bit device id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Address {
    pub manufacturer: u8,
    pub id: u16,
}

impl Address {
    /// `MMIIII` in hex, the form OGN and the instruments display
    /// (`1103CE` = FANET+ device 03CE).
    pub fn hex(&self) -> String {
        format!("{:02X}{:04X}", self.manufacturer, self.id)
    }

    /// Reserved or multicast values a device can not own.
    pub fn is_device(&self) -> bool {
        !matches!(self.manufacturer, 0x00 | 0xFE | 0xFF) && !matches!(self.id, 0x0000 | 0xFFFF)
    }
}

/// The MAC header of a frame and where its payload starts.
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    pub frame_type: u8,
    pub forward: bool,
    pub source: Address,
    pub extended: bool,
    /// 0 none, 1 requested, 2 requested via forward, 3 reserved.
    pub ack: u8,
    pub destination: Option<Address>,
    pub signature: Option<u32>,
    pub geo_forwarded: bool,
    /// Reserved low bits of the extended header (0 today).
    pub ext_reserved: u8,
    pub payload_offset: usize,
}

/// Parse the MAC header. `None` when the frame is too short for the
/// fields its own flags announce.
pub fn parse_header(frame: &[u8]) -> Option<Header> {
    if frame.len() < 4 {
        return None;
    }
    let mut h = Header {
        frame_type: frame[0] & 0x3F,
        forward: frame[0] & 0x40 != 0,
        source: Address {
            manufacturer: frame[1],
            id: u16::from_le_bytes([frame[2], frame[3]]),
        },
        extended: frame[0] & 0x80 != 0,
        ack: 0,
        destination: None,
        signature: None,
        geo_forwarded: false,
        ext_reserved: 0,
        payload_offset: 4,
    };
    if h.extended {
        let e = *frame.get(4)?;
        h.payload_offset = 5;
        h.ack = e >> 6;
        h.geo_forwarded = e & 0x08 != 0;
        h.ext_reserved = e & 0x07;
        if e & 0x20 != 0 {
            let d = frame.get(5..8)?;
            h.destination = Some(Address {
                manufacturer: d[0],
                id: u16::from_le_bytes([d[1], d[2]]),
            });
            h.payload_offset += 3;
        }
        if e & 0x10 != 0 {
            let s = frame.get(h.payload_offset..h.payload_offset + 4)?;
            h.signature = Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
            h.payload_offset += 4;
        }
    }
    Some(h)
}

/// Manufacturer name for an address prefix, from the specification's list.
pub fn manufacturer_name(id: u8) -> Option<&'static str> {
    Some(match id {
        0x01 => "Skytraxx",
        0x03 => "BitBroker.eu",
        0x04 => "AirWhere",
        0x05 => "Windline",
        0x06 => "Burnair.ch",
        0x07 => "SoftRF",
        0x08 => "GXAirCom",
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
        0xFA => "Various",
        0xFB => "Espressif base station",
        0xFC | 0xFD => "Unregistered",
        0xFE => "Multicast",
        _ => return None,
    })
}

/// Aircraft type of a tracking frame (3 bits).
pub fn aircraft_type_name(t: u8) -> &'static str {
    match t & 7 {
        1 => "paraglider",
        2 => "hangglider",
        3 => "balloon",
        4 => "glider",
        5 => "powered_aircraft",
        6 => "helicopter",
        7 => "uav",
        _ => "other",
    }
}

/// State of a ground-tracking frame (4 bits).
pub fn ground_type_name(t: u8) -> &'static str {
    match t & 0x0F {
        0 => "other",
        1 => "walking",
        2 => "vehicle",
        3 => "bike",
        4 => "boot",
        8 => "need_a_ride",
        9 => "landed_well",
        12 => "need_technical_support",
        13 => "need_medical_help",
        14 => "distress_call",
        15 => "distress_call_auto",
        _ => "reserved",
    }
}

/// Ground states that ask for help (shown as alerts).
pub fn ground_type_is_distress(t: u8) -> bool {
    matches!(t & 0x0F, 13..=15)
}

fn landmark_subtype_name(t: u8) -> &'static str {
    match t {
        0 => "text",
        1 => "line",
        2 => "arrow",
        3 => "area",
        4 => "area_filled",
        5 => "circle",
        6 => "circle_filled",
        7 => "line_3d",
        8 => "area_3d",
        9 => "cylinder_3d",
        _ => "reserved",
    }
}

fn landmark_layer_name(l: u8) -> &'static str {
    match l {
        0 => "info",
        1 => "warning",
        2 => "keep_out",
        3 => "touch_down",
        4 => "no_airspace_warn_zone",
        15 => "dont_care",
        _ => "reserved",
    }
}

/// Device name for a hardware-info device type, which is specific to the
/// manufacturer byte of the sender.
pub fn device_name(manufacturer: u8, device: u8) -> Option<&'static str> {
    Some(match (manufacturer, device) {
        (0x01, 0x01) => "Skytraxx wind station",
        (0x06, 0x01) => "Burnair base station WiFi",
        (0x11, 0x01) => "Skytraxx 3.0",
        (0x11, 0x02) => "Skytraxx 2.1",
        (0x11, 0x03) => "Skytraxx Beacon",
        (0x11, 0x04) => "Skytraxx 4.0",
        (0x11, 0x05) => "Skytraxx 5",
        (0x11, 0x06) => "Skytraxx 5mini",
        (0x11, 0x07) => "Skytraxx SIX",
        (0x11, 0x10) => "Naviter Oudie 5",
        (0x11, 0x11) => "Naviter Blade",
        (0x11, 0x12) => "Naviter Oudie N",
        (0x11, 0x20) => "Skybean Strato",
        (0xFB, 0x01) => "Skytraxx WiFi base station",
        _ => return None,
    })
}

fn round(v: f64, places: i32) -> f64 {
    let k = 10f64.powi(places);
    (v * k).round() / k
}

fn i24(b: &[u8]) -> i32 {
    (i32::from_le_bytes([b[0], b[1], b[2], 0]) << 8) >> 8
}

/// Absolute position: 24-bit little-endian two's complement, latitude in
/// 1/93206 degree and longitude in 1/46603 degree.
pub fn absolute_position(b: &[u8]) -> Option<(f64, f64)> {
    let b = b.get(..6)?;
    Some((i24(&b[0..3]) as f64 / 93206.0, i24(&b[3..6]) as f64 / 46603.0))
}

/// Encode an absolute position (the inverse of [`absolute_position`]).
pub fn encode_absolute_position(lat: f64, lon: f64) -> [u8; 6] {
    let la = ((lat * 93206.0).round() as i32).to_le_bytes();
    let lo = ((lon * 46603.0).round() as i32).to_le_bytes();
    [la[0], la[1], la[2], lo[0], lo[1], lo[2]]
}

/// Sign-extend a 7-bit two's complement value.
fn s7(b: u8) -> i32 {
    (((b & 0x7F) << 1) as i8 >> 1) as i32
}

/// A 7-bit unsigned value with a scale bit in bit 7.
fn scaled_u7(b: u8, scale: f64, unit: f64) -> f64 {
    let v = (b & 0x7F) as f64;
    (if b & 0x80 != 0 { v * scale } else { v }) * unit
}

/// A 7-bit signed value with a scale bit in bit 7.
fn scaled_s7(b: u8, scale: f64, unit: f64) -> f64 {
    let v = s7(b) as f64;
    (if b & 0x80 != 0 { v * scale } else { v }) * unit
}

/// Altitude byte used by landmarks and remote configuration:
/// (signed byte + 109) x 25 m.
fn altitude_25m(b: u8) -> i32 {
    (b as i8 as i32 + 109) * 25
}

fn heading(b: u8) -> f64 {
    round(b as f64 * 360.0 / 256.0, 1)
}

/// Text of a name or message: bytes up to the first NUL. Instruments send
/// ISO 8859-1 as often as UTF-8, so bytes that are not valid UTF-8 are read
/// as Latin-1 instead of being replaced.
fn text(b: &[u8]) -> String {
    let b = &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())];
    let s = match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => b.iter().map(|&c| c as char).collect(),
    };
    s.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn put_position(o: &mut Map<String, Value>, b: &[u8]) -> bool {
    let Some((lat, lon)) = absolute_position(b) else {
        return false;
    };
    o.insert("lat".into(), json!(round(lat, 5)));
    o.insert("lon".into(), json!(round(lon, 5)));
    // A value outside the globe is a corrupt or non-conforming frame.
    if lat.abs() > 90.0 || lon.abs() > 180.0 {
        o.insert("position_valid".into(), json!(false));
    }
    true
}

fn truncated(o: &mut Map<String, Value>, p: &[u8]) {
    o.insert("error".into(), json!("truncated"));
    o.insert("payload_hex".into(), json!(hex(p)));
}

fn tracking(o: &mut Map<String, Value>, p: &[u8]) {
    if p.len() < 11 || !put_position(o, p) {
        return truncated(o, p);
    }
    let t = u16::from_le_bytes([p[6], p[7]]);
    let ac = ((t >> 12) & 7) as u8;
    let alt = (t & 0x7FF) as u32 * if t & 0x800 != 0 { 4 } else { 1 };
    o.insert("online_tracking".into(), json!(t & 0x8000 != 0));
    o.insert("aircraft_type".into(), json!(aircraft_type_name(ac)));
    o.insert("aircraft_type_id".into(), json!(ac));
    o.insert("alt_m".into(), json!(alt));
    o.insert("speed_kmh".into(), json!(scaled_u7(p[8], 5.0, 0.5)));
    o.insert("climb_ms".into(), json!(round(scaled_s7(p[9], 5.0, 0.1), 1)));
    o.insert("heading_deg".into(), json!(heading(p[10])));
    if let Some(&b) = p.get(11) {
        o.insert("turn_rate_dps".into(), json!(scaled_s7(b, 4.0, 0.25)));
    }
    if let Some(&b) = p.get(12) {
        let q = scaled_s7(b, 4.0, 1.0);
        o.insert("qne_offset_m".into(), json!(q));
        o.insert("alt_qne_m".into(), json!(alt as f64 + q));
    }
}

fn ground_tracking(o: &mut Map<String, Value>, p: &[u8]) {
    if p.len() < 7 || !put_position(o, p) {
        return truncated(o, p);
    }
    let t = p[6] >> 4;
    o.insert("ground_type".into(), json!(ground_type_name(t)));
    o.insert("ground_type_id".into(), json!(t));
    o.insert("online_tracking".into(), json!(p[6] & 1 != 0));
    if ground_type_is_distress(t) {
        o.insert("distress".into(), json!(true));
    }
}

fn service(o: &mut Map<String, Value>, p: &[u8]) {
    let Some(&h) = p.first() else {
        return truncated(o, p);
    };
    o.insert("internet_gateway".into(), json!(h & 0x80 != 0));
    o.insert("remote_config_support".into(), json!(h & 0x04 != 0));
    let mut i = 1;
    if h & 0x01 != 0 {
        let Some(&e) = p.get(1) else {
            return truncated(o, p);
        };
        o.insert("extended_header".into(), json!(e));
        i = 2;
    }
    // Field lengths for header bits 6, 5, 4, 3 and 1, in transmit order.
    let extras: usize = [(0x40, 1), (0x20, 3), (0x10, 1), (0x08, 2), (0x02, 1)]
        .iter()
        .filter(|(bit, _)| h & bit != 0)
        .map(|(_, n)| n)
        .sum();
    let rest = &p[i..];
    // A frame that only advertises the gateway or remote configuration
    // flags may leave the position out; measurements always follow one.
    if extras == 0 && rest.len() < 6 {
        if !rest.is_empty() {
            truncated(o, p);
        }
        return;
    }
    if rest.len() < 6 + extras || !put_position(o, rest) {
        return truncated(o, p);
    }
    let mut d = &rest[6..];
    let mut take = |n: usize| {
        let (a, b) = d.split_at(n);
        d = b;
        a
    };
    if h & 0x40 != 0 {
        o.insert("temperature_c".into(), json!(take(1)[0] as i8 as f64 * 0.5));
    }
    if h & 0x20 != 0 {
        let w = take(3);
        o.insert("wind_heading_deg".into(), json!(heading(w[0])));
        o.insert("wind_speed_kmh".into(), json!(round(scaled_u7(w[1], 5.0, 0.2), 1)));
        o.insert("wind_gust_kmh".into(), json!(round(scaled_u7(w[2], 5.0, 0.2), 1)));
    }
    if h & 0x10 != 0 {
        o.insert("humidity_pct".into(), json!(round(take(1)[0] as f64 * 0.4, 1)));
    }
    if h & 0x08 != 0 {
        let b = take(2);
        let v = u16::from_le_bytes([b[0], b[1]]) as f64 / 10.0 + 430.0;
        o.insert("pressure_hpa".into(), json!(round(v, 1)));
    }
    if h & 0x02 != 0 {
        let v = (take(1)[0] & 0x0F) as f64 * 100.0 / 15.0;
        o.insert("battery_pct".into(), json!(round(v, 0)));
    }
}

/// Decompress one 16-bit landmark coordinate relative to `reference`
/// degrees: bit 15 is the parity of the rounded degree, the low 15 bits a
/// signed fraction of a degree.
pub fn decompress_coordinate(raw: u16, reference: f64) -> f64 {
    let odd = raw & 0x8000 != 0;
    let frac = (((raw & 0x7FFF) << 1) as i16 >> 1) as f64 / 32767.0;
    let mut base = reference.round();
    if ((base as i64) & 1 != 0) != odd {
        // The target lies in a neighboring degree cell: pick the side the
        // fraction points to.
        if frac > reference - base {
            base -= 1.0;
        } else {
            base += 1.0;
        }
    }
    base + frac
}

/// Compress a coordinate (used by the test and corpus generators).
pub fn compress_coordinate(deg: f64) -> u16 {
    let r = deg.round();
    let frac = (((deg - r) * 32767.0) as i32).clamp(-16383, 16383);
    (frac as u16 & 0x7FFF) | (((r as i64 & 1) as u16) << 15)
}

/// Cursor over a list of landmark positions: the first is absolute, the
/// rest are compressed against the one before.
struct Positions {
    last: Option<(f64, f64)>,
}

impl Positions {
    fn next(&mut self, d: &mut &[u8]) -> Option<(f64, f64)> {
        let pos = match self.last {
            None => {
                let p = absolute_position(d)?;
                *d = &d[6..];
                p
            }
            Some((lat, lon)) => {
                let b = d.get(..4)?;
                let p = (
                    decompress_coordinate(u16::from_le_bytes([b[0], b[1]]), lat),
                    decompress_coordinate(u16::from_le_bytes([b[2], b[3]]), lon),
                );
                *d = &d[4..];
                p
            }
        };
        self.last = Some(pos);
        Some(pos)
    }
}

fn wind_sectors(b: u8) -> Vec<&'static str> {
    ["N", "NE", "E", "SE", "S", "SW", "W", "NW"]
        .iter()
        .enumerate()
        .filter(|(i, _)| b & (1 << i) != 0)
        .map(|(_, s)| *s)
        .collect()
}

fn radius_m(b: u8) -> f64 {
    scaled_u7(b, 8.0, 50.0)
}

/// Shape elements shared by landmarks (subtypes 1..9) and the geofence of
/// remote configuration (a 3D area).
fn shape(o: &mut Map<String, Value>, subtype: u8, mut d: &[u8]) {
    let mut pts = Vec::new();
    let mut ps = Positions { last: None };
    let pt = |lat: f64, lon: f64| json!({ "lat": round(lat, 5), "lon": round(lon, 5) });
    match subtype {
        1..=4 => {
            while let Some((lat, lon)) = ps.next(&mut d) {
                pts.push(pt(lat, lon));
            }
        }
        5 | 6 => {
            while let Some((lat, lon)) = ps.next(&mut d) {
                let Some((&r, rest)) = d.split_first() else { break };
                d = rest;
                let mut e = pt(lat, lon);
                e["radius_m"] = json!(radius_m(r));
                pts.push(e);
            }
        }
        7 => {
            while let Some((lat, lon)) = ps.next(&mut d) {
                let Some((&a, rest)) = d.split_first() else { break };
                d = rest;
                let mut e = pt(lat, lon);
                e["alt_m"] = json!(altitude_25m(a));
                pts.push(e);
            }
        }
        8 => {
            if d.len() >= 2 {
                o.insert("alt_bottom_m".into(), json!(altitude_25m(d[0])));
                o.insert("alt_top_m".into(), json!(altitude_25m(d[1])));
                d = &d[2..];
                while let Some((lat, lon)) = ps.next(&mut d) {
                    pts.push(pt(lat, lon));
                }
            }
        }
        9 => {
            // Positions with radius first, then one bottom/top pair.
            while d.len() > 2 {
                let Some((lat, lon)) = ps.next(&mut d) else { break };
                let Some((&r, rest)) = d.split_first() else { break };
                d = rest;
                let mut e = pt(lat, lon);
                e["radius_m"] = json!(radius_m(r));
                pts.push(e);
            }
            if d.len() >= 2 {
                o.insert("alt_bottom_m".into(), json!(altitude_25m(d[0])));
                o.insert("alt_top_m".into(), json!(altitude_25m(d[1])));
                d = &d[2..];
            }
        }
        _ => {}
    }
    o.insert("points".into(), json!(pts));
    if !d.is_empty() {
        o.insert("trailing_hex".into(), json!(hex(d)));
    }
}

fn landmarks(o: &mut Map<String, Value>, p: &[u8]) {
    if p.len() < 2 {
        return truncated(o, p);
    }
    let ttl = p[0] >> 4;
    let steps = ((ttl & 7) as u32) * if ttl & 8 != 0 { 6 } else { 1 } + 1;
    let subtype = p[0] & 0x0F;
    o.insert("ttl_min".into(), json!(steps * 10));
    o.insert("subtype".into(), json!(landmark_subtype_name(subtype)));
    o.insert("subtype_id".into(), json!(subtype));
    o.insert("layer".into(), json!(landmark_layer_name(p[1] & 0x0F)));
    o.insert("layer_id".into(), json!(p[1] & 0x0F));
    let mut d = &p[2..];
    if p[1] & 0x10 != 0 {
        let Some((&w, rest)) = d.split_first() else {
            return truncated(o, p);
        };
        o.insert("wind_sectors".into(), json!(wind_sectors(w)));
        d = rest;
    }
    if subtype == 0 {
        if !put_position(o, d) {
            return truncated(o, p);
        }
        o.insert("text".into(), json!(text(&d[6..])));
    } else {
        shape(o, subtype, d);
    }
}

fn remote_config(o: &mut Map<String, Value>, p: &[u8]) {
    let Some(&st) = p.first() else {
        return truncated(o, p);
    };
    o.insert("subtype_id".into(), json!(st));
    let d = &p[1..];
    match st {
        0 => {
            o.insert("subtype".into(), json!("acknowledge"));
            if let Some(&a) = d.first() {
                o.insert("acknowledged_subtype".into(), json!(a));
            }
        }
        1 => {
            o.insert("subtype".into(), json!("request"));
            if let Some(&a) = d.first() {
                o.insert("requested_subtype".into(), json!(a));
            }
        }
        2 => {
            o.insert("subtype".into(), json!("position"));
            if d.is_empty() {
                o.insert("removed".into(), json!(true));
            } else if d.len() < 8 || !put_position(o, d) {
                truncated(o, p);
            } else {
                o.insert("alt_m".into(), json!(altitude_25m(d[6])));
                o.insert("heading_deg".into(), json!(heading(d[7])));
            }
        }
        4..=8 => {
            o.insert("subtype".into(), json!("geofence"));
            o.insert("slot".into(), json!(st - 4));
            if d.is_empty() {
                o.insert("removed".into(), json!(true));
            } else {
                shape(o, 8, d);
            }
        }
        9..=33 => {
            o.insert("subtype".into(), json!("broadcast_reply"));
            o.insert("slot".into(), json!(st - 9));
            o.insert("volatile".into(), json!(st - 9 >= 12));
            if d.len() < 2 {
                o.insert("removed".into(), json!(true));
            } else {
                o.insert("wind_sectors".into(), json!(wind_sectors(d[0])));
                o.insert("reply_type".into(), json!(d[1] & 0x3F));
                o.insert("reply_forward".into(), json!(d[1] & 0x40 != 0));
                o.insert("reply_payload_hex".into(), json!(hex(&d[2..])));
                if d[1] & 0x3F == frame_type::NAME {
                    o.insert("reply_name".into(), json!(text(&d[2..])));
                }
            }
        }
        _ => {
            o.insert("subtype".into(), json!("reserved"));
            o.insert("payload_hex".into(), json!(hex(d)));
        }
    }
}

/// Firmware build date word: bit 15 experimental, then year from 2019,
/// month and day.
fn build_date(o: &mut Map<String, Value>, w: u16) {
    let (y, m, d) = (2019 + ((w >> 9) & 0x3F), (w >> 5) & 0x0F, w & 0x1F);
    o.insert("firmware_build".into(), json!(format!("{y:04}-{m:02}-{d:02}")));
    o.insert("firmware_experimental".into(), json!(w & 0x8000 != 0));
}

fn device(o: &mut Map<String, Value>, manufacturer: u8, dev: u8) {
    o.insert("device_type_id".into(), json!(dev));
    if let Some(n) = device_name(manufacturer, dev) {
        o.insert("device_type".into(), json!(n));
    }
}

fn hw_info_old(o: &mut Map<String, Value>, p: &[u8], manufacturer: u8) {
    o.insert("format".into(), json!("type8"));
    let Some(&dev) = p.first() else {
        return truncated(o, p);
    };
    if dev == 0 && p.len() == 1 {
        o.insert("pull_request".into(), json!(true));
        return;
    }
    device(o, manufacturer, dev);
    if p.len() < 3 {
        return truncated(o, p);
    }
    build_date(o, u16::from_le_bytes([p[1], p[2]]));
    if p.len() >= 5 {
        let v = u16::from_le_bytes([p[3], p[4]]);
        o.insert("uptime_min".into(), json!((v >> 4) as f64 * 0.5));
    }
    if p.len() > 5 {
        o.insert("extra_hex".into(), json!(hex(&p[5..])));
    }
}

fn hw_info(o: &mut Map<String, Value>, p: &[u8], manufacturer: u8) {
    let Some(&h) = p.first() else {
        return truncated(o, p);
    };
    if h & 0x80 != 0 {
        // A ping: the remaining header bits name the fields asked for.
        o.insert("ping_request".into(), json!(true));
        let wanted: Vec<&str> = [(0x40, "hardware"), (0x20, "icao"), (0x10, "uptime"), (0x08, "rssi")]
            .iter()
            .filter(|(b, _)| h & b != 0)
            .map(|(_, n)| *n)
            .collect();
        o.insert("requested".into(), json!(wanted));
        return;
    }
    let mut d = &p[1..];
    macro_rules! take {
        ($n:expr) => {{
            if d.len() < $n {
                return truncated(o, p);
            }
            let (a, b) = d.split_at($n);
            d = b;
            a
        }};
    }
    if h & 0x01 != 0 {
        o.insert("extended_header".into(), json!(take!(1)[0]));
    }
    if h & 0x40 != 0 {
        let b = take!(3);
        device(o, manufacturer, b[0]);
        build_date(o, u16::from_le_bytes([b[1], b[2]]));
    }
    if h & 0x20 != 0 {
        let b = take!(3);
        // Sent in the same little-endian order as every other field.
        o.insert("icao".into(), json!(format!("{:02X}{:02X}{:02X}", b[2], b[1], b[0])));
    }
    if h & 0x10 != 0 {
        let b = take!(2);
        o.insert("uptime_min".into(), json!(u16::from_le_bytes([b[0], b[1]])));
    }
    if h & 0x08 != 0 {
        let b = take!(4);
        o.insert("rx_rssi_dbm".into(), json!(-(b[0] as i32) - 50));
        let a = Address { manufacturer: b[1], id: u16::from_le_bytes([b[2], b[3]]) };
        o.insert("rx_rssi_of".into(), json!(a.hex()));
    }
    if !d.is_empty() {
        o.insert("extra_hex".into(), json!(hex(d)));
    }
}

fn thermal(o: &mut Map<String, Value>, p: &[u8]) {
    if p.len() < 11 || !put_position(o, p) {
        return truncated(o, p);
    }
    let t = u16::from_le_bytes([p[6], p[7]]);
    let alt = (t & 0x7FF) as u32 * if t & 0x800 != 0 { 4 } else { 1 };
    o.insert("alt_m".into(), json!(alt));
    o.insert("confidence_pct".into(), json!(round(((t >> 12) & 7) as f64 * 100.0 / 7.0, 0)));
    o.insert("climb_ms".into(), json!(round(scaled_s7(p[8], 5.0, 0.1), 1)));
    o.insert("wind_speed_kmh".into(), json!(scaled_u7(p[9], 5.0, 0.5)));
    o.insert("wind_heading_deg".into(), json!(heading(p[10])));
}

/// Decode one FANET frame (a LoRa payload received with sync word 0xF1).
/// `None` when the frame is shorter than its own header.
pub fn decode(frame: &[u8]) -> Option<Decoded> {
    let h = parse_header(frame)?;
    let p = &frame[h.payload_offset..];
    let mut o = Map::new();
    o.insert("type".into(), json!(h.frame_type));
    o.insert("address".into(), json!(h.source.hex()));
    o.insert("manufacturer_id".into(), json!(h.source.manufacturer));
    if let Some(n) = manufacturer_name(h.source.manufacturer) {
        o.insert("manufacturer".into(), json!(n));
    }
    if !h.source.is_device() {
        o.insert("address_reserved".into(), json!(true));
    }
    o.insert("forward".into(), json!(h.forward));
    if h.extended {
        o.insert("ack_request".into(), json!(["none", "requested", "requested_via_forward", "reserved"][h.ack as usize]));
        if h.geo_forwarded {
            o.insert("geo_forwarded".into(), json!(true));
        }
        if h.ext_reserved != 0 {
            o.insert("ext_reserved".into(), json!(h.ext_reserved));
        }
    }
    if let Some(d) = h.destination {
        o.insert("to".into(), json!(d.hex()));
        if d.manufacturer == 0xFE {
            o.insert("multicast".into(), json!(true));
        }
    }
    if let Some(s) = h.signature {
        o.insert("signature".into(), json!(format!("{s:08x}")));
    }
    let kind = match h.frame_type {
        frame_type::ACK => "ack".to_string(),
        frame_type::TRACKING => {
            tracking(&mut o, p);
            "tracking".into()
        }
        frame_type::NAME => {
            o.insert("name".into(), json!(text(p)));
            "name".into()
        }
        frame_type::MESSAGE => {
            if let Some((&sub, t)) = p.split_first() {
                o.insert("subheader".into(), json!(sub));
                o.insert("text".into(), json!(text(t)));
            } else {
                truncated(&mut o, p);
            }
            "message".into()
        }
        frame_type::SERVICE => {
            service(&mut o, p);
            "service".into()
        }
        frame_type::LANDMARKS => {
            landmarks(&mut o, p);
            "landmarks".into()
        }
        frame_type::REMOTE_CONFIG => {
            remote_config(&mut o, p);
            "remote_config".into()
        }
        frame_type::GROUND_TRACKING => {
            ground_tracking(&mut o, p);
            "ground_tracking".into()
        }
        frame_type::HW_INFO_OLD => {
            hw_info_old(&mut o, p, h.source.manufacturer);
            "hw_info".into()
        }
        frame_type::THERMAL => {
            thermal(&mut o, p);
            "thermal".into()
        }
        frame_type::HW_INFO => {
            hw_info(&mut o, p, h.source.manufacturer);
            "hw_info".into()
        }
        t => {
            o.insert("payload_hex".into(), json!(hex(p)));
            format!("type_{t}")
        }
    };
    Some(Decoded { kind, details: Value::Object(o) })
}

/// Builds frames for the tests, the IQ generator and the corpus. It
/// encodes what it is told to, including values a device would not send.
#[derive(Debug, Clone)]
pub struct FrameBuilder {
    pub frame_type: u8,
    pub source: Address,
    pub forward: bool,
    pub ack: u8,
    pub destination: Option<Address>,
    pub signature: Option<u32>,
    pub payload: Vec<u8>,
}

impl FrameBuilder {
    pub fn new(frame_type: u8, manufacturer: u8, id: u16) -> Self {
        Self {
            frame_type,
            source: Address { manufacturer, id },
            forward: false,
            ack: 0,
            destination: None,
            signature: None,
            payload: Vec::new(),
        }
    }

    pub fn payload(mut self, p: &[u8]) -> Self {
        self.payload = p.to_vec();
        self
    }

    pub fn to(mut self, manufacturer: u8, id: u16) -> Self {
        self.destination = Some(Address { manufacturer, id });
        self
    }

    pub fn build(&self) -> Vec<u8> {
        let ext = self.ack != 0 || self.destination.is_some() || self.signature.is_some();
        let mut f = vec![
            (ext as u8) << 7 | (self.forward as u8) << 6 | (self.frame_type & 0x3F),
            self.source.manufacturer,
        ];
        f.extend(self.source.id.to_le_bytes());
        if ext {
            f.push(
                (self.ack & 3) << 6
                    | (self.destination.is_some() as u8) << 5
                    | (self.signature.is_some() as u8) << 4,
            );
            if let Some(d) = self.destination {
                f.push(d.manufacturer);
                f.extend(d.id.to_le_bytes());
            }
            if let Some(s) = self.signature {
                f.extend(s.to_le_bytes());
            }
        }
        f.extend(&self.payload);
        f
    }
}

/// Rebuild a frame from a `#FNF` line, the receive report FANET serial
/// modules and ground stations print (Skytraxx module, GXAirCom):
/// `#FNF manufacturer,id,broadcast,signature,type,length,payload`, all in
/// hex. The line does not carry the forward bit or a unicast destination,
/// so the rebuilt frame is a broadcast from the same source.
pub fn frame_from_fnf(line: &str) -> Option<Vec<u8>> {
    let rest = line.trim().strip_prefix("#FNF")?.trim();
    let f: Vec<&str> = rest.split(',').map(str::trim).collect();
    if f.len() < 6 {
        return None;
    }
    let n = |s: &str| u32::from_str_radix(s, 16).ok();
    let mut b = FrameBuilder::new((n(f[4])? & 0x3F) as u8, n(f[0])? as u8, n(f[1])? as u16);
    b.signature = Some(n(f[3])?).filter(|s| *s != 0);
    let len = n(f[5])? as usize;
    let hex = f.get(6).copied().unwrap_or("");
    if hex.len() != len * 2 || !hex.is_ascii() {
        return None;
    }
    b.payload = (0..len).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()).collect::<Option<_>>()?;
    Some(b.build())
}

/// Parse one line of a frame log: a `#FNF` report or the frame in hex
/// (spaces, `:` and a `0x` prefix allowed).
pub fn frame_from_line(line: &str) -> Option<Vec<u8>> {
    let line = line.trim();
    if line.starts_with("#FNF") {
        return frame_from_fnf(line);
    }
    let h: String = line.trim_start_matches("0x").chars().filter(|c| !matches!(c, ' ' | ':' | '-')).collect();
    if h.is_empty() || h.len() % 2 != 0 || !h.is_ascii() {
        return None;
    }
    (0..h.len() / 2).map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()).collect()
}

/// Encode a 7-bit unsigned field with its scale bit (`value` in units).
fn enc_u7(value: f64, scale: u32) -> u8 {
    let v = value.round().max(0.0) as u32;
    if v > 127 {
        0x80 | (v / scale).min(127) as u8
    } else {
        v as u8
    }
}

/// Encode a 7-bit signed field with its scale bit (`value` in units).
fn enc_s7(value: f64, scale: i32) -> u8 {
    let v = value.round() as i32;
    if (-64..=63).contains(&v) {
        (v as u8) & 0x7F
    } else {
        0x80 | ((v / scale).clamp(-64, 63) as u8 & 0x7F)
    }
}

/// A type 1 tracking payload.
#[allow(clippy::too_many_arguments)]
pub fn tracking_payload(
    lat: f64,
    lon: f64,
    alt_m: u32,
    aircraft_type: u8,
    online: bool,
    speed_kmh: f64,
    climb_ms: f64,
    heading_deg: f64,
) -> Vec<u8> {
    let mut p = encode_absolute_position(lat, lon).to_vec();
    let alt = if alt_m > 2047 { 0x800 | (alt_m / 4).min(2047) as u16 } else { alt_m as u16 };
    let t = (online as u16) << 15 | ((aircraft_type & 7) as u16) << 12 | alt;
    p.extend(t.to_le_bytes());
    p.push(enc_u7(speed_kmh * 2.0, 5));
    p.push(enc_s7(climb_ms * 10.0, 5));
    p.push((heading_deg.rem_euclid(360.0) * 256.0 / 360.0).round() as u32 as u8);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(frame: &[u8]) -> (String, Value) {
        let x = decode(frame).unwrap();
        (x.kind, x.details)
    }

    #[test]
    fn header_plain_and_extended() {
        let h = parse_header(&[0x41, 0x11, 0xCE, 0x03]).unwrap();
        assert_eq!(h.frame_type, 1);
        assert!(h.forward && !h.extended);
        assert_eq!(h.source.hex(), "1103CE");
        assert_eq!(h.payload_offset, 4);

        // Extended: ack requested, unicast and signed.
        let f = [0x83, 0x08, 0x34, 0x12, 0x70, 0x01, 0xCD, 0xAB, 0x78, 0x56, 0x34, 0x12, 0x00, b'h', b'i'];
        let h = parse_header(&f).unwrap();
        assert_eq!(h.ack, 1);
        assert_eq!(h.destination.unwrap().hex(), "01ABCD");
        assert_eq!(h.signature, Some(0x1234_5678));
        assert_eq!(h.payload_offset, 12);
        let (kind, v) = d(&f);
        assert_eq!(kind, "message");
        assert_eq!(v["text"], "hi");
        assert_eq!(v["to"], "01ABCD");
        assert_eq!(v["signature"], "12345678");
        assert_eq!(v["manufacturer"], "GXAirCom");
    }

    #[test]
    fn short_frames_are_rejected() {
        assert!(decode(&[]).is_none());
        assert!(decode(&[1, 2, 3]).is_none());
        // Extended header announced but missing.
        assert!(decode(&[0x81, 0x11, 1, 0]).is_none());
        // Unicast announced without the address.
        assert!(decode(&[0x81, 0x11, 1, 0, 0x20, 0x11]).is_none());
        // Signature announced but cut short.
        assert!(decode(&[0x81, 0x11, 1, 0, 0x10, 1, 2]).is_none());
    }

    /// Worked by hand from the specification's field table.
    #[test]
    fn tracking_fields() {
        // lat 46.5 deg -> 4334079 = 0x4221FF; lon 8.25 deg -> 384475 = 0x05DDDB.
        // type word: online, paraglider (1), altitude 1500 m -> 0x95DC.
        // speed 37.5 km/h -> 75; climb -1.2 m/s -> -12 -> 0x74;
        // heading 90 deg -> 64; turn +3.5 deg/s -> 14; QNE offset -20 m.
        let f = [
            0x01, 0x11, 0xCE, 0x03, 0xFF, 0x21, 0x42, 0xDB, 0xDD, 0x05, 0xDC, 0x95, 75, 0x74, 64, 14, 0x6C,
        ];
        let (kind, v) = d(&f);
        assert_eq!(kind, "tracking");
        assert_eq!(v["address"], "1103CE");
        assert_eq!(v["manufacturer"], "FANET+");
        assert!((v["lat"].as_f64().unwrap() - 46.5).abs() < 2e-5);
        assert!((v["lon"].as_f64().unwrap() - 8.25).abs() < 3e-5);
        assert_eq!(v["online_tracking"], true);
        assert_eq!(v["aircraft_type"], "paraglider");
        assert_eq!(v["alt_m"], 1500);
        assert_eq!(v["speed_kmh"], 37.5);
        assert_eq!(v["climb_ms"], -1.2);
        assert_eq!(v["heading_deg"], 90.0);
        assert_eq!(v["turn_rate_dps"], 3.5);
        assert_eq!(v["qne_offset_m"], -20.0);
        assert_eq!(v["alt_qne_m"], 1480.0);
    }

    #[test]
    fn tracking_scale_bits_and_uav() {
        // UAV (7), altitude 6000 m -> scaled 1500 | 0x800; speed 200 km/h
        // -> 400 half-km/h -> scaled 80; climb +12 m/s -> 120 -> scaled 24.
        let p = tracking_payload(-33.9, -70.6, 6000, 7, false, 200.0, 12.0, 359.0);
        assert_eq!(p[6..8], (0x7000u16 | 0x800 | 1500).to_le_bytes());
        assert_eq!(p[8], 0x80 | 80);
        assert_eq!(p[9], 0x80 | 24);
        let (_, v) = d(&FrameBuilder::new(1, 0x07, 0x1234).payload(&p).build());
        assert_eq!(v["aircraft_type"], "uav");
        assert_eq!(v["alt_m"], 6000);
        assert_eq!(v["speed_kmh"], 200.0);
        assert_eq!(v["climb_ms"], 12.0);
        assert!((v["lat"].as_f64().unwrap() + 33.9).abs() < 2e-5);
        assert!((v["lon"].as_f64().unwrap() + 70.6).abs() < 3e-5);
        assert_eq!(v["heading_deg"], 358.6);
        // No optional bytes, no optional fields.
        assert!(v.get("turn_rate_dps").is_none());
        // Scaled negative climb: -8 m/s -> -80 -> scaled -16 -> 0xF0.
        let mut q = p.clone();
        q[9] = 0xF0;
        let (_, v) = d(&FrameBuilder::new(1, 0x07, 0x1234).payload(&q).build());
        assert_eq!(v["climb_ms"], -8.0);
    }

    #[test]
    fn truncated_tracking_is_flagged() {
        let (kind, v) = d(&[0x01, 0x11, 1, 0, 1, 2, 3, 4, 5]);
        assert_eq!(kind, "tracking");
        assert_eq!(v["error"], "truncated");
        assert!(v.get("lat").is_none());
    }

    #[test]
    fn name_and_latin1() {
        let (kind, v) = d(&[0x02, 0x11, 1, 0, b'K', b'e', b'v', 0, b'x']);
        assert_eq!(kind, "name");
        assert_eq!(v["name"], "Kev");
        // ISO 8859-1 u-umlaut is not valid UTF-8 on its own.
        let (_, v) = d(&[0x02, 0x11, 1, 0, b'J', 0xFC, b'r', b'g']);
        assert_eq!(v["name"], "Jürg");
        let (_, v) = d(&[0x02, 0x11, 1, 0, b'J', 0xC3, 0xBC, b'r', b'g']);
        assert_eq!(v["name"], "Jürg");
    }

    #[test]
    fn service_weather() {
        // Gateway + temperature + wind + humidity + pressure + charge.
        // 21.5 C -> 43; wind from 270 deg -> 192, 12.4 km/h -> 62,
        // gusts 40 km/h -> 200 -> scaled 40; 55.2 % -> 138;
        // 1013.2 hPa -> 5832 = 0x16C8; charge 15 -> 100 %.
        let mut p = vec![0x80 | 0x40 | 0x20 | 0x10 | 0x08 | 0x02];
        p.extend(encode_absolute_position(47.5655, 10.3083));
        p.extend([43, 192, 62, 0x80 | 40, 138, 0xC8, 0x16, 0x0F]);
        let (kind, v) = d(&FrameBuilder::new(4, 0x01, 0x010B).payload(&p).build());
        assert_eq!(kind, "service");
        assert_eq!(v["internet_gateway"], true);
        assert_eq!(v["temperature_c"], 21.5);
        assert_eq!(v["wind_heading_deg"], 270.0);
        assert_eq!(v["wind_speed_kmh"], 12.4);
        assert_eq!(v["wind_gust_kmh"], 40.0);
        assert_eq!(v["humidity_pct"], 55.2);
        assert_eq!(v["pressure_hpa"], 1013.2);
        assert_eq!(v["battery_pct"], 100.0);
        assert!((v["lat"].as_f64().unwrap() - 47.5655).abs() < 2e-5);

        // Negative temperature, and the extended header byte comes first.
        let mut p = vec![0x40 | 0x01, 0xAA];
        p.extend(encode_absolute_position(47.0, 10.0));
        p.push((-7i8) as u8);
        let (_, v) = d(&FrameBuilder::new(4, 0x01, 1).payload(&p).build());
        assert_eq!(v["temperature_c"], -3.5);
        assert_eq!(v["extended_header"], 0xAA);
    }

    #[test]
    fn service_gateway_only_needs_no_position() {
        let (_, v) = d(&[0x04, 0xFB, 1, 0, 0x84]);
        assert_eq!(v["internet_gateway"], true);
        assert_eq!(v["remote_config_support"], true);
        assert!(v.get("lat").is_none());
        assert!(v.get("error").is_none());
        // Measurements cut short are an error, not garbage values.
        let (_, v) = d(&[0x04, 0xFB, 1, 0, 0x40, 1, 2, 3, 4, 5, 6]);
        assert_eq!(v["error"], "truncated");
        assert!(v.get("temperature_c").is_none());
    }

    #[test]
    fn ground_tracking_states() {
        let mut p = encode_absolute_position(46.0, 7.0).to_vec();
        p.push(0x91);
        let (kind, v) = d(&FrameBuilder::new(7, 0x11, 7).payload(&p).build());
        assert_eq!(kind, "ground_tracking");
        assert_eq!(v["ground_type"], "landed_well");
        assert_eq!(v["online_tracking"], true);
        assert!(v.get("distress").is_none());
        p[6] = 0xD0;
        let (_, v) = d(&FrameBuilder::new(7, 0x11, 7).payload(&p).build());
        assert_eq!(v["ground_type"], "need_medical_help");
        assert_eq!(v["distress"], true);
    }

    #[test]
    fn thermal_fields() {
        let mut p = encode_absolute_position(46.0, 7.0).to_vec();
        // confidence 7 (100 %), altitude 2400 m -> scaled 600; climb
        // +3.2 m/s -> 32; wind 25 km/h -> 50; from 180 deg -> 128.
        p.extend((0x7000u16 | 0x800 | 600).to_le_bytes());
        p.extend([32, 50, 128]);
        let (kind, v) = d(&FrameBuilder::new(9, 0x11, 7).payload(&p).build());
        assert_eq!(kind, "thermal");
        assert_eq!(v["alt_m"], 2400);
        assert_eq!(v["confidence_pct"], 100.0);
        assert_eq!(v["climb_ms"], 3.2);
        assert_eq!(v["wind_speed_kmh"], 25.0);
        assert_eq!(v["wind_heading_deg"], 180.0);
    }

    #[test]
    fn hw_info_both_formats() {
        // Build date 2024-06-15, release: (5 << 9) | (6 << 5) | 15 = 0x0ACF.
        let (kind, v) = d(&[0x08, 0x11, 1, 0, 0x07, 0xCF, 0x0A, 0x40, 0x01]);
        assert_eq!(kind, "hw_info");
        assert_eq!(v["device_type"], "Skytraxx SIX");
        assert_eq!(v["firmware_build"], "2024-06-15");
        assert_eq!(v["firmware_experimental"], false);
        // Uptime 0x0140 >> 4 = 20 steps of 30 s.
        assert_eq!(v["uptime_min"], 10.0);

        // Type A: hardware + ICAO + uptime + RSSI.
        let f = [
            0x0A, 0x11, 1, 0, 0x78, 0x12, 0xCF, 0x8A, 0x56, 0x34, 0x12, 0x2C, 0x01, 30, 0x08, 0x34, 0x12,
        ];
        let (kind, v) = d(&f);
        assert_eq!(kind, "hw_info");
        assert_eq!(v["device_type"], "Naviter Oudie N");
        assert_eq!(v["firmware_build"], "2024-06-15");
        assert_eq!(v["firmware_experimental"], true);
        assert_eq!(v["icao"], "123456");
        assert_eq!(v["uptime_min"], 300);
        assert_eq!(v["rx_rssi_dbm"], -80);
        assert_eq!(v["rx_rssi_of"], "081234");

        let (_, v) = d(&[0x8A, 0x11, 1, 0, 0x20, 0x08, 2, 0, 0xC0]);
        assert_eq!(v["ping_request"], true);
        assert_eq!(v["requested"], json!(["hardware"]));
        assert_eq!(v["to"], "080002");

        let (_, v) = d(&[0x0A, 0x11, 1, 0, 0x40, 0x12]);
        assert_eq!(v["error"], "truncated");
    }

    #[test]
    fn compressed_coordinates_round_trip() {
        for (target, reference) in [
            (46.4321, 46.4), // same cell
            (46.4999, 46.5001),
            (46.51, 46.49), // rounds to 47 vs 46
            (45.6, 46.3),   // neighbor cell below
            (47.45, 46.6),  // neighbor cell above
            (-0.3, 0.2),
            (0.49, -0.49),
            (-12.75, -12.2),
            (8.0, 8.4),
        ] {
            let got = decompress_coordinate(compress_coordinate(target), reference);
            assert!((got - target).abs() < 4e-5, "{target} from {reference}: {got}");
        }
    }

    #[test]
    fn landmark_text_and_shapes() {
        // Text, TTL nibble 2 -> 30 min, layer warning, wind sectors N + S.
        let mut p = vec![0x20, 0x11, 0x11];
        p.extend(encode_absolute_position(46.0, 7.0));
        p.extend(b"Cable\0");
        let (kind, v) = d(&FrameBuilder::new(5, 0x01, 9).payload(&p).build());
        assert_eq!(kind, "landmarks");
        assert_eq!(v["ttl_min"], 30);
        assert_eq!(v["subtype"], "text");
        assert_eq!(v["layer"], "warning");
        assert_eq!(v["wind_sectors"], json!(["N", "S"]));
        assert_eq!(v["text"], "Cable");

        // TTL nibble 0xF -> (7 * 6 + 1) * 10 min = 430 min; a 3-point area.
        let pts = [(46.40, 7.90), (46.45, 8.05), (46.38, 8.02)];
        let mut p = vec![0xF3, 0x02];
        p.extend(encode_absolute_position(pts[0].0, pts[0].1));
        for (la, lo) in &pts[1..] {
            p.extend(compress_coordinate(*la).to_le_bytes());
            p.extend(compress_coordinate(*lo).to_le_bytes());
        }
        let (_, v) = d(&FrameBuilder::new(5, 0x01, 9).payload(&p).build());
        assert_eq!(v["ttl_min"], 430);
        assert_eq!(v["subtype"], "area");
        assert_eq!(v["layer"], "keep_out");
        let got = v["points"].as_array().unwrap();
        assert_eq!(got.len(), 3);
        for (g, (la, lo)) in got.iter().zip(pts) {
            assert!((g["lat"].as_f64().unwrap() - la).abs() < 5e-5);
            assert!((g["lon"].as_f64().unwrap() - lo).abs() < 5e-5);
        }

        // Circle: radius 1200 m -> 24 -> stays unscaled; 3D cylinder with
        // bottom 0 m (-109) and top 1500 m (-49).
        let mut p = vec![0x09, 0x00];
        p.extend(encode_absolute_position(46.0, 7.0));
        p.extend([0x80 | 10, (-109i8) as u8, (-49i8) as u8]);
        let (_, v) = d(&FrameBuilder::new(5, 0x01, 9).payload(&p).build());
        assert_eq!(v["subtype"], "cylinder_3d");
        assert_eq!(v["points"][0]["radius_m"], 4000.0);
        assert_eq!(v["alt_bottom_m"], 0);
        assert_eq!(v["alt_top_m"], 1500);
        assert!(v.get("trailing_hex").is_none());
    }

    #[test]
    fn remote_config_and_unknown_types() {
        let mut p = vec![2];
        p.extend(encode_absolute_position(46.0, 7.0));
        p.extend([(-69i8) as u8, 128]);
        let (kind, v) = d(&FrameBuilder::new(6, 0x01, 9).to(0x01, 0x10).payload(&p).build());
        assert_eq!(kind, "remote_config");
        assert_eq!(v["subtype"], "position");
        assert_eq!(v["alt_m"], 1000);
        assert_eq!(v["heading_deg"], 180.0);

        let (_, v) = d(&FrameBuilder::new(6, 0x01, 9).payload(&[9, 0xFF, 0x02, b'L', b'Z']).build());
        assert_eq!(v["subtype"], "broadcast_reply");
        assert_eq!(v["reply_name"], "LZ");

        let (kind, v) = d(&[0x3F, 0x11, 1, 0, 0xDE, 0xAD]);
        assert_eq!(kind, "type_63");
        assert_eq!(v["payload_hex"], "dead");
        let (kind, _) = d(&[0x80, 0x11, 1, 0, 0x20, 0x11, 2, 0]);
        assert_eq!(kind, "ack");
    }

    #[test]
    fn reserved_addresses_and_bad_positions_are_marked() {
        let p = tracking_payload(0.0, 0.0, 0, 1, false, 0.0, 0.0, 0.0);
        let (_, v) = d(&FrameBuilder::new(1, 0x00, 1).payload(&p).build());
        assert_eq!(v["address_reserved"], true);
        // Latitude raw 0x7FFFFF = 90.0000x: out of range.
        let mut q = p.clone();
        q[..3].copy_from_slice(&[0xFF, 0xFF, 0x7F]);
        let (_, v) = d(&FrameBuilder::new(1, 0x11, 1).payload(&q).build());
        assert_eq!(v["position_valid"], false);
    }

    #[test]
    fn fnf_lines_and_hex_lines() {
        // A tracking report as a ground station prints it.
        let p = tracking_payload(46.5, 8.25, 1500, 1, true, 37.5, -1.2, 90.0);
        let hexp: String = p.iter().map(|b| format!("{b:02X}")).collect();
        let line = format!("#FNF 11,3CE,1,0,1,{:X},{hexp}", p.len());
        let f = frame_from_line(&line).unwrap();
        assert_eq!(f, FrameBuilder::new(1, 0x11, 0x03CE).payload(&p).build());
        let (kind, v) = d(&f);
        assert_eq!(kind, "tracking");
        assert_eq!(v["address"], "1103CE");
        assert_eq!(v["alt_m"], 1500);
        // Length must match the payload.
        assert!(frame_from_line("#FNF 11,3CE,1,0,1,B,0102").is_none());
        assert!(frame_from_line("#FNA 11,3CE").is_none());
        assert_eq!(frame_from_line("02 11:01-00 4b").unwrap(), vec![2, 0x11, 1, 0, 0x4B]);
        assert!(frame_from_line("xyz").is_none());
        assert!(frame_from_line("").is_none());
    }

    #[test]
    fn decode_never_panics_on_arbitrary_bytes() {
        // Every type with every short length, and a pseudo-random sweep.
        let mut x = 0x1234_5678u32;
        for t in 0..=0xFFu8 {
            for len in 0..40usize {
                let mut f = vec![t];
                for _ in 0..len {
                    x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    f.push((x >> 24) as u8);
                }
                let _ = decode(&f);
            }
        }
    }
}
