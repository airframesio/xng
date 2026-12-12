//! ITC link packets.
//!
//! Field layouts come from the notes of two open monitors (itcmon and
//! OpenITC), not from a specification. Where those notes are unsure, the
//! field is kept raw. See docs/notes/ITC.md.

use crate::link::Burst;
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
    /// Everything after the identifier: switch positions, signal aspects
    /// and hazard detectors as packed bits. Which bit is which is set
    /// per unit by the railroad. In the real messages seen so far the
    /// first byte is 0x82 and the second a small number; what those two
    /// mean is not known.
    pub status: Vec<u8>,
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
    },
    Wayside(Wayside),
    Unicast(Unicast),
    /// Types without a known layout (slot request, acknowledgement,
    /// acquisition, 0x07, ...).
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
            },
            0x31 | 0x33 | 0x34 if p.len() >= 5 => {
                let id = p[..5].iter().fold(0u64, |a, &b| (a << 8) | u64::from(b));
                Packet::Wayside(Wayside {
                    response: ptype == 0x34,
                    id,
                    address: format!("7{id:012}"),
                    status: p[5..].to_vec(),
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
            Packet::Other { ptype: 0x01 } => "slot_request",
            Packet::Other { ptype: 0x03 } => "ack",
            Packet::Other { ptype: 0x04 } => "acquisition",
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
            } => {
                obj.insert("radio_id".into(), format!("{radio_id:06x}").into());
                obj.insert("sequence".into(), json!(sequence));
                obj.insert("slot_data".into(), hex(data).into());
            }
            Packet::Wayside(w) => {
                obj.insert("wayside".into(), w.address.clone().into());
                obj.insert("railroad".into(), json!(w.railroad()));
                obj.insert("line".into(), json!(w.line()));
                if let Some(mark) = railroad_mark(w.railroad()) {
                    obj.insert("railroad_mark".into(), mark.into());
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
                obj.insert("priority".into(), json!(u.priority));
                obj.insert("subtype".into(), json!(u.subtype));
                obj.insert("flags".into(), json!(u.flags));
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

/// Remembers each wayside unit's last status to tell a change from a
/// repeat (units repeat their status every few seconds).
#[derive(Default)]
pub struct WaysideTracker {
    last: HashMap<String, Vec<u8>>,
}

impl WaysideTracker {
    /// `None` the first time a unit is heard, then whether its status
    /// differs from the previous one.
    pub fn update(&mut self, w: &Wayside) -> Option<bool> {
        // Bound the table: a receiver hears a few hundred units at most.
        // Only a unit not heard before can push it over, and then the
        // rest is dropped (their next status counts as a first one).
        if self.last.len() >= 20_000 && !self.last.contains_key(&w.address) {
            self.last.clear();
        }
        self.last
            .insert(w.address.clone(), w.status.clone())
            .map(|old| old != w.status)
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
            status: vec![0xBD, 0xEF, 0],
        };
        assert_eq!((w.railroad(), w.line()), (802, 77));
        assert_eq!(t.update(&w), None);
        assert_eq!(t.update(&w), Some(false));
        w.status[0] = 0x3D;
        assert_eq!(t.update(&w), Some(true));
    }
}
