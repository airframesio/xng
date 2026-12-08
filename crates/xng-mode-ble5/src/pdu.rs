//! Advertising physical channel PDUs, with the Common Extended Advertising
//! Payload Format of Bluetooth 5 (Core Specification Vol 6 Part B 2.3).

use crate::ll::Phy;
use serde_json::{json, Map, Value};

/// PDU type code of ADV_EXT_IND, AUX_ADV_IND, AUX_SCAN_RSP, AUX_SYNC_IND and
/// AUX_CHAIN_IND (told apart by where and when they are sent).
pub const PDU_TYPE_EXT: u8 = 0x07;

/// The 2-byte advertising channel PDU header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdvHeader {
    pub pdu_type: u8,
    pub ch_sel: bool,
    pub tx_add: bool,
    pub rx_add: bool,
    pub length: u8,
}

impl AdvHeader {
    pub fn parse(b: [u8; 2]) -> Self {
        AdvHeader {
            pdu_type: b[0] & 0x0F,
            ch_sel: b[0] & 0x20 != 0,
            tx_add: b[0] & 0x40 != 0,
            rx_add: b[0] & 0x80 != 0,
            length: b[1],
        }
    }

    pub fn to_bytes(self) -> [u8; 2] {
        [
            (self.pdu_type & 0x0F)
                | (self.ch_sel as u8) << 5
                | (self.tx_add as u8) << 6
                | (self.rx_add as u8) << 7,
            self.length,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvMode {
    NonConnNonScan,
    Connectable,
    Scannable,
    Reserved,
}

impl AdvMode {
    pub fn name(self) -> &'static str {
        match self {
            AdvMode::NonConnNonScan => "non_connectable_non_scannable",
            AdvMode::Connectable => "connectable",
            AdvMode::Scannable => "scannable",
            AdvMode::Reserved => "reserved",
        }
    }
}

/// AuxPtr: where and when the next packet of this advertising event is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuxPtr {
    pub channel: u8,
    /// Advertiser clock accuracy: true = 0..50 ppm, false = 51..500 ppm.
    pub ca: bool,
    /// Offset from the start of this packet to the start of the next, µs.
    pub offset_us: u32,
    /// 0 = LE 1M, 1 = LE 2M, 2 = LE Coded.
    pub phy: u8,
}

impl AuxPtr {
    pub fn phy_name(&self) -> &'static str {
        match self.phy {
            0 => "LE 1M",
            1 => "LE 2M",
            2 => "LE Coded",
            _ => "reserved",
        }
    }

    fn parse(b: &[u8]) -> Self {
        let v = b[0] as u32 | (b[1] as u32) << 8 | (b[2] as u32) << 16;
        let units = if v & 0x80 != 0 { 300 } else { 30 };
        AuxPtr {
            channel: (v & 0x3F) as u8,
            ca: v & 0x40 != 0,
            offset_us: ((v >> 8) & 0x1FFF) * units,
            phy: ((v >> 21) & 7) as u8,
        }
    }

    fn to_bytes(self) -> [u8; 3] {
        // 300 µs units reach 2.45 s; use 30 µs units when they are exact.
        let (units_bit, off) = if self.offset_us % 30 == 0 && self.offset_us / 30 <= 0x1FFF {
            (0, self.offset_us / 30)
        } else {
            (1, (self.offset_us / 300).min(0x1FFF))
        };
        let v = (self.channel as u32 & 0x3F)
            | (self.ca as u32) << 6
            | units_bit << 7
            | off << 8
            | (self.phy as u32 & 7) << 21;
        [v as u8, (v >> 8) as u8, (v >> 16) as u8]
    }
}

/// SyncInfo: how to find a periodic advertising train.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncInfo {
    pub offset_us: u32,
    pub interval_us: u32,
    pub channel_map: [u8; 5],
    pub sca: u8,
    pub access_address: u32,
    pub crc_init: u32,
    pub event_counter: u16,
}

