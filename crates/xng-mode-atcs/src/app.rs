//! ATCS application messages: what the user data of a datagram means.
//!
//! ```text
//! octet 1    message number in the top 7 bits (counted per destination),
//!            low bit: more parts follow
//! octet 2    part number from 1, low bit: end-to-end acknowledgement
//!            requested
//! octet 3    number of parts, low bit: vital (the packet then ends with
//!            a 4-octet CRC, which is cut off here and not checked)
//! octet 4-5  label: message group (7 bits), then a 9-bit number written
//!            as major.minor with a 6-bit minor. 12 8B is 9.2.11.
//! octet 6    version of the message layout
//! ...        data for that label
//! ```
//!
//! The first three octets are the S-5800 transport header. S-5800 does not
//! say how the label's two octets split; the split used here reproduces
//! the three published values below and every label number S-5800 quotes.
//! Message names are the ones S-5800 mentions, about fifty; the rest of
//! the list is in the AAR message formats specification.
//!
//! The label values and the code line layouts below are the ones the public
//! Siemens R/Link manual (COM-00-94-03, appendix A) prints: controls
//! 9.0.1 (`1201`), indications 9.2.11 (`128B`) and recalls 9.1.8 (`1248`),
//! each followed by a version octet, and for controls and indications a
//! byte count, the number of bits used in the last byte, and the bytes.
//! Union Pacific indications on the real recordings carry one more octet
//! (00) between the version and the byte count; both layouts are accepted
//! when the lengths agree and nothing is guessed when they do not.
//!
//! What each control or indication bit means (a switch, a signal, a track
//! circuit) is wired per location by the railroad and is not in any
//! standard, so bits are reported by number: bit 0 is the least
//! significant bit of the first byte, bit 8 of the second, and so on.

use serde::Serialize;

/// A message label: group, then number as major.minor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Label {
    pub group: u8,
    pub major: u8,
    pub minor: u8,
}

impl Label {
    pub fn from_octets(a: u8, b: u8) -> Self {
        Self {
            group: a >> 1,
            major: ((a & 1) << 2) | (b >> 6),
            minor: b & 0x3F,
        }
    }

    pub fn octets(self) -> [u8; 2] {
        [
            (self.group << 1) | (self.major >> 2),
            ((self.major & 3) << 6) | self.minor,
        ]
    }

    /// Name of the message, for the labels xng knows.
    pub fn name(self) -> Option<&'static str> {
        Some(match (self.group, self.major, self.minor) {
            (4, 1, 1) => "query for self test",
            (4, 1, 2) => "query for health report",
            (4, 1, 4) => "query health list",
            (4, 1, 5) => "query self test list",
            (4, 1, 6) => "device reset request",
            (4, 2, 1) => "self test results",
            (4, 2, 2) => "health report",
            (4, 2, 3) => "malfunction report",
            (4, 2, 8) => "graceful shutdown notice",
            (4, 2, 11) => "health list",
            (4, 2, 12) => "self test list",
            (4, 3, 1) => "set health reporting rate",
            (9, 0, 1) => "code line control",
            (9, 1, 8) => "code line recall",
            (9, 2, 11) => "code line indication",
            (17, 1, 1) => "query frequency",
            (17, 2, 1) => "frequency response",
            (17, 2, 2) => "lost contact",
            (17, 2, 3) => "regained contact",
            (17, 3, 1) => "coverage status",
            (17, 3, 3) => "set frequency",
            (17, 3, 4) => "reset radio",
            (17, 3, 5) => "request radio reset",
            (17, 3, 6) => "define capabilities",
            (21, 3, 1) => "protocol test command",
            (21, 4, 1) => "protocol test result",
            (106, 4, 1) => "end-to-end acknowledgement",
            (106, 4, 2) => "selective non-acknowledgement",
            (106, 4, 3) => "receiver abort",
            (106, 4, 4) => "receiver reject",
            (106, 4, 5) => "transmitter abort",
            (106, 4, 6) => "receiver delay request",
            (106, 4, 7) => "session control",
            (106, 4, 8) => "presentation reject",
            (106, 4, 9) => "enter RF polled mode",
            (106, 4, 11) => "RF poll",
            (106, 4, 12) => "base turn off transmitter",
            (106, 4, 13) => "global search",
            (106, 4, 14) => "contact notice",
            (106, 4, 15) => "stop traffic for time mark",
            (106, 4, 16) => "deny control",
            (106, 4, 17) => "pull control",
            (106, 4, 18) => "push control",
            (106, 4, 19) => "request directory assistance",
            (106, 4, 20) => "directory assistance",
            (106, 4, 21) => "request shared assistance",
            (106, 4, 22) => "shared assistance",
            (106, 4, 23) => "global notice",
            (106, 4, 24) => "no contact",
            (106, 4, 25) => "cluster controller control list",
            (107, 1, 1) => "address table request",
            (107, 4, 1) => "address table reply",
            (107, 4, 3) => "send cluster controller identification",
            _ => return None,
        })
    }

    /// What the major number says about a message: S-5800's labels use 1
    /// for queries, 2 for reports and responses, 3 for commands and 4 for
    /// network signalling.
    pub fn class(self) -> Option<&'static str> {
        match self.major {
            1 => Some("query"),
            2 => Some("report"),
            3 => Some("command"),
            4 => Some("network"),
            _ => None,
        }
    }
}

