//! ITC link packets.
//!
//! Field layouts come from the notes of two open monitors (itcmon and
//! OpenITC), not from a specification. Where those notes are unsure, the
//! field is kept raw. See docs/notes/ITC.md.

use crate::link::Burst;
use crate::wayside::{self, Guesser, Reading, WaysideBook};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// Name of a link packet type.
pub fn type_name(ptype: u8) -> &'static str {
    match ptype {
        0x01 => "slot request",
        0x02 => "base beacon",
        0x03 => "acknowledgement",
        0x04 => "acquisition",
        0x05 => "base control",
        0x06 => "time",
        0x31 | 0x33 => "wayside status",
        0x34 => "wayside status response",
        0x70 => "unicast",
        _ => "unknown",
    }
}

fn u24(p: &[u8]) -> u32 {
    (u32::from(p[0]) << 16) | (u32::from(p[1]) << 8) | u32::from(p[2])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A base station announcing itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Beacon {
    pub flags: u8,
    pub radio_id: u32,
    pub latitude: f64,
    pub longitude: f64,
    /// The base's own channel number.
    pub channel: u8,
    pub rate: u8,
    pub utilization: u8,
    pub flags2: u8,
    /// Six nearby channel numbers.
    pub channel_list: [u8; 6],
}

/// Wayside interface unit status broadcast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wayside {
    /// True for type 0x34, sent in answer to a status request.
    pub response: bool,
    /// The 40-bit identifier on the air.
    pub id: u64,
    /// The unit's identifier as the open monitors write it: 7, then the
    /// 40-bit number on the air as 12 decimal digits (railroad, line,
    /// unit).
    pub address: String,
    /// First byte after the identifier (0x82 in every real message seen;
    /// the open monitors read its top bit as a flag).
    pub flags: u8,
    /// Low four bits of the second byte: a small number (5 to 8 in the
    /// real messages) the open monitors treat as a time field.
    pub timer: u8,
    /// Message counter of the unit.
    pub sequence: u8,
    /// The indication bits: switch positions, signal aspects and hazard
    /// detectors as packed fields. Which field is which is set per unit
    /// by the railroad; see [`crate::wayside`].
    pub status: Vec<u8>,
}

/// One entry of a base control packet: a remote radio and the amount
/// granted to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grant {
    pub radio_id: u32,
    pub amount: u8,
}

/// The data of a unicast packet, as far as its layout is known.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnicastContent {
    /// Length the packet declares for its data. Larger than what this
    /// burst holds when the message continues in later bursts.
    pub declared_len: u16,
    /// Radio id inside the data (subtype 1).
    pub origin_radio: Option<u32>,
    /// Routing names, such as `l.up.up+1234`.
    pub names: Vec<String>,
    pub message: Option<InnerMessage>,
}

/// Header of the message carried in a unicast packet (subtype 0xE).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InnerMessage {
    pub header_version: u8,
    pub number: u16,
    pub version: u8,
    pub flags: u8,
    /// Length of the message body.
    pub length: u32,
    pub sequence: u32,
    pub time: Option<DateTime<Utc>>,
    pub qos: u16,
    /// Body bytes present in this burst.
    pub body: Vec<u8>,
}

/// Unicast packet between two radios.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unicast {
    pub transmitter: u32,
    pub receiver: u32,
    pub flags: u8,
    pub serial: u8,
    pub priority: u8,
    pub subtype: u8,
    pub data: Vec<u8>,
}

