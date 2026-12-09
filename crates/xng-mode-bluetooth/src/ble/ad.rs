//! Advertising data: the AD-structure iterator (Core Specification Vol 3
//! Part C §11, Core Specification Supplement Part A) and a decoder that
//! turns one [`AdvReport`] into the JSON `details` of a message.

use super::tables::{self, UUID_ASTM_REMOTE_ID};
use super::{format_addr, AddrType, AdvReport, PduType};
use serde_json::{json, Map, Value};

/// AD type codes used here (Assigned Numbers §2.3).
pub mod ad_type {
    pub const FLAGS: u8 = 0x01;
    pub const UUID16_INCOMPLETE: u8 = 0x02;
    pub const UUID16_COMPLETE: u8 = 0x03;
    pub const UUID32_INCOMPLETE: u8 = 0x04;
    pub const UUID32_COMPLETE: u8 = 0x05;
    pub const UUID128_INCOMPLETE: u8 = 0x06;
    pub const UUID128_COMPLETE: u8 = 0x07;
    pub const NAME_SHORT: u8 = 0x08;
    pub const NAME_COMPLETE: u8 = 0x09;
    pub const TX_POWER: u8 = 0x0A;
    pub const CLASS_OF_DEVICE: u8 = 0x0D;
    pub const CONN_INTERVAL_RANGE: u8 = 0x12;
    pub const SOLICITATION16: u8 = 0x14;
    pub const SERVICE_DATA16: u8 = 0x16;
    pub const APPEARANCE: u8 = 0x19;
    pub const ADV_INTERVAL: u8 = 0x1A;
    pub const SERVICE_DATA32: u8 = 0x20;
    pub const SERVICE_DATA128: u8 = 0x21;
    pub const URI: u8 = 0x24;
    pub const MESH_PROVISIONING: u8 = 0x29;
    pub const MESH_MESSAGE: u8 = 0x2A;
    pub const MESH_BEACON: u8 = 0x2B;
    pub const BROADCAST_NAME: u8 = 0x30;
    pub const MANUFACTURER: u8 = 0xFF;
}

/// One AD structure: its type and data (the length octet is implied).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdStructure<'a> {
    pub ad_type: u8,
    pub data: &'a [u8],
}

/// Iterate the AD structures of advertising or scan-response data. Stops at
/// a zero length octet (early termination) or a structure that runs past
/// the end of the buffer.
pub fn ad_structures(adv_data: &[u8]) -> impl Iterator<Item = AdStructure<'_>> {
    let mut rest = adv_data;
    std::iter::from_fn(move || {
        let (&len, tail) = rest.split_first()?;
        let len = len as usize;
        if len == 0 || tail.len() < len {
            rest = &[];
            return None;
        }
        let (body, next) = tail.split_at(len);
        rest = next;
        Some(AdStructure { ad_type: body[0], data: &body[1..] })
    })
}

/// True when the advertising data parses to its end with no truncated
/// structure (trailing zero padding is allowed).
pub fn ad_well_formed(adv_data: &[u8]) -> bool {
    let mut rest = adv_data;
    while let Some((&len, tail)) = rest.split_first() {
        let len = len as usize;
        if len == 0 {
            return tail.iter().all(|&b| b == 0);
        }
        if tail.len() < len {
            return false;
        }
        rest = &tail[len..];
    }
    true
}

/// The service data for a 16-bit UUID (AD type 0x16), UUID stripped. For
/// ASTM Remote ID, `service_data16(data, 0xFFFA)` starts at the application
/// code 0x0D.
pub fn service_data16(adv_data: &[u8], uuid: u16) -> Option<&[u8]> {
    ad_structures(adv_data).find_map(|ad| {
        (ad.ad_type == ad_type::SERVICE_DATA16
            && ad.data.len() >= 2
            && u16::from_le_bytes([ad.data[0], ad.data[1]]) == uuid)
            .then(|| &ad.data[2..])
    })
}