impl std::fmt::Display for Label {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.group, self.major, self.minor)
    }
}

/// Code line traffic between a dispatch office and a control point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodeLine {
    /// "control" (office to field), "indication" (field to office) or
    /// "recall" (office asks the field to send its indications again).
    pub kind: &'static str,
    /// Control or indication bytes as sent.
    #[serde(with = "crate::hex_bytes")]
    pub bytes: Vec<u8>,
    /// Number of bits in use (the last byte may be partly used).
    pub bit_count: u16,
    /// Bits that are 1 (bit 0 = least significant bit of the first byte).
    pub bits_set: Vec<u16>,
}

/// A decoded application message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppMessage {
    /// Sender's message number, mod 128.
    pub message_number: u8,
    /// More parts of this message follow.
    pub more: bool,
    /// Part number of a split message (1 for a whole one).
    pub part: u8,
    /// The sender asks the destination to acknowledge the message.
    pub end_to_end_ack: bool,
    /// Number of parts.
    pub parts: u8,
    /// Vital message: the packet ends with a 4-octet CRC (not checked).
    pub vital: bool,
    pub label: Label,
    /// Layout version octet that follows the label.
    pub version: Option<u8>,
    /// Decoded code line message, when the label is one.
    pub code_line: Option<CodeLine>,
    /// Octets after the version that are not decoded further.
    #[serde(with = "crate::hex_bytes")]
    pub data: Vec<u8>,
}

/// Bits that are 1 among the first `bit_count` bits of `bytes`.
pub fn bits_set(bytes: &[u8], bit_count: u16) -> Vec<u16> {
    (0..bit_count)
        .filter(|&i| bytes[(i / 8) as usize] >> (i % 8) & 1 == 1)
        .collect()
}

/// Byte count, bits in the last byte, then exactly that many bytes; with
/// or without one leading octet.
fn code_line_bytes(d: &[u8]) -> Option<(Vec<u8>, u16)> {
    for skip in [0usize, 1] {
        let Some(&[n, last]) = d.get(skip..skip + 2) else {
            continue;
        };
        let (n, last) = (n as usize, last as u16);
        let body = &d[skip + 2..];
        if body.len() != n || !(1..=8).contains(&last) {
            continue;
        }
        if n == 0 {
            return Some((Vec::new(), 0));
        }
        return Some((body.to_vec(), (n as u16 - 1) * 8 + last));
    }
    None
}