impl Unicast {
    /// Reads the data by the layouts the open monitor itcmon publishes
    /// for subtypes 1 and 0xE. `None` for other subtypes or when the
    /// bytes do not fit. Not checked on a real packet yet.
    pub fn content(&self) -> Option<UnicastContent> {
        let d = &self.data;
        if d.len() < 3 {
            return None;
        }
        let mut c = UnicastContent {
            declared_len: u16::from_be_bytes([d[1], d[2]]),
            ..Default::default()
        };
        match self.subtype {
            0x1 => {
                // 5 unknown bytes, radio id, 1 unknown, length-prefixed name.
                if d.len() < 13 {
                    return None;
                }
                c.origin_radio = Some(u24(&d[8..11]));
                let n = usize::from(d[12]);
                let name = d.get(13..13 + n)?;
                if !name.iter().all(|b| (0x20..0x7F).contains(b)) {
                    return None;
                }
                c.names.push(String::from_utf8_lossy(name).into_owned());
            }
            0xE => {
                // 7 unknown bytes, two zero-terminated names, then the
                // message header.
                let mut at = 10;
                for _ in 0..2 {
                    let rest = d.get(at..)?;
                    let end = rest.iter().position(|&b| b == 0)?;
                    if !rest[..end].iter().all(|b| (0x20..0x7F).contains(b)) {
                        return None;
                    }
                    c.names
                        .push(String::from_utf8_lossy(&rest[..end]).into_owned());
                    at += end + 1;
                }
                if let Some(h) = d.get(at..at + 18) {
                    let secs = u32::from_be_bytes([h[12], h[13], h[14], h[15]]);
                    c.message = Some(InnerMessage {
                        header_version: h[0],
                        number: u16::from_be_bytes([h[1], h[2]]),
                        version: h[3],
                        flags: h[4],
                        length: u24(&h[5..8]),
                        sequence: u32::from_be_bytes([h[8], h[9], h[10], h[11]]),
                        time: DateTime::from_timestamp(i64::from(secs), 0),
                        qos: u16::from_be_bytes([h[16], h[17]]),
                        body: d[at + 18..].to_vec(),
                    });
                }
            }
            _ => return None,
        }
        Some(c)
    }
}

/// Locomotive named by a routing name such as `l.up.up+1234`: the third
/// dotted part, upper case, `+` as a space ("UP 1234").
pub fn locomotive_name(routing: &str) -> Option<String> {
    let mut parts = routing.split('.');
    if parts.next()? != "l" {
        return None;
    }
    parts.next()?;
    let unit = parts.next()?;
    (!unit.is_empty()).then(|| unit.replace('+', " ").to_ascii_uppercase())
}