impl SyncInfo {
    fn parse(b: &[u8]) -> Self {
        let w = b[0] as u32 | (b[1] as u32) << 8;
        let units = if w & 0x2000 != 0 { 300 } else { 30 };
        // Offset Adjust adds 2.4576 s to the offset.
        let adjust = if w & 0x4000 != 0 { 2_457_600 } else { 0 };
        let mut channel_map = [0u8; 5];
        channel_map.copy_from_slice(&b[4..9]);
        let sca = channel_map[4] >> 5;
        channel_map[4] &= 0x1F;
        SyncInfo {
            offset_us: (w & 0x1FFF) * units + adjust,
            interval_us: (b[2] as u32 | (b[3] as u32) << 8) * 1250,
            channel_map,
            sca,
            access_address: u32::from_le_bytes([b[9], b[10], b[11], b[12]]),
            crc_init: b[13] as u32 | (b[14] as u32) << 8 | (b[15] as u32) << 16,
            event_counter: u16::from_le_bytes([b[16], b[17]]),
        }
    }
}

/// A parsed Common Extended Advertising Payload.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExtPayload {
    pub adv_mode_bits: u8,
    /// Advertiser address, most significant byte first.
    pub adv_a: Option<[u8; 6]>,
    pub target_a: Option<[u8; 6]>,
    pub cte_info: Option<u8>,
    /// Advertising Data Info: (set id, data id).
    pub adi: Option<(u8, u16)>,
    pub aux_ptr: Option<AuxPtr>,
    pub sync_info: Option<SyncInfo>,
    pub tx_power: Option<i8>,
    pub acad: Vec<u8>,
    pub adv_data: Vec<u8>,
}

impl ExtPayload {
    pub fn adv_mode(&self) -> AdvMode {
        match self.adv_mode_bits & 3 {
            0 => AdvMode::NonConnNonScan,
            1 => AdvMode::Connectable,
            2 => AdvMode::Scannable,
            _ => AdvMode::Reserved,
        }
    }

    /// Parse the payload of a type-7 PDU. `None` when its lengths disagree.
    pub fn parse(p: &[u8]) -> Option<Self> {
        let first = *p.first()?;
        let hdr_len = (first & 0x3F) as usize;
        let mut out = ExtPayload {
            adv_mode_bits: first >> 6,
            ..Default::default()
        };
        if p.len() < 1 + hdr_len {
            return None;
        }
        let hdr = &p[1..1 + hdr_len];
        out.adv_data = p[1 + hdr_len..].to_vec();
        if hdr.is_empty() {
            return Some(out);
        }
        let flags = hdr[0];
        let mut at = 1usize;
        let mut take = |n: usize| -> Option<&[u8]> {
            let s = hdr.get(at..at + n)?;
            at += n;
            Some(s)
        };
        let addr = |s: &[u8]| {
            let mut a = [0u8; 6];
            for (i, b) in s.iter().rev().enumerate() {
                a[i] = *b;
            }
            a
        };
        if flags & 0x01 != 0 {
            out.adv_a = Some(addr(take(6)?));
        }
        if flags & 0x02 != 0 {
            out.target_a = Some(addr(take(6)?));
        }
        if flags & 0x04 != 0 {
            out.cte_info = Some(take(1)?[0]);
        }
        if flags & 0x08 != 0 {
            let s = take(2)?;
            let v = u16::from_le_bytes([s[0], s[1]]);
            out.adi = Some(((v >> 12) as u8, v & 0x0FFF));
        }
        if flags & 0x10 != 0 {
            out.aux_ptr = Some(AuxPtr::parse(take(3)?));
        }
        if flags & 0x20 != 0 {
            out.sync_info = Some(SyncInfo::parse(take(18)?));
        }
        if flags & 0x40 != 0 {
            out.tx_power = Some(take(1)?[0] as i8);
        }
        out.acad = hdr[at..].to_vec();
        Some(out)
    }

