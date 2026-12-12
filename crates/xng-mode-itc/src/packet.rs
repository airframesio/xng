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
    /// The message header that follows the identifier in types 0x33
    /// and 0x34. Type 0x31 has none.
    pub header: Option<WaysideHeader>,
    /// The indication bits: switch positions, signal aspects and hazard
    /// detectors as packed fields. Which field is which is set per unit
    /// by the railroad; see [`crate::wayside`].
    pub status: Vec<u8>,
}

/// The 24 bits between a wayside unit's identifier and its device
/// codes (field sizes and meanings as in AAR S-9362).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaysideHeader {
    /// True when the unit will keep sending its periodic status; false
    /// when it is about to stop (it sends only while asked to).
    pub staying_on: bool,
    /// 1 for a periodic status, 2 for an answer to a status request.
    pub message_type: u8,
    pub version: u8,
    /// Low four bits of the time the message was made (seconds).
    pub time_mod16: u8,
    /// Message counter of the unit.
    pub sequence: u8,
}

impl WaysideHeader {
    pub fn parse(b: [u8; 3]) -> Self {
        Self {
            staying_on: b[0] & 0x80 != 0,
            message_type: (b[0] >> 1) & 0x3F,
            version: ((b[0] & 1) << 4) | (b[1] >> 4),
            time_mod16: b[1] & 0x0F,
            sequence: b[2],
        }
    }
}

/// One entry of a base control packet: a remote radio and the amount
/// granted to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grant {
    pub radio_id: u32,
    pub amount: u8,
}

/// Unicast packet between two radios: the link header and the segments
/// it carries (see [`crate::network`] for what they add up to).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unicast {
    pub transmitter: u32,
    pub receiver: u32,
    /// Serial number of the fragment the segments belong to.
    pub serial: u8,
    /// Position within the fragment of this packet's first segment.
    pub sequence: u8,
    pub priority: u8,
    /// Number of 12-byte segments the header announces.
    pub segments: u8,
    pub data: Vec<u8>,
}

impl Unicast {
    /// Reads the data of a type 0x70 packet (after the burst header,
    /// without the CRC).
    pub fn parse(p: &[u8]) -> Option<Self> {
        (p.len() >= 9).then(|| Unicast {
            transmitter: u24(p),
            receiver: u24(&p[3..6]),
            serial: p[6],
            sequence: p[7],
            priority: p[8] >> 4,
            segments: p[8] & 0xF,
            data: p[9..].to_vec(),
        })
    }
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
                // Type 0x31 has no header after the identifier. A 0x33
                // or 0x34 too short to hold one is not read as a status.
                let (header, status) = if ptype == 0x31 {
                    (None, &p[5..])
                } else if let Some(h) = p.get(5..8) {
                    (Some(WaysideHeader::parse([h[0], h[1], h[2]])), &p[8..])
                } else {
                    return other;
                };
                Packet::Wayside(Wayside {
                    response: ptype == 0x34,
                    id,
                    address: format!("7{id:012}"),
                    header,
                    status: status.to_vec(),
                })
            }
            0x70 => Unicast::parse(p).map_or(other, Packet::Unicast),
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
                if let Some(h) = w.header {
                    obj.insert("sequence".into(), json!(h.sequence));
                    obj.insert("staying_on".into(), json!(h.staying_on));
                    obj.insert("message_type".into(), json!(h.message_type));
                    obj.insert("time_mod16".into(), json!(h.time_mod16));
                }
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
                obj.insert("sequence".into(), json!(u.sequence));
                obj.insert("priority".into(), json!(u.priority));
                obj.insert("segments".into(), json!(u.segments));
                obj.insert("data".into(), hex(&u.data).into());
                let text = printable_runs(&u.data);
                if !text.is_empty() {
                    obj.insert("text".into(), text.into());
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
        let mut p = vec![1, 2, 3, 4, 5, 6, 0x80, 9, 0x31];
        p.extend_from_slice(b"\x01itc.b.loco\x02");
        let Packet::Unicast(u) = Packet::parse(&burst(0x70, p)) else {
            panic!()
        };
        assert_eq!((u.transmitter, u.receiver), (0x010203, 0x040506));
        assert_eq!(
            (u.serial, u.sequence, u.priority, u.segments),
            (0x80, 9, 3, 1)
        );
        assert_eq!(printable_runs(&u.data), "itc.b.loco");
        // An identifier too large for 12 digits keeps a consistent railroad.
        // A status type too short for its header is not read as one.
        assert!(matches!(
            Packet::parse(&burst(0x33, vec![0xFF; 6])),
            Packet::Other { ptype: 0x33 }
        ));
        let Packet::Wayside(w) = Packet::parse(&burst(0x33, vec![0xFF; 8])) else {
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
        // A real wayside status: the 24-bit header, then the device codes.
        let Packet::Wayside(w) = Packet::parse(&burst(
            0x33,
            vec![
                0xAA, 0x62, 0xAF, 0x9A, 0x59, 0x82, 0x07, 0x07, 0x7D, 0xEF, 0x00,
            ],
        )) else {
            panic!()
        };
        assert_eq!(
            w.header,
            Some(WaysideHeader {
                staying_on: true,
                message_type: 1,
                version: 0,
                time_mod16: 7,
                sequence: 7,
            })
        );
        assert_eq!(w.status, [0x7D, 0xEF, 0x00]);
        let (changed, reading) = WaysideTracker::default().observe(&w);
        assert_eq!(changed, None);
        assert_eq!(
            reading.unwrap().summary(),
            "sw1=normal sig1=stop sig2=stop sig3=stop"
        );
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
            header: Some(WaysideHeader::parse([0x82, 0x07, 1])),
            status: vec![0xBD, 0xEF, 0],
        };
        assert_eq!((w.railroad(), w.line()), (802, 77));
        assert_eq!(t.update(&w), None);
        assert_eq!(t.update(&w), Some(false));
        w.status[0] = 0x3D;
        assert_eq!(t.update(&w), Some(true));
    }
}