/// The device name (complete preferred over shortened), lossily decoded.
pub fn local_name(adv_data: &[u8]) -> Option<String> {
    let mut short = None;
    for ad in ad_structures(adv_data) {
        match ad.ad_type {
            ad_type::NAME_COMPLETE => return Some(clean_text(ad.data)),
            ad_type::NAME_SHORT => short = Some(clean_text(ad.data)),
            _ => {}
        }
    }
    short
}

/// Manufacturer-specific data as (company identifier, payload).
pub fn manufacturer_data(adv_data: &[u8]) -> Option<(u16, &[u8])> {
    ad_structures(adv_data).find_map(|ad| {
        (ad.ad_type == ad_type::MANUFACTURER && ad.data.len() >= 2)
            .then(|| (u16::from_le_bytes([ad.data[0], ad.data[1]]), &ad.data[2..]))
    })
}

fn clean_text(b: &[u8]) -> String {
    String::from_utf8_lossy(b)
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim_end_matches('\0')
        .to_string()
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn uuid16_str(u: u16) -> String {
    format!("{u:04x}")
}

/// 128-bit UUID from its 16 little-endian wire octets, canonical form.
fn uuid128_str(le: &[u8]) -> String {
    let b: Vec<u8> = le.iter().rev().copied().collect();
    format!(
        "{}-{}-{}-{}-{}",
        hex(&b[0..4]),
        hex(&b[4..6]),
        hex(&b[6..8]),
        hex(&b[8..10]),
        hex(&b[10..16])
    )
}

/// Apple "Continuity" message types carried in company 0x004C data.
fn apple_type_name(t: u8) -> Option<&'static str> {
    Some(match t {
        0x02 => "ibeacon",
        0x03 => "airprint",
        0x05 => "airdrop",
        0x06 => "homekit",
        0x07 => "proximity_pairing",
        0x08 => "hey_siri",
        0x09 => "airplay_target",
        0x0A => "airplay_source",
        0x0B => "magic_switch",
        0x0C => "handoff",
        0x0D => "tethering_target",
        0x0E => "tethering_source",
        0x0F => "nearby_action",
        0x10 => "nearby_info",
        0x12 => "find_my",
        _ => return None,
    })
}

/// Decode Apple manufacturer data: a sequence of type/length/value
/// messages. Returns (JSON, tags).
fn decode_apple(data: &[u8], tags: &mut Vec<&'static str>) -> Value {
    let mut types = Vec::new();
    let mut out = Map::new();
    let mut rest = data;
    while rest.len() >= 2 {
        let (t, len) = (rest[0], rest[1] as usize);
        let body = &rest[2..];
        // iBeacon keeps its historical fixed layout: 0x02 0x15 + 21 bytes.
        let body = &body[..len.min(body.len())];
        match apple_type_name(t) {
            Some(name) => types.push(Value::from(name)),
            None => types.push(Value::from(format!("0x{t:02x}"))),
        }
        if t == 0x02 && body.len() == 21 {
            let mut uuid = body[..16].to_vec();
            uuid.reverse(); // stored big-endian; uuid128_str expects LE
            out.insert(
                "ibeacon".into(),
                json!({
                    "uuid": uuid128_str(&uuid),
                    "major": u16::from_be_bytes([body[16], body[17]]),
                    "minor": u16::from_be_bytes([body[18], body[19]]),
                    "measured_power_dbm": body[20] as i8,
                }),
            );
            push_tag(tags, "beacon");
        }
        if t == 0x12 {
            push_tag(tags, "tracker");
        }
        if len > body.len() {
            break;
        }
        rest = &rest[2 + len..];
    }
    out.insert("types".into(), Value::Array(types));
    Value::Object(out)
}