    /// Serialize back to PDU payload bytes (SyncInfo is not re-encoded).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut hdr = vec![0u8];
        let mut flags = 0u8;
        let rev = |a: &[u8; 6]| a.iter().rev().copied().collect::<Vec<u8>>();
        if let Some(a) = &self.adv_a {
            flags |= 0x01;
            hdr.extend(rev(a));
        }
        if let Some(a) = &self.target_a {
            flags |= 0x02;
            hdr.extend(rev(a));
        }
        if let Some(c) = self.cte_info {
            flags |= 0x04;
            hdr.push(c);
        }
        if let Some((sid, did)) = self.adi {
            flags |= 0x08;
            hdr.extend((((sid as u16) << 12) | (did & 0x0FFF)).to_le_bytes());
        }
        if let Some(p) = self.aux_ptr {
            flags |= 0x10;
            hdr.extend(p.to_bytes());
        }
        if let Some(t) = self.tx_power {
            flags |= 0x40;
            hdr.push(t as u8);
        }
        hdr.extend(&self.acad);
        hdr[0] = flags;
        let hdr_len = if flags == 0 && self.acad.is_empty() { 0 } else { hdr.len() };
        let mut out = vec![(self.adv_mode_bits << 6) | (hdr_len as u8 & 0x3F)];
        if hdr_len > 0 {
            out.extend(hdr);
        }
        out.extend(&self.adv_data);
        out
    }

    /// A complete PDU (header + payload) carrying this payload.
    pub fn to_pdu(&self, tx_add: bool, rx_add: bool) -> Vec<u8> {
        let payload = self.to_bytes();
        let mut pdu = AdvHeader {
            pdu_type: PDU_TYPE_EXT,
            ch_sel: false,
            tx_add,
            rx_add,
            length: payload.len() as u8,
        }
        .to_bytes()
        .to_vec();
        pdu.extend(payload);
        pdu
    }
}

/// What a PDU is, as far as one packet (plus the channel it came in on) tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PduKind {
    AdvExtInd,
    AuxAdvInd,
    AuxChainInd,
    AuxScanRsp,
    AuxSyncInd,
    AuxScanReq,
    AuxConnectReq,
    AuxConnectRsp,
    /// A legacy advertising PDU (type code).
    Legacy(u8),
}

impl PduKind {
    pub fn name(self) -> &'static str {
        match self {
            PduKind::AdvExtInd => "ADV_EXT_IND",
            PduKind::AuxAdvInd => "AUX_ADV_IND",
            PduKind::AuxChainInd => "AUX_CHAIN_IND",
            PduKind::AuxScanRsp => "AUX_SCAN_RSP",
            PduKind::AuxSyncInd => "AUX_SYNC_IND",
            PduKind::AuxScanReq => "AUX_SCAN_REQ",
            PduKind::AuxConnectReq => "AUX_CONNECT_REQ",
            PduKind::AuxConnectRsp => "AUX_CONNECT_RSP",
            PduKind::Legacy(0) => "ADV_IND",
            PduKind::Legacy(1) => "ADV_DIRECT_IND",
            PduKind::Legacy(2) => "ADV_NONCONN_IND",
            PduKind::Legacy(3) => "SCAN_REQ",
            PduKind::Legacy(4) => "SCAN_RSP",
            PduKind::Legacy(5) => "CONNECT_IND",
            PduKind::Legacy(6) => "ADV_SCAN_IND",
            PduKind::Legacy(_) => "RESERVED",
        }
    }

    /// Message `kind` (lower snake case).
    pub fn slug(self) -> String {
        self.name().to_ascii_lowercase()
    }

    /// Classify from the PDU type, the channel and the extended header.
    /// On a secondary channel a type-7 PDU with an advertiser address opens
    /// the auxiliary segment (AUX_ADV_IND; an AUX_SCAN_RSP looks the same and
    /// is recognised by the caller from the AUX_SCAN_REQ before it), and one
    /// without is a continuation (AUX_CHAIN_IND).
    pub fn classify(pdu_type: u8, channel: u8, ext: Option<&ExtPayload>) -> Self {
        let primary = crate::ll::is_primary(channel);
        match (pdu_type, primary) {
            (PDU_TYPE_EXT, true) => PduKind::AdvExtInd,
            (PDU_TYPE_EXT, false) => match ext {
                Some(e) if e.adv_a.is_none() && e.target_a.is_none() && e.adv_mode_bits == 0 => {
                    PduKind::AuxChainInd
                }
                _ => PduKind::AuxAdvInd,
            },
            (3, false) => PduKind::AuxScanReq,
            (5, false) => PduKind::AuxConnectReq,
            (8, _) => PduKind::AuxConnectRsp,
            (t, _) => PduKind::Legacy(t),
        }
    }
}