/// Decode the user data of a data datagram. `None` when it is too short to
/// hold a message number and a label.
pub fn decode_app(user_data: &[u8]) -> Option<AppMessage> {
    if user_data.len() < 5 {
        return None;
    }
    let vital = user_data[2] & 1 != 0;
    // A vital packet ends with its transport CRC.
    let end = if vital && user_data.len() >= 9 {
        user_data.len() - 4
    } else {
        user_data.len()
    };
    let user_data = &user_data[..end];
    let label = Label::from_octets(user_data[3], user_data[4]);
    let version = user_data.get(5).copied();
    let data = user_data.get(6..).unwrap_or(&[]).to_vec();
    let kind = match (label.group, label.major, label.minor) {
        (9, 0, 1) => Some("control"),
        (9, 2, 11) => Some("indication"),
        (9, 1, 8) => Some("recall"),
        _ => None,
    };
    let code_line = match kind {
        Some("recall") => Some(CodeLine {
            kind: "recall",
            bytes: Vec::new(),
            bit_count: 0,
            bits_set: Vec::new(),
        }),
        Some(kind) => code_line_bytes(&data).map(|(bytes, bit_count)| CodeLine {
            kind,
            bits_set: bits_set(&bytes, bit_count),
            bytes,
            bit_count,
        }),
        None => None,
    };
    Some(AppMessage {
        message_number: user_data[0] >> 1,
        more: user_data[0] & 1 != 0,
        part: user_data[1] >> 1,
        end_to_end_ack: user_data[1] & 1 != 0,
        parts: user_data[2] >> 1,
        vital,
        label,
        version,
        data: if code_line.is_some() {
            Vec::new()
        } else {
            data
        },
        code_line,
    })
}

/// Build user data for a code line message in the Siemens layout. For
/// tests and the synthetic modulator.
pub fn encode_code_line(message_number: u8, label: Label, bytes: &[u8], last_bits: u8) -> Vec<u8> {
    let mut d = vec![message_number << 1, 0x02, 0x02];
    d.extend(label.octets());
    d.push(3);
    if label
        != (Label {
            group: 9,
            major: 1,
            minor: 8,
        })
    {
        d.push(bytes.len() as u8);
        d.push(last_bits);
        d.extend_from_slice(bytes);
    }
    d
}

/// What changed between two indications from the same control point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IndicationChange {
    /// Bits that went from 0 to 1.
    pub turned_on: Vec<u16>,
    /// Bits that went from 1 to 0.
    pub turned_off: Vec<u16>,
}

/// Remembers the last indication of every control point heard, so each new
/// one can say what changed (control points repeat their state about once
/// a minute; most repeats change nothing).
#[derive(Default)]
pub struct IndicationTracker {
    last: std::collections::HashMap<String, Vec<u16>>,
}

/// Control points remembered before the table starts over.
const MAX_TRACKED: usize = 8192;