/// Microsoft Connected Devices Platform beacon (company 0x0006).
fn decode_microsoft(data: &[u8]) -> Option<Value> {
    if data.len() < 2 || data[0] != 0x01 {
        return None;
    }
    let device = match data[1] & 0x3F {
        1 => "xbox_one",
        6 => "iphone",
        7 => "ipad",
        8 => "android",
        9 => "windows_desktop",
        11 => "windows_phone",
        12 => "linux",
        13 => "windows_iot",
        14 => "surface_hub",
        15 => "windows_laptop",
        16 => "windows_tablet",
        _ => "unknown",
    };
    Some(json!({ "scenario": "cdp_beacon", "device_type": device }))
}

const EDDYSTONE_SCHEMES: [&str; 4] = ["http://www.", "https://www.", "http://", "https://"];
const EDDYSTONE_EXPANSIONS: [&str; 14] = [
    ".com/", ".org/", ".edu/", ".net/", ".info/", ".biz/", ".gov/", ".com", ".org", ".edu", ".net", ".info",
    ".biz", ".gov",
];

/// Eddystone service data (UUID 0xFEAA): UID, URL, TLM and EID frames.
fn decode_eddystone(d: &[u8]) -> Option<Value> {
    let (&frame, body) = d.split_first()?;
    Some(match frame {
        0x00 if body.len() >= 17 => json!({
            "frame": "uid",
            "tx_power_0m_dbm": body[0] as i8,
            "namespace": hex(&body[1..11]),
            "instance": hex(&body[11..17]),
        }),
        0x10 if body.len() >= 2 => {
            let mut url = EDDYSTONE_SCHEMES.get(body[1] as usize).copied().unwrap_or("").to_string();
            for &c in &body[2..] {
                match EDDYSTONE_EXPANSIONS.get(c as usize) {
                    Some(e) => url.push_str(e),
                    None if (0x21..0x7F).contains(&c) => url.push(c as char),
                    None => {}
                }
            }
            json!({ "frame": "url", "tx_power_0m_dbm": body[0] as i8, "url": url })
        }
        0x20 if body.len() >= 13 && body[0] == 0 => json!({
            "frame": "tlm",
            "battery_mv": u16::from_be_bytes([body[1], body[2]]),
            "temperature_c": i16::from_be_bytes([body[3], body[4]]) as f64 / 256.0,
            "adv_count": u32::from_be_bytes([body[5], body[6], body[7], body[8]]),
            "uptime_s": u32::from_be_bytes([body[9], body[10], body[11], body[12]]) as f64 / 10.0,
        }),
        0x30 if body.len() >= 9 => json!({
            "frame": "eid",
            "tx_power_0m_dbm": body[0] as i8,
            "eid": hex(&body[1..9]),
        }),
        _ => return None,
    })
}

/// ASTM F3411 Remote ID message type names (the high nibble of the message
/// header). Only the header is read here: the message body belongs to the
/// Remote ID decoder.
fn remote_id_type(t: u8) -> &'static str {
    match t {
        0 => "basic_id",
        1 => "location",
        2 => "authentication",
        3 => "self_id",
        4 => "system",
        5 => "operator_id",
        0xF => "message_pack",
        _ => "reserved",
    }
}

fn push_tag(tags: &mut Vec<&'static str>, t: &'static str) {
    if !tags.contains(&t) {
        tags.push(t);
    }
}

/// Drone maker suggested by a device name, if any. Deliberately narrow:
/// product-line names that are not used for other kinds of device.
pub fn drone_name_hint(name: &str) -> Option<&'static str> {
    let n = name.to_ascii_lowercase();
    const HINTS: &[(&str, &str)] = &[
        ("mavic", "DJI"),
        ("dji", "DJI"),
        ("tello", "Ryze/DJI"),
        ("anafi", "Parrot"),
        ("bebop", "Parrot"),
        ("skydio", "Skydio"),
        ("autel", "Autel Robotics"),
    ];
    HINTS
        .iter()
        .find(|(k, _)| n.contains(k))
        .map(|(_, v)| *v)
        .or_else(|| xng_types::drone_maker::identify_name(name).map(|m| m.manufacturer))
}