/// Names of the inner message numbers that are public (FRA reports and
/// the open monitors' lists). Only the common ones.
pub fn message_name(number: u16) -> Option<&'static str> {
    Some(match number {
        1 => "time",
        20 => "locomotive location",
        21 => "end-of-train location",
        40 => "subscribe",
        41 => "unsubscribe",
        42 => "subscribe confirmation",
        43 => "unsubscribe confirmation",
        500 => "PTC status",
        510 => "track database information",
        514 => "track database data",
        520 => "train consist summary",
        521 => "locomotive run status",
        523 => "train and crew data",
        530 => "current position",
        531 => "train route",
        532 => "target list",
        533 => "speed restriction list",
        534 => "speed restriction data",
        612 => "track request",
        614 => "track database data request",
        620 => "train consist summary request",
        621 => "locomotive run status request",
        623 => "train and crew data request",
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum Packet {
    Beacon(Beacon),
    /// UTC broadcast by a base.
    Time {
        radio_id: u32,
        time: Option<DateTime<Utc>>,
    },
    /// Slot plan sent by a base at the start of a superframe.
    Control {
        radio_id: u32,
        sequence: u8,
        data: Vec<u8>,
        /// Remotes granted capacity in this frame, when the data has the
        /// layout seen in real packets (see [`parse_grants`]).
        grants: Option<Vec<Grant>>,
    },
    /// Slot request (0x01), acknowledgement (0x03) or acquisition (0x04)
    /// between a remote and a base: only the two radio ids are known.
    Remote {
        ptype: u8,
        transmitter: u32,
        receiver: u32,
        rest: Vec<u8>,
    },
    Wayside(Wayside),
    Unicast(Unicast),
    /// Types without a known layout (0x07, ...).
    Other {
        ptype: u8,
    },
}

impl Packet {
    pub fn parse(burst: &Burst) -> Self {
        let p = &burst.payload;
        let ptype = burst.header.ptype;
        let other = Packet::Other { ptype };
        match ptype {
            0x02 if p.len() >= 22 => {
                let lat = i32::from_be_bytes([p[4], p[5], p[6], p[7]]);
                let lon = i32::from_be_bytes([p[8], p[9], p[10], p[11]]);
                Packet::Beacon(Beacon {
                    flags: p[0],
                    radio_id: u24(&p[1..4]),
                    latitude: f64::from(lat) / 600_000.0,
                    longitude: f64::from(lon) / 600_000.0,
                    channel: p[12],
                    rate: p[13],
                    utilization: p[14],
                    flags2: p[15],
                    channel_list: [p[16], p[17], p[18], p[19], p[20], p[21]],
                })
            }
            0x06 if p.len() >= 9 => Packet::Time {
                radio_id: u24(p),
                time: NaiveDate::from_ymd_opt(
                    2000 + i32::from(p[3]),
                    u32::from(p[4]),
                    u32::from(p[5]),
                )
                .and_then(|d| d.and_hms_opt(u32::from(p[6]), u32::from(p[7]), u32::from(p[8])))
                .map(|t| t.and_utc()),
            },
            0x05 if p.len() >= 4 => Packet::Control {
                radio_id: u24(p),
                sequence: p[3],
                data: p[4..].to_vec(),
                grants: parse_grants(&p[4..]),
            },
            0x01 | 0x03 if p.len() >= 6 => Packet::Remote {
                ptype,
                transmitter: u24(p),
                receiver: u24(&p[3..6]),
                rest: p[6..].to_vec(),
            },
            0x04 if p.len() >= 7 => Packet::Remote {
                ptype,
                transmitter: u24(&p[1..4]),
                receiver: u24(&p[4..7]),
                rest: p[7..].to_vec(),
            },
            0x31 | 0x33 | 0x34 if p.len() >= 5 => {
                let id = p[..5].iter().fold(0u64, |a, &b| (a << 8) | u64::from(b));
                // Type 0x31 has the indication bits right after the
                // identifier; 0x33 and 0x34 have three bytes before them.
                let lead = if ptype == 0x31 { 0 } else { 3 };
                let head = |i: usize| {
                    if lead == 3 {
                        p.get(5 + i).copied()
                    } else {
                        None
                    }
                };
                Packet::Wayside(Wayside {
                    response: ptype == 0x34,
                    id,
                    address: format!("7{id:012}"),
                    flags: head(0).unwrap_or(0),
                    timer: head(1).unwrap_or(0) & 0x0F,
                    sequence: head(2).unwrap_or(0),
                    status: p.get(5 + lead..).unwrap_or(&[]).to_vec(),
                })
            }
            0x70 if p.len() >= 9 => Packet::Unicast(Unicast {
                transmitter: u24(p),
                receiver: u24(&p[3..6]),
                flags: p[6],
                serial: p[7],
                priority: p[8] >> 4,
                subtype: p[8] & 0xF,
                data: p[9..].to_vec(),
            }),
            _ => other,
        }
    }

    /// Message kind for the output.
    pub fn kind(&self) -> &'static str {
        match self {
            Packet::Beacon(_) => "beacon",
            Packet::Time { .. } => "time",
            Packet::Control { .. } => "control",
            Packet::Wayside(w) if w.response => "wayside_response",
            Packet::Wayside(_) => "wayside",
            Packet::Unicast(_) => "unicast",
            Packet::Remote { ptype: 0x01, .. } | Packet::Other { ptype: 0x01 } => "slot_request",
            Packet::Remote { ptype: 0x03, .. } | Packet::Other { ptype: 0x03 } => "ack",
            Packet::Remote { .. } | Packet::Other { ptype: 0x04 } => "acquisition",
            Packet::Other { .. } => "other",
        }
    }

    pub(crate) fn fill_details(&self, obj: &mut Map<String, Value>) {
        match self {
            Packet::Beacon(b) => {
                obj.insert("radio_id".into(), format!("{:06x}", b.radio_id).into());
                obj.insert("latitude".into(), json!(b.latitude));
                obj.insert("longitude".into(), json!(b.longitude));
                obj.insert("channel".into(), json!(b.channel));
                obj.insert(
                    "channel_frequency_hz".into(),
                    json!(crate::channels::frequency_hz(u32::from(b.channel))),
                );
                obj.insert("base_rate".into(), json!(b.rate));
                obj.insert("utilization".into(), json!(b.utilization));
                obj.insert("channel_list".into(), json!(b.channel_list));
                obj.insert("flags".into(), json!(b.flags));
            }
            Packet::Time { radio_id, time } => {
                obj.insert("radio_id".into(), format!("{radio_id:06x}").into());
                if let Some(t) = time {
                    obj.insert("time_utc".into(), t.to_rfc3339().into());
                }
            }
            Packet::Control {
                radio_id,
                sequence,
                data,
                grants,
            } => {
                obj.insert("radio_id".into(), format!("{radio_id:06x}").into());
                obj.insert("sequence".into(), json!(sequence));
                obj.insert("slot_data".into(), hex(data).into());
                if let Some(g) = grants {
                    let total: u32 = g.iter().map(|g| u32::from(g.amount)).sum();
                    obj.insert("granted_total".into(), json!(total));
                    obj.insert(
                        "grants".into(),
                        g.iter()
                            .map(|g| json!({"radio_id": format!("{:06x}", g.radio_id), "amount": g.amount}))
                            .collect::<Vec<_>>()
                            .into(),
                    );
                }
            }
            Packet::Remote {
                transmitter,
                receiver,
                rest,
                ..
            } => {
                obj.insert("transmitter".into(), format!("{transmitter:06x}").into());
                obj.insert("receiver".into(), format!("{receiver:06x}").into());
                obj.insert("data".into(), hex(rest).into());
            }
            Packet::Wayside(w) => {
                obj.insert("wayside".into(), w.address.clone().into());
                obj.insert("railroad".into(), json!(w.railroad()));
                obj.insert("line".into(), json!(w.line()));
                if let Some(mark) = railroad_mark(w.railroad()) {
                    obj.insert("railroad_mark".into(), mark.into());
                }
                obj.insert("sequence".into(), json!(w.sequence));
                obj.insert("status".into(), hex(&w.status).into());
                obj.insert("bits_set".into(), json!(w.bits_set()));
            }
            Packet::Unicast(u) => {
                obj.insert(
                    "transmitter".into(),
                    format!("{:06x}", u.transmitter).into(),
                );
                obj.insert("receiver".into(), format!("{:06x}", u.receiver).into());
                obj.insert("serial".into(), json!(u.serial));
                obj.insert("priority".into(), json!(u.priority));
                obj.insert("subtype".into(), json!(u.subtype));
                obj.insert("flags".into(), json!(u.flags));
                obj.insert("data".into(), hex(&u.data).into());
                let text = printable_runs(&u.data);
                if !text.is_empty() {
                    obj.insert("text".into(), text.into());
                }
                if let Some(c) = u.content() {
                    obj.insert("declared_length".into(), json!(c.declared_len));
                    if let Some(r) = c.origin_radio {
                        obj.insert("origin_radio".into(), format!("{r:06x}").into());
                    }
                    if let Some(loco) = c.names.iter().find_map(|n| locomotive_name(n)) {
                        obj.insert("locomotive".into(), loco.into());
                    }
                    obj.insert("names".into(), json!(c.names));
                    if let Some(m) = c.message {
                        obj.insert("message_number".into(), json!(m.number));
                        if let Some(n) = message_name(m.number) {
                            obj.insert("message_name".into(), n.into());
                        }
                        obj.insert("message_version".into(), json!(m.version));
                        obj.insert("message_sequence".into(), json!(m.sequence));
                        obj.insert("message_length".into(), json!(m.length));
                        if let Some(t) = m.time {
                            obj.insert("message_time_utc".into(), t.to_rfc3339().into());
                        }
                        // A body shorter than declared continues in
                        // later bursts, which are not joined here.
                        obj.insert(
                            "message_complete".into(),
                            json!(m.body.len() as u32 >= m.length),
                        );
                        obj.insert("message_body".into(), hex(&m.body).into());
                    }
                }
            }
            Packet::Other { .. } => {}
        }
    }
}

/// Reads the data of a base control packet (after the radio id and the
/// sequence byte) by the layout worked out from 101 real packets: one
/// byte of unknown use (zero in all but two), a total, two bytes of
/// unknown use, a byte whose low six bits count the entries, three more
/// bytes, then per entry a 24-bit radio id and one byte. The total is
/// the sum of the entries' bytes in every real packet, which is what
/// makes this reading safe: `None` when the length or the total does
/// not agree.
///
/// What the amounts count (slots, most likely) is not confirmed.
pub fn parse_grants(data: &[u8]) -> Option<Vec<Grant>> {
    if data.len() < 8 {
        return None;
    }
    let count = usize::from(data[4] & 0x3F);
    if data.len() != 8 + 4 * count {
        return None;
    }
    let grants: Vec<Grant> = data[8..]
        .chunks_exact(4)
        .map(|e| Grant {
            radio_id: u24(e),
            amount: e[3],
        })
        .collect();
    let total: u32 = grants.iter().map(|g| u32::from(g.amount)).sum();
    (total == u32::from(data[1])).then_some(grants)
}

/// Reporting mark for the railroad numbers the open monitors have
/// confirmed on ITC. The numbers follow the ATCS scheme for the large
/// railroads, but newer assignments differ from the old ATCS list, so
/// that list is not used here.
pub fn railroad_mark(number: u16) -> Option<&'static str> {
    match number {
        22 | 76 | 777 => Some("BNSF"),
        103 => Some("CN"),
        105 => Some("CP"),
        125 => Some("CSX"),
        340 => Some("SCAX"),
        400 | 712 => Some("KCS"),
        550 => Some("NS"),
        802 => Some("UP"),
        _ => None,
    }
}