impl IndicationTracker {
    /// Record an indication from `source`. Returns `None` the first time a
    /// source is heard.
    pub fn update(&mut self, source: &str, bits: &[u16]) -> Option<IndicationChange> {
        if self.last.len() >= MAX_TRACKED && !self.last.contains_key(source) {
            self.last.clear();
        }
        let prev = self.last.insert(source.to_string(), bits.to_vec())?;
        Some(IndicationChange {
            turned_on: bits.iter().filter(|b| !prev.contains(b)).copied().collect(),
            turned_off: prev.iter().filter(|b| !bits.contains(b)).copied().collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// The three label values printed in the Siemens R/Link manual.
    #[test]
    fn labels_match_the_published_hex_values() {
        for (a, b, text, name) in [
            (0x12, 0x01, "9.0.1", "code line control"),
            (0x12, 0x8B, "9.2.11", "code line indication"),
            (0x12, 0x48, "9.1.8", "code line recall"),
        ] {
            let l = Label::from_octets(a, b);
            assert_eq!(l.to_string(), text);
            assert_eq!(l.name(), Some(name));
            assert_eq!(l.octets(), [a, b]);
        }
    }

    /// User data of the two wayside frames in the real Atcssample1
    /// recording (Union Pacific, consecutive message numbers).
    #[test]
    fn decodes_real_indications() {
        let a = decode_app(&hex("180202128b0300040821200000")).unwrap();
        assert_eq!((a.message_number, a.part, a.parts), (12, 1, 1));
        assert!(!a.more && !a.end_to_end_ack && !a.vital);
        assert_eq!(a.label.to_string(), "9.2.11");
        assert_eq!(a.version, Some(3));
        let c = a.code_line.unwrap();
        assert_eq!(c.kind, "indication");
        assert_eq!(c.bytes, [0x21, 0x20, 0x00, 0x00]);
        assert_eq!(c.bit_count, 32);
        assert_eq!(c.bits_set, [0, 5, 13]);
        let b = decode_app(&hex("1a0202128b0300040821200000")).unwrap();
        assert_eq!(b.message_number, 13);
    }

    /// The locomotive radio's version report on the real ATCSspec200
    /// recording: a label xng has no layout for stays as raw data.
    #[test]
    fn unknown_label_keeps_its_data() {
        let a = decode_app(&hex("740202c483035a5a015a5a0101383030")).unwrap();
        assert_eq!(a.message_number, 58);
        assert_eq!(a.label.to_string(), "98.2.3");
        assert_eq!(a.label.name(), None);
        assert!(a.code_line.is_none());
        assert_eq!(a.data.len(), 10);
    }

    #[test]
    fn siemens_layout_control_and_recall() {
        let ctl = Label::from_octets(0x12, 0x01);
        let a = decode_app(&encode_code_line(5, ctl, &[0x81, 0x03], 2)).unwrap();
        let c = a.code_line.unwrap();
        assert_eq!(c.kind, "control");
        assert_eq!(c.bit_count, 10);
        assert_eq!(c.bits_set, [0, 7, 8, 9]);
        let rc = Label::from_octets(0x12, 0x48);
        let a = decode_app(&encode_code_line(6, rc, &[], 0)).unwrap();
        assert_eq!(a.code_line.unwrap().kind, "recall");
    }

    /// Transport flags: more parts, end-to-end acknowledgement, and a
    /// vital packet whose 4-octet CRC is not part of the message.
    #[test]
    fn transport_flags_and_vital_crc() {
        let a = decode_app(&hex("19050712010301083cdeadbeef")).unwrap();
        assert_eq!((a.message_number, a.part, a.parts), (12, 2, 3));
        assert!(a.more && a.end_to_end_ack && a.vital);
        let c = a.code_line.unwrap();
        assert_eq!((c.kind, c.bytes.as_slice()), ("control", &[0x3C][..]));
    }

    /// Label numbers S-5800 quotes come out of the same split.
    #[test]
    fn names_of_network_labels() {
        let l = Label {
            group: 106,
            major: 4,
            minor: 25,
        };
        assert_eq!(Label::from_octets(l.octets()[0], l.octets()[1]), l);
        assert_eq!(l.name(), Some("cluster controller control list"));
        assert_eq!(l.class(), Some("network"));
        let l = Label {
            group: 4,
            major: 2,
            minor: 2,
        };
        assert_eq!(
            (l.name(), l.class()),
            (Some("health report"), Some("report"))
        );
    }

    #[test]
    fn length_mismatch_is_not_guessed() {
        // Says 4 bytes, carries 2.
        let a = decode_app(&hex("180202128b0304082120")).unwrap();
        assert!(a.code_line.is_none());
        assert_eq!(a.data, hex("04082120"));
        assert!(decode_app(&hex("18020212")).is_none());
    }

    #[test]
    fn tracker_reports_changes_after_the_first_indication() {
        let mut t = IndicationTracker::default();
        assert_eq!(t.update("7802", &[0, 5, 13]), None);
        let c = t.update("7802", &[0, 6, 13]).unwrap();
        assert_eq!((c.turned_on, c.turned_off), (vec![6], vec![5]));
        let c = t.update("7802", &[0, 6, 13]).unwrap();
        assert!(c.turned_on.is_empty() && c.turned_off.is_empty());
        assert_eq!(t.update("7803", &[1]), None);
    }
}