pub fn addr_string(a: &[u8; 6]) -> String {
    a.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

/// Address kind from the TxAdd/RxAdd bit and the two top address bits.
pub fn addr_type(a: &[u8; 6], random: bool) -> &'static str {
    if !random {
        return "public";
    }
    match a[0] >> 6 {
        0b11 => "random_static",
        0b01 => "random_resolvable",
        0b00 => "random_non_resolvable",
        _ => "random_reserved",
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Iterate the AD structures of advertising data: (AD type, value).
/// Stops at a zero length (early termination) or a truncated structure.
pub fn ad_structures(data: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let len = *rest.first()? as usize;
        if len == 0 || rest.len() < 1 + len {
            return None;
        }
        let (item, tail) = rest[1..].split_at(len);
        rest = tail;
        Some((item[0], &item[1..]))
    })
}

/// 16-bit service data (AD type 0x16) for `uuid`, if present.
pub fn service_data16(data: &[u8], uuid: u16) -> Option<&[u8]> {
    ad_structures(data).find_map(|(t, v)| {
        (t == 0x16 && v.len() >= 2 && u16::from_le_bytes([v[0], v[1]]) == uuid).then(|| &v[2..])
    })
}

/// ASTM F3411 / ASD-STAN EN 4709-002 broadcast Remote ID: service data for
/// UUID 0xFFFA whose first byte is the application code 0x0D. Returns the
/// message counter and the Open Drone ID message (or message pack) bytes.
pub fn remote_id_payload(data: &[u8]) -> Option<(u8, &[u8])> {
    let sd = service_data16(data, 0xFFFA)?;
    (sd.len() >= 3 && sd[0] == 0x0D).then(|| (sd[1], &sd[2..]))
}

fn uuid128(v: &[u8]) -> String {
    let h: Vec<String> = v.iter().rev().map(|b| format!("{b:02x}")).collect();
    let s = h.concat();
    format!("{}-{}-{}-{}-{}", &s[0..8], &s[8..12], &s[12..16], &s[16..20], &s[20..32])
}

fn ad_type_name(t: u8) -> &'static str {
    match t {
        0x01 => "flags",
        0x02 | 0x03 => "service_uuids_16",
        0x04 | 0x05 => "service_uuids_32",
        0x06 | 0x07 => "service_uuids_128",
        0x08 => "short_name",
        0x09 => "name",
        0x0A => "tx_power",
        0x16 => "service_data_16",
        0x19 => "appearance",
        0x1A => "advertising_interval",
        0x20 => "service_data_32",
        0x21 => "service_data_128",
        0x24 => "uri",
        0x2A => "mesh_message",
        0x2B => "mesh_beacon",
        0x2E => "broadcast_name",
        0x30 => "broadcast_code",
        0xFF => "manufacturer",
        _ => "other",
    }
}