impl Wayside {
    /// Railroad number: the three digits after the leading 7. Taken
    /// from the number, so an identifier too large for 12 digits (not
    /// seen so far) gives a number above 999 and no reporting mark.
    pub fn railroad(&self) -> u16 {
        (self.id / 1_000_000_000) as u16
    }

    /// The three digits after the railroad (a line or area of it).
    pub fn line(&self) -> u16 {
        (self.id / 1_000_000 % 1000) as u16
    }

    /// Positions of the status bits that are 1; bit 0 is the most
    /// significant bit of the first byte (the order fields are packed in).
    pub fn bits_set(&self) -> Vec<usize> {
        (0..self.status.len() * 8)
            .filter(|&i| self.status[i / 8] >> (7 - i % 8) & 1 == 1)
            .collect()
    }
}

/// Runs of 4 or more printable characters, joined with spaces. Unicast
/// packets carry routing names (such as message queue addresses) in text.
fn printable_runs(data: &[u8]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut run = String::new();
    for &b in data.iter().chain(std::iter::once(&0)) {
        if (0x20..0x7F).contains(&b) {
            run.push(b as char);
        } else {
            if run.trim().len() >= 4 {
                out.push(run.trim().to_string());
            }
            run.clear();
        }
    }
    out.join(" ")
}