/// Decode the AD structures into JSON fields, appending classification
/// tags. Shared by legacy and (via the long-range layer) extended reports.
pub fn describe_adv_data(adv_data: &[u8], out: &mut Map<String, Value>, tags: &mut Vec<&'static str>) {
    let mut services: Vec<Value> = Vec::new();
    let mut service_data: Vec<Value> = Vec::new();
    let mut other: Vec<Value> = Vec::new();
    for ad in ad_structures(adv_data) {
        let d = ad.data;
        match ad.ad_type {
            ad_type::FLAGS if !d.is_empty() => {
                let f = d[0];
                let mut names = Vec::new();
                for (bit, name) in [
                    (0, "le_limited_discoverable"),
                    (1, "le_general_discoverable"),
                    (2, "br_edr_not_supported"),
                    (3, "le_br_edr_controller"),
                    (4, "le_br_edr_host"),
                ] {
                    if f & (1 << bit) != 0 {
                        names.push(name);
                    }
                }
                out.insert("flags".into(), json!({ "value": f, "set": names }));
            }
            ad_type::UUID16_INCOMPLETE | ad_type::UUID16_COMPLETE | ad_type::SOLICITATION16 => {
                for c in d.chunks_exact(2) {
                    let u = u16::from_le_bytes([c[0], c[1]]);
                    let mut s = json!({ "uuid": uuid16_str(u) });
                    if let Some(n) = tables::uuid16_name(u) {
                        s["name"] = n.into();
                    }
                    services.push(s);
                }
            }
            ad_type::UUID32_INCOMPLETE | ad_type::UUID32_COMPLETE => {
                for c in d.chunks_exact(4) {
                    let u = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    services.push(json!({ "uuid": format!("{u:08x}") }));
                }
            }
            ad_type::UUID128_INCOMPLETE | ad_type::UUID128_COMPLETE => {
                for c in d.chunks_exact(16) {
                    services.push(json!({ "uuid": uuid128_str(c) }));
                }
            }
            ad_type::NAME_SHORT => {
                out.entry("name").or_insert_with(|| clean_text(d).into());
                out.insert("name_complete".into(), false.into());
            }
            ad_type::NAME_COMPLETE => {
                out.insert("name".into(), clean_text(d).into());
                out.insert("name_complete".into(), true.into());
            }
            ad_type::BROADCAST_NAME => {
                out.insert("broadcast_name".into(), clean_text(d).into());
            }
            ad_type::TX_POWER if !d.is_empty() => {
                out.insert("tx_power_dbm".into(), (d[0] as i8).into());
            }
            ad_type::APPEARANCE if d.len() >= 2 => {
                let a = u16::from_le_bytes([d[0], d[1]]);
                let mut v = json!({ "value": a });
                if let Some(c) = tables::appearance_category(a) {
                    v["category"] = c.into();
                    if c == "aircraft" {
                        push_tag(tags, "aircraft");
                    }
                }
                out.insert("appearance".into(), v);
            }
            ad_type::CONN_INTERVAL_RANGE if d.len() >= 4 => {
                out.insert(
                    "conn_interval_ms".into(),
                    json!({
                        "min": u16::from_le_bytes([d[0], d[1]]) as f64 * 1.25,
                        "max": u16::from_le_bytes([d[2], d[3]]) as f64 * 1.25,
                    }),
                );
            }
            ad_type::ADV_INTERVAL if d.len() >= 2 => {
                out.insert(
                    "adv_interval_ms".into(),
                    (u16::from_le_bytes([d[0], d[1]]) as f64 * 0.625).into(),
                );
            }
            ad_type::URI => {
                out.insert("uri".into(), clean_text(d).into());
            }
            ad_type::SERVICE_DATA16 if d.len() >= 2 => {
                let u = u16::from_le_bytes([d[0], d[1]]);
                let body = &d[2..];
                let mut s = json!({ "uuid": uuid16_str(u), "data": hex(body) });
                if let Some(n) = tables::uuid16_name(u) {
                    s["name"] = n.into();
                }
                match u {
                    UUID_ASTM_REMOTE_ID => {
                        push_tag(tags, "remote_id");
                        push_tag(tags, "drone");
                        // App code 0x0D, message counter, then the message.
                        if body.len() >= 3 && body[0] == 0x0D {
                            out.insert(
                                "remote_id".into(),
                                json!({
                                    "counter": body[1],
                                    "message_type": remote_id_type(body[2] >> 4),
                                    "protocol_version": body[2] & 0x0F,
                                }),
                            );
                        }
                    }
                    0xFEAA => {
                        if let Some(e) = decode_eddystone(body) {
                            out.insert("eddystone".into(), e);
                            push_tag(tags, "beacon");
                        }
                    }
                    0xFD6F => {
                        push_tag(tags, "exposure_notification");
                    }
                    0xFE2C => {
                        if body.len() == 3 {
                            out.insert("fast_pair_model".into(), hex(body).into());
                        }
                    }
                    0xFEED | 0xFEEC | 0xFD84 | 0xFD5A => push_tag(tags, "tracker"),
                    _ => {}
                }
                service_data.push(s);
            }
            ad_type::SERVICE_DATA32 if d.len() >= 4 => {
                let u = u32::from_le_bytes([d[0], d[1], d[2], d[3]]);
                service_data.push(json!({ "uuid": format!("{u:08x}"), "data": hex(&d[4..]) }));
            }
            ad_type::SERVICE_DATA128 if d.len() >= 16 => {
                service_data.push(json!({ "uuid": uuid128_str(&d[..16]), "data": hex(&d[16..]) }));
            }
            ad_type::MANUFACTURER if d.len() >= 2 => {
                let id = u16::from_le_bytes([d[0], d[1]]);
                let body = &d[2..];
                let mut m = json!({ "company_id": id, "data": hex(body) });
                if let Some(n) = tables::company_name(id) {
                    m["company"] = n.into();
                }
                match id {
                    0x004C => m["apple"] = decode_apple(body, tags),
                    0x0006 => {
                        if let Some(ms) = decode_microsoft(body) {
                            m["microsoft"] = ms;
                        }
                    }
                    0x067C | 0x08C3 => push_tag(tags, "tracker"),
                    _ => {}
                }
                out.insert("manufacturer".into(), m);
            }
            ad_type::MESH_PROVISIONING | ad_type::MESH_MESSAGE | ad_type::MESH_BEACON => {
                push_tag(tags, "mesh");
                other.push(json!({ "type": ad.ad_type, "data": hex(d) }));
            }
            _ => other.push(json!({ "type": ad.ad_type, "data": hex(d) })),
        }
    }
    if !services.is_empty() {
        out.insert("services".into(), services.into());
    }
    if !service_data.is_empty() {
        out.insert("service_data".into(), service_data.into());
    }
    if !other.is_empty() {
        out.insert("other_ad".into(), other.into());
    }
}