/// Decode advertising data into readable fields. Adds `name`, `flags`,
/// `tx_power_dbm`, `appearance`, `service_uuids`, `service_data`,
/// `manufacturer` and `remote_id` to `out` as they appear, and `ad` with
/// every structure in order.
pub fn describe_adv_data(data: &[u8], out: &mut Map<String, Value>) {
    let mut ad = Vec::new();
    let mut uuids: Vec<Value> = Vec::new();
    let mut service_data: Vec<Value> = Vec::new();
    for (t, v) in ad_structures(data) {
        ad.push(json!({ "type": t, "name": ad_type_name(t), "data": hex(v) }));
        match t {
            0x01 if !v.is_empty() => {
                out.insert("flags".into(), json!(v[0]));
            }
            0x02 | 0x03 => uuids.extend(
                v.chunks_exact(2)
                    .map(|c| json!(format!("{:04x}", u16::from_le_bytes([c[0], c[1]])))),
            ),
            0x04 | 0x05 => uuids.extend(v.chunks_exact(4).map(|c| {
                json!(format!("{:08x}", u32::from_le_bytes([c[0], c[1], c[2], c[3]])))
            })),
            0x06 | 0x07 => uuids.extend(v.chunks_exact(16).map(|c| json!(uuid128(c)))),
            0x08 | 0x09 | 0x2E => {
                let name = String::from_utf8_lossy(v).trim_end_matches('\0').to_string();
                // A complete name wins over a shortened one.
                if t != 0x08 || !out.contains_key("name") {
                    out.insert("name".into(), json!(name));
                }
            }
            0x0A if !v.is_empty() => {
                out.insert("tx_power_dbm".into(), json!(v[0] as i8));
            }
            0x16 if v.len() >= 2 => service_data.push(json!({
                "uuid": format!("{:04x}", u16::from_le_bytes([v[0], v[1]])),
                "data": hex(&v[2..]),
            })),
            0x20 if v.len() >= 4 => service_data.push(json!({
                "uuid": format!("{:08x}", u32::from_le_bytes([v[0], v[1], v[2], v[3]])),
                "data": hex(&v[4..]),
            })),
            0x21 if v.len() >= 16 => service_data.push(json!({
                "uuid": uuid128(&v[..16]),
                "data": hex(&v[16..]),
            })),
            0x19 if v.len() >= 2 => {
                out.insert("appearance".into(), json!(u16::from_le_bytes([v[0], v[1]])));
            }
            0xFF if v.len() >= 2 => {
                out.insert(
                    "manufacturer".into(),
                    json!({
                        "company_id": format!("{:04x}", u16::from_le_bytes([v[0], v[1]])),
                        "data": hex(&v[2..]),
                    }),
                );
            }
            _ => {}
        }
    }
    if !uuids.is_empty() {
        out.insert("service_uuids".into(), Value::Array(uuids));
    }
    if !service_data.is_empty() {
        out.insert("service_data".into(), Value::Array(service_data));
    }
    if let Some((counter, msg)) = remote_id_payload(data) {
        out.insert(
            "remote_id".into(),
            json!({
                "standard": "ASTM F3411",
                "counter": counter,
                // Open Drone ID message type is the high nibble; 0xF is a pack.
                "message_type": msg.first().map(|b| b >> 4),
                "message": hex(msg),
            }),
        );
    }
    if !ad.is_empty() {
        out.insert("ad".into(), Value::Array(ad));
    }
}

/// Readable description of the extended header fields.
pub fn describe_ext(e: &ExtPayload, tx_add: bool, rx_add: bool, out: &mut Map<String, Value>) {
    out.insert("adv_mode".into(), json!(e.adv_mode().name()));
    if let Some(a) = &e.adv_a {
        out.insert("address".into(), json!(addr_string(a)));
        out.insert("address_type".into(), json!(addr_type(a, tx_add)));
    }
    if let Some(a) = &e.target_a {
        out.insert("target".into(), json!(addr_string(a)));
        out.insert("target_type".into(), json!(addr_type(a, rx_add)));
    }
    if let Some((sid, did)) = e.adi {
        out.insert("sid".into(), json!(sid));
        out.insert("did".into(), json!(did));
    }
    if let Some(p) = &e.aux_ptr {
        out.insert(
            "aux_ptr".into(),
            json!({
                "channel": p.channel,
                "freq_mhz": crate::ll::channel_freq_hz(p.channel).map(|f| f / 1_000_000),
                "phy": p.phy_name(),
                "offset_us": p.offset_us,
                "clock_accuracy": if p.ca { "0-50ppm" } else { "51-500ppm" },
            }),
        );
    }
    if let Some(s) = &e.sync_info {
        out.insert(
            "sync_info".into(),
            json!({
                "offset_us": s.offset_us,
                "interval_ms": s.interval_us as f64 / 1000.0,
                "channel_map": hex(&s.channel_map),
                "access_address": format!("{:08x}", s.access_address),
                "crc_init": format!("{:06x}", s.crc_init),
                "event_counter": s.event_counter,
            }),
        );
    }
    if let Some(t) = e.tx_power {
        out.insert("tx_power_dbm".into(), json!(t));
    }
    if let Some(c) = e.cte_info {
        out.insert("cte_info".into(), json!(c));
    }
    if !e.acad.is_empty() {
        out.insert("acad".into(), json!(hex(&e.acad)));
    }
}