/// What the tracker knows about one unit.
#[derive(Default)]
struct UnitState {
    status: Vec<u8>,
    guesser: Guesser,
}

/// Remembers each wayside unit's last status to tell a change from a
/// repeat (units repeat their status every few seconds), and works out
/// how to read its indication bits.
#[derive(Default)]
pub struct WaysideTracker {
    last: HashMap<String, UnitState>,
    book: WaysideBook,
}

impl WaysideTracker {
    /// A tracker that names fields from `book` where it lists the unit.
    pub fn with_book(book: WaysideBook) -> Self {
        Self {
            last: HashMap::new(),
            book,
        }
    }

    /// `None` the first time a unit is heard, then whether its
    /// indication bits differ from the previous ones.
    pub fn update(&mut self, w: &Wayside) -> Option<bool> {
        self.observe(w).0
    }

    /// As [`Self::update`], and the message read into named fields
    /// (from the book, or from the best guess so far).
    pub fn observe(&mut self, w: &Wayside) -> (Option<bool>, Option<Reading>) {
        // Bound the table: a receiver hears a few hundred units at most.
        // Only a unit not heard before can push it over, and then the
        // rest is dropped (their next status counts as a first one).
        if self.last.len() >= 20_000 && !self.last.contains_key(&w.address) {
            self.last.clear();
        }
        let known = self.last.contains_key(&w.address);
        let unit = self.last.entry(w.address.clone()).or_default();
        let changed = known.then(|| unit.status != w.status);
        unit.status.clone_from(&w.status);
        unit.guesser.update(&w.status);
        let stop_is_15 = railroad_mark(w.railroad()) != Some("KCS");
        let reading = wayside::reading(
            &self.book,
            &w.address,
            &w.status,
            unit.guesser.best(),
            stop_is_15,
        );
        (changed, reading)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::Header;

    fn burst(ptype: u8, payload: Vec<u8>) -> Burst {
        Burst {
            header: Header {
                length: payload.len() + 2,
                mode: 1,
                ptype,
            },
            payload,
            trailer: None,
            crc_ok: true,
            corrected: 0,
            failed_blocks: 0,
        }
    }

    /// The beacon fields published in the OpenITC notes for base 38282D.
    #[test]
    fn beacon_fields() {
        let lat = (41.831817f64 * 600_000.0).round() as i32;
        let lon = (-80.768800f64 * 600_000.0).round() as i32;
        let mut p = vec![0u8, 0x38, 0x28, 0x2D];
        p.extend_from_slice(&lat.to_be_bytes());
        p.extend_from_slice(&lon.to_be_bytes());
        p.extend_from_slice(&[142, 1, 18, 0, 167, 166, 165, 153, 142, 127]);
        let Packet::Beacon(b) = Packet::parse(&burst(2, p)) else {
            panic!()
        };
        assert_eq!(b.radio_id, 0x38282D);
        assert!((b.latitude - 41.831817).abs() < 1e-5);
        assert!((b.longitude + 80.7688).abs() < 1e-5);
        assert_eq!(b.channel, 142);
        assert_eq!(b.channel_list, [167, 166, 165, 153, 142, 127]);
    }

    /// Control and unicast layouts as the open monitors describe them
    /// (not seen with a good CRC in the real recording).
    #[test]
    fn control_and_unicast_fields() {
        let Packet::Control {
            radio_id,
            sequence,
            data,
            ..
        } = Packet::parse(&burst(5, vec![0x38, 0x28, 0x2D, 7, 0xAA, 0xBB]))
        else {
            panic!()
        };
        assert_eq!((radio_id, sequence, data), (0x38282D, 7, vec![0xAA, 0xBB]));
        let mut p = vec![1, 2, 3, 4, 5, 6, 0x80, 9, 0x3E];
        p.extend_from_slice(b"\x00\x01itc.b.loco\x00\x02");
        let Packet::Unicast(u) = Packet::parse(&burst(0x70, p)) else {
            panic!()
        };
        assert_eq!((u.transmitter, u.receiver), (0x010203, 0x040506));
        assert_eq!(
            (u.flags, u.serial, u.priority, u.subtype),
            (0x80, 9, 3, 0xE)
        );
        assert_eq!(printable_runs(&u.data), "itc.b.loco");
        // An identifier too large for 12 digits keeps a consistent railroad.
        let Packet::Wayside(w) = Packet::parse(&burst(0x33, vec![0xFF; 6])) else {
            panic!()
        };
        assert_eq!(w.railroad(), 1099);
        assert!(railroad_mark(w.railroad()).is_none());
    }

    /// Two packets from the off-air base channel recording in the corpus
    /// (`ptc_sigidwiki_ch114_96k.cs16`, recorded 2015-12-13 from 20:35:48 UTC).
    #[test]
    fn real_base_packets() {
        let Packet::Time { radio_id, time } = Packet::parse(&burst(
            6,
            vec![0x18, 0x58, 0x72, 0x0F, 0x0C, 0x0D, 0x14, 0x24, 0x06],
        )) else {
            panic!()
        };
        assert_eq!(radio_id, 0x185872);
        assert_eq!(time.unwrap().to_rfc3339(), "2015-12-13T20:36:06+00:00");
        let Packet::Control {
            radio_id,
            sequence,
            data,
            ..
        } = Packet::parse(&burst(
            5,
            vec![
                0x18, 0x58, 0x72, 0x0A, 0x00, 0x00, 0x40, 0x40, 0xC0, 0xF0, 0x00, 0x00,
            ],
        ))
        else {
            panic!()
        };
        assert_eq!((radio_id, sequence, data.len()), (0x185872, 10, 8));
        // A real control packet with two entries: the total (0x000a) is
        // the sum of the amounts.
        let Packet::Control { grants, .. } = Packet::parse(&burst(
            5,
            vec![
                0x18, 0x58, 0x72, 0x21, 0x00, 0x0A, 0x00, 0x00, 0xC2, 0x80, 0x00, 0x00, 0x1D, 0x44,
                0x19, 0x06, 0x29, 0x07, 0x21, 0x04,
            ],
        )) else {
            panic!()
        };
        assert_eq!(
            grants.unwrap(),
            vec![
                Grant {
                    radio_id: 0x1D4419,
                    amount: 6
                },
                Grant {
                    radio_id: 0x290721,
                    amount: 4
                }
            ]
        );
        // A total that disagrees is not read as entries.
        assert_eq!(parse_grants(&[0, 9, 0, 0, 0xC1, 0, 0, 0, 1, 2, 3, 4]), None);
        // Two real packets with a first byte that is not zero.
        assert_eq!(
            parse_grants(&[0x04, 0x08, 0, 0, 0xC1, 0xC0, 0, 0, 0x49, 0x05, 0x8A, 0x08])
                .map(|g| g.len()),
            Some(1)
        );
        assert_eq!(
            parse_grants(&[0x09, 0, 0, 0, 0xC0, 0x80, 0, 0]),
            Some(vec![])
        );
        // A real slot request: remote a38073 to base 1857a7.
        let Packet::Remote {
            transmitter,
            receiver,
            ..
        } = Packet::parse(&burst(
            1,
            vec![0xA3, 0x80, 0x73, 0x18, 0x57, 0xA7, 0x00, 0x00, 0x2D],
        ))
        else {
            panic!()
        };
        assert_eq!((transmitter, receiver), (0xA38073, 0x1857A7));
        // A real wayside status: flag byte, timer, counter, then the bits.
        let Packet::Wayside(w) = Packet::parse(&burst(
            0x33,
            vec![
                0xAA, 0x62, 0xAF, 0x9A, 0x59, 0x82, 0x07, 0x07, 0x7D, 0xEF, 0x00,
            ],
        )) else {
            panic!()
        };
        assert_eq!(
            (w.flags, w.timer, w.sequence, w.status.as_slice()),
            (0x82, 7, 7, &[0x7D, 0xEF, 0x00][..])
        );
        let (changed, reading) = WaysideTracker::default().observe(&w);
        assert_eq!(changed, None);
        assert_eq!(
            reading.unwrap().summary(),
            "sw1=normal sig1=stop sig2=stop sig3=stop"
        );
    }

    #[test]
    fn unicast_content() {
        // Built from the layout the open monitors publish; no real
        // unicast packet with a good CRC is in the corpus.
        let mut d = vec![0x00, 0x00, 0x40, 1, 2, 3, 4, 5, 6, 7];
        d.extend_from_slice(b"l.up.up+1234\0b.up.office\0");
        d.extend_from_slice(&[4, 0x02, 0x09, 1, 0, 0, 0, 3, 0, 0, 0, 9]);
        d.extend_from_slice(&1_450_039_000u32.to_be_bytes());
        d.extend_from_slice(&[0, 1, 0xAA, 0xBB]);
        let u = Unicast {
            transmitter: 1,
            receiver: 2,
            flags: 0,
            serial: 0,
            priority: 3,
            subtype: 0xE,
            data: d,
        };
        let c = u.content().unwrap();
        assert_eq!(c.names, ["l.up.up+1234", "b.up.office"]);
        assert_eq!(locomotive_name(&c.names[0]).as_deref(), Some("UP 1234"));
        let m = c.message.unwrap();
        assert_eq!((m.number, m.length, m.sequence), (521, 3, 9));
        assert_eq!(message_name(m.number), Some("locomotive run status"));
        assert_eq!(m.time.unwrap().to_rfc3339(), "2015-12-13T20:36:40+00:00");
        assert_eq!(m.body, [0xAA, 0xBB]);
    }

    #[test]
    fn time_and_tracker() {
        let Packet::Time { radio_id, time } =
            Packet::parse(&burst(6, vec![1, 2, 3, 26, 12, 12, 18, 30, 5]))
        else {
            panic!()
        };
        assert_eq!(radio_id, 0x010203);
        assert_eq!(time.unwrap().to_rfc3339(), "2026-12-12T18:30:05+00:00");
        let mut t = WaysideTracker::default();
        let mut w = Wayside {
            response: false,
            id: 802_077_509_103,
            address: "7802077509103".into(),
            flags: 0x82,
            timer: 7,
            sequence: 1,
            status: vec![0xBD, 0xEF, 0],
        };
        assert_eq!((w.railroad(), w.line()), (802, 77));
        assert_eq!(t.update(&w), None);
        assert_eq!(t.update(&w), Some(false));
        w.status[0] = 0x3D;
        assert_eq!(t.update(&w), Some(true));
    }
}