/// The JSON `details` for one report: addressing, PDU facts, the decoded
/// advertising data, a best-effort vendor and classification tags.
///
/// Tags: `drone` (ASTM Remote ID present), `remote_id`, `drone_vendor`
/// (a drone maker's company identifier, OUI or product name, which also
/// covers that maker's other products), `aircraft`, `tracker`, `beacon`,
/// `exposure_notification`, `mesh`.
pub fn describe(r: &AdvReport) -> Value {
    let mut out = Map::new();
    let mut tags: Vec<&'static str> = Vec::new();
    let mut vendor: Option<String> = None;

    if let Some((addr, ty)) = r.sender() {
        out.insert("address".into(), format_addr(&addr).into());
        out.insert("address_type".into(), ty.as_str().into());
        if ty == AddrType::Public {
            if let Some(v) = tables::drone_oui(&addr) {
                vendor = Some(v.to_string());
                push_tag(&mut tags, "drone_vendor");
            }
        }
    }
    out.insert("pdu_type".into(), r.pdu_type.as_str().into());
    out.insert("channel".into(), r.channel.into());
    out.insert("phy".into(), r.phy.as_str().into());
    match r.pdu_type {
        PduType::AdvInd => {
            out.insert("connectable".into(), true.into());
            out.insert("scannable".into(), true.into());
        }
        PduType::AdvDirectInd => {
            out.insert("connectable".into(), true.into());
            out.insert("scannable".into(), false.into());
        }
        PduType::AdvScanInd => {
            out.insert("connectable".into(), false.into());
            out.insert("scannable".into(), true.into());
        }
        PduType::AdvNonconnInd => {
            out.insert("connectable".into(), false.into());
            out.insert("scannable".into(), false.into());
        }
        _ => {}
    }
    match r.pdu_type {
        PduType::AdvDirectInd => {
            if let (Some(t), Some(ty)) = (r.target_addr, r.target_addr_type) {
                out.insert("target_address".into(), format_addr(&t).into());
                out.insert("target_address_type".into(), ty.as_str().into());
            }
        }
        PduType::ScanReq | PduType::ConnectInd => {
            if let (Some(a), Some(ty)) = (r.adv_addr, r.adv_addr_type) {
                out.insert("advertiser_address".into(), format_addr(&a).into());
                out.insert("advertiser_address_type".into(), ty.as_str().into());
            }
        }
        _ => {}
    }
    if let Some(c) = &r.connect {
        out.insert(
            "connect".into(),
            json!({
                "access_address": format!("{:08x}", c.access_address),
                "crc_init": format!("{:06x}", c.crc_init),
                "interval_ms": c.interval as f64 * 1.25,
                "latency": c.latency,
                "timeout_ms": c.timeout as u32 * 10,
                "win_size": c.win_size,
                "win_offset": c.win_offset,
                "channel_map": format!("{:010x}", c.channel_map),
                "channels_used": c.channel_map.count_ones(),
                "hop": c.hop,
                "sca": c.sca,
            }),
        );
    }
    if !r.adv_data.is_empty() {
        describe_adv_data(&r.adv_data, &mut out, &mut tags);
        out.insert("adv_data".into(), hex(&r.adv_data).into());
    }

    if let Some(n) = out.get("name").and_then(Value::as_str) {
        if let Some(v) = drone_name_hint(n) {
            vendor.get_or_insert_with(|| v.to_string());
            push_tag(&mut tags, "drone_vendor");
        }
    }
    if let Some(m) = out.get("manufacturer") {
        if let Some(c) = m.get("company").and_then(Value::as_str) {
            vendor.get_or_insert_with(|| c.to_string());
        }
        if m.get("company_id").and_then(Value::as_u64) == Some(0x08AA) {
            push_tag(&mut tags, "drone_vendor");
        }
    }
    if let Some(v) = vendor {
        out.insert("vendor".into(), v.into());
    }
    if !tags.is_empty() {
        out.insert("tags".into(), tags.into());
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ble::{build_adv_pdu, Phy};

    fn report(data: &[u8]) -> AdvReport {
        let pdu = build_adv_pdu(PduType::AdvNonconnInd, true, &[0xC1, 2, 3, 4, 5, 6], data);
        AdvReport::from_pdu(&pdu, 37, Phy::Le1M, true, None).unwrap()
    }

    #[test]
    fn iterator_handles_padding_and_truncation() {
        let d = [0x02, 0x01, 0x06, 0x03, 0x03, 0xAA, 0xFE, 0x00, 0x00];
        let v: Vec<_> = ad_structures(&d).collect();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], AdStructure { ad_type: 0x01, data: &[0x06] });
        assert_eq!(v[1], AdStructure { ad_type: 0x03, data: &[0xAA, 0xFE] });
        assert!(ad_well_formed(&d));
        // Length runs past the end.
        let t = [0x02, 0x01, 0x06, 0x09, 0x09, b'a'];
        assert_eq!(ad_structures(&t).count(), 1);
        assert!(!ad_well_formed(&t));
        assert_eq!(ad_structures(&[]).count(), 0);
    }

    #[test]
    fn remote_id_service_data_is_exposed_untouched() {
        // 0x16, UUID FFFA, app code 0x0D, counter 7, Basic ID v2 header.
        let mut d = vec![0x1E, 0x16, 0xFA, 0xFF, 0x0D, 0x07, 0x02];
        d.extend([0x11u8; 24]);
        let r = report(&d);
        let sd = r.service_data16(0xFFFA).unwrap();
        assert_eq!(sd.len(), 27);
        assert_eq!(&sd[..3], &[0x0D, 0x07, 0x02]);
        let j = describe(&r);
        assert_eq!(j["remote_id"]["message_type"], "basic_id");
        assert_eq!(j["remote_id"]["protocol_version"], 2);
        assert_eq!(j["remote_id"]["counter"], 7);
        let tags: Vec<&str> = j["tags"].as_array().unwrap().iter().map(|t| t.as_str().unwrap()).collect();
        assert!(tags.contains(&"drone") && tags.contains(&"remote_id"));
        assert_eq!(j["service_data"][0]["name"], "ASTM Remote ID");
    }

    #[test]
    fn ibeacon_and_names() {
        let mut d = vec![0x02, 0x01, 0x06, 0x1A, 0xFF, 0x4C, 0x00, 0x02, 0x15];
        d.extend((1u8..=16).collect::<Vec<_>>());
        d.extend([0x00, 0x05, 0x01, 0x02, 0xC5]);
        let j = describe(&report(&d));
        assert_eq!(j["manufacturer"]["company"], "Apple");
        let b = &j["manufacturer"]["apple"]["ibeacon"];
        assert_eq!(b["uuid"], "01020304-0506-0708-090a-0b0c0d0e0f10");
        assert_eq!(b["major"], 5);
        assert_eq!(b["minor"], 258);
        assert_eq!(b["measured_power_dbm"], -59);
        assert_eq!(j["vendor"], "Apple");
        assert_eq!(j["flags"]["set"][1], "br_edr_not_supported");
        assert_eq!(j["connectable"], false);

        let n = [0x0B, 0x09, b'D', b'J', b'I', b'-', b'M', b'a', b'v', b'i', b'c', b'3', 0x02, 0x0A, 0xF4];
        let j = describe(&report(&n));
        assert_eq!(j["name"], "DJI-Mavic3");
        assert_eq!(j["tx_power_dbm"], -12);
        assert_eq!(j["vendor"], "DJI");
        assert_eq!(j["tags"][0], "drone_vendor");
        assert_eq!(local_name(&n).as_deref(), Some("DJI-Mavic3"));
    }

    #[test]
    fn eddystone_url_and_uuids() {
        let d = [
            0x03, 0x03, 0xAA, 0xFE, 0x0B, 0x16, 0xAA, 0xFE, 0x10, 0xEE, 0x03, b'x', b'n', b'g', 0x00, b'a',
        ];
        let j = describe(&report(&d));
        assert_eq!(j["eddystone"]["url"], "https://xng.com/a");
        assert_eq!(j["services"][0]["name"], "Eddystone");
        let u: Vec<u8> = (0u8..16).collect();
        assert_eq!(uuid128_str(&u), "0f0e0d0c-0b0a-0908-0706-050403020100");
    }

    #[test]
    fn public_drone_oui_sets_vendor() {
        let pdu = build_adv_pdu(PduType::AdvInd, false, &[0x60, 0x60, 0x1F, 1, 2, 3], &[0x02, 0x01, 0x06]);
        let r = AdvReport::from_pdu(&pdu, 39, Phy::Le1M, true, None).unwrap();
        let j = describe(&r);
        assert_eq!(j["address_type"], "public");
        assert_eq!(j["vendor"], "DJI");
        assert_eq!(j["channel"], 39);
    }
}