/// The PHY as the names used in message details.
pub fn phy_json(phy: Phy) -> Value {
    json!(phy.name())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ExtPayload {
        ExtPayload {
            adv_mode_bits: 0,
            adv_a: Some([0xC0, 0x11, 0x22, 0x33, 0x44, 0x55]),
            adi: Some((3, 0x5A5)),
            aux_ptr: Some(AuxPtr { channel: 21, ca: true, offset_us: 2400, phy: 2 }),
            tx_power: Some(-4),
            adv_data: vec![0x02, 0x01, 0x06, 0x05, 0x09, b'x', b'n', b'g', b'!'],
            ..Default::default()
        }
    }

    #[test]
    fn ext_payload_round_trips() {
        let e = sample();
        let bytes = e.to_bytes();
        // 1 flags + 6 AdvA + 2 ADI + 3 AuxPtr + 1 TxPower.
        assert_eq!(bytes[0], 13);
        assert_eq!(bytes[1], 0x01 | 0x08 | 0x10 | 0x40);
        // AdvA goes out least significant byte first.
        assert_eq!(&bytes[2..8], &[0x55, 0x44, 0x33, 0x22, 0x11, 0xC0]);
        assert_eq!(ExtPayload::parse(&bytes), Some(e));
    }

    #[test]
    fn aux_ptr_units() {
        let p = AuxPtr { channel: 5, ca: false, offset_us: 600_000, phy: 1 };
        let b = p.to_bytes();
        assert_eq!(b[0] & 0x80, 0x80, "300 µs units for a long offset");
        assert_eq!(AuxPtr::parse(&b), p);
    }

    #[test]
    fn truncated_header_is_rejected() {
        let mut bytes = sample().to_bytes();
        bytes.truncate(6);
        assert_eq!(ExtPayload::parse(&bytes), None);
        // Header length says 13 but only the flags fit the declared fields.
        assert_eq!(ExtPayload::parse(&[0x02, 0x01, 0xAA]), None);
    }

    #[test]
    fn empty_header_is_all_data() {
        let e = ExtPayload::parse(&[0x00, 1, 2, 3]).unwrap();
        assert_eq!(e.adv_data, vec![1, 2, 3]);
        assert_eq!(e.to_bytes(), vec![0x00, 1, 2, 3]);
    }

    #[test]
    fn classification_by_channel_and_header() {
        let e = sample();
        assert_eq!(PduKind::classify(7, 37, Some(&e)), PduKind::AdvExtInd);
        assert_eq!(PduKind::classify(7, 21, Some(&e)), PduKind::AuxAdvInd);
        let chain = ExtPayload { adi: Some((3, 0x5A5)), ..Default::default() };
        assert_eq!(PduKind::classify(7, 9, Some(&chain)), PduKind::AuxChainInd);
        assert_eq!(PduKind::classify(3, 9, None), PduKind::AuxScanReq);
        assert_eq!(PduKind::classify(3, 38, None), PduKind::Legacy(3));
    }

    #[test]
    fn adv_data_fields_and_remote_id() {
        let mut data = vec![0x02, 0x01, 0x06, 0x04, 0x09, b'U', b'A', b'S'];
        // Service data, UUID 0xFFFA, app code 0x0D, counter 7, a Basic ID.
        let msg = [0x02u8, 0x12, b'1', b'5', b'9', b'6'];
        data.push(3 + 2 + msg.len() as u8);
        data.extend([0x16, 0xFA, 0xFF, 0x0D, 7]);
        data.extend(msg);
        let mut m = Map::new();
        describe_adv_data(&data, &mut m);
        assert_eq!(m["name"], "UAS");
        assert_eq!(m["flags"], 6);
        assert_eq!(m["remote_id"]["counter"], 7);
        assert_eq!(m["remote_id"]["message_type"], 0);
        assert_eq!(m["remote_id"]["message"], hex(&msg));
        assert_eq!(remote_id_payload(&data).unwrap().1, &msg);
        assert_eq!(ad_structures(&data).count(), 3);
    }

    #[test]
    fn address_types() {
        assert_eq!(addr_type(&[0xC0, 0, 0, 0, 0, 1], true), "random_static");
        assert_eq!(addr_type(&[0x40, 0, 0, 0, 0, 1], true), "random_resolvable");
        assert_eq!(addr_type(&[0x00, 0, 0, 0, 0, 1], true), "random_non_resolvable");
        assert_eq!(addr_type(&[0xC0, 0, 0, 0, 0, 1], false), "public");
    }
}
