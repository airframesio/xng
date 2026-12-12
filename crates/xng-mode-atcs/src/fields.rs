//! Field layouts of ATCS messages other than code line traffic.
//!
//! The layouts are those of ATCS Specification 250 revision 3.0 (1993):
//! health and self test reports (group 4), wayside status (9), location
//! reports (6), radio and coverage messages (17), end-of-train reports
//! (22) and the transport and address service messages (106, 107). Only
//! facts are taken from the specification: field order, sizes, units and
//! code values.
//!
//! Nothing here has been seen on a real recording yet, and revision 4
//! layouts are not public, so a message is decoded only when its length is
//! exactly what one of these layouts gives; otherwise its octets are left
//! as they are. Multi-octet integers are least significant octet first
//! (the label is the stated exception).

use serde_json::{json, Map, Value};

use crate::address::AtcsAddress;
use crate::app::Label;

struct Reader<'a> {
    d: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        // Callers check the whole length first.
        let s = &self.d[self.at..self.at + n];
        self.at += n;
        s
    }
    fn u8(&mut self) -> u8 {
        self.take(1)[0]
    }
    fn u16(&mut self) -> u16 {
        let s = self.take(2);
        u16::from_le_bytes([s[0], s[1]])
    }
    fn s16(&mut self) -> i16 {
        self.u16() as i16
    }
    fn u32(&mut self) -> u32 {
        let s = self.take(4);
        u32::from_le_bytes([s[0], s[1], s[2], s[3]])
    }
    fn time(&mut self) -> Value {
        time(self.take(5))
    }
    fn addr(&mut self) -> Value {
        address(self.take(8))
    }
    fn location(&mut self) -> Value {
        location(self.take(9))
    }
    fn text(&mut self, n: usize) -> Value {
        json!(text(self.take(n)))
    }
    fn hex(&mut self, n: usize) -> Value {
        json!(hex(self.take(n)))
    }
    fn rest(&self) -> usize {
        self.d.len() - self.at
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Printable ASCII with trailing spaces and NULs removed.
fn text(b: &[u8]) -> String {
    let s: String = b
        .iter()
        .map(|&c| {
            if (0x20..0x7F).contains(&c) {
                c as char
            } else if c == 0 {
                ' '
            } else {
                '.'
            }
        })
        .collect();
    s.trim_end().to_string()
}

/// Time of day and date: second, minute, hour, day, month (no year). A
/// device without a clock sends day 32, month 13: reported as null.
pub fn time(b: &[u8]) -> Value {
    let (s, mi, h, d, mo) = (b[0], b[1], b[2], b[3], b[4]);
    if s > 59 || mi > 59 || h > 23 || !(1..=31).contains(&d) || !(1..=12).contains(&mo) {
        return Value::Null;
    }
    json!(format!("{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}"))
}

/// An 8-octet network address inside a message: BCD digits, high nibble
/// first, zero written as hex A, the last nibble the number of digits.
/// Returns the digits, or null for the all-zero null address.
pub fn address_digits(b: &[u8]) -> Option<String> {
    let len = (b[7] & 0x0F) as usize;
    if len == 0 {
        return None;
    }
    let mut out = String::new();
    for i in 0..len.min(15) {
        let n = if i % 2 == 0 {
            b[i / 2] >> 4
        } else {
            b[i / 2] & 0x0F
        };
        match n {
            0x0A => out.push('0'),
            1..=9 => out.push((b'0' + n) as char),
            _ => return None,
        }
    }
    Some(out)
}

fn address(b: &[u8]) -> Value {
    match address_digits(b) {
        Some(digits) => match AtcsAddress::parse(&digits) {
            Some(a) => json!(a.dotted()),
            None => json!(digits),
        },
        None => Value::Null,
    }
}

/// Road number: three BCD digits in the low 12 bits, zero written as A.
fn road(b: &[u8]) -> Value {
    let mut n = 0u16;
    for nib in [b[0] & 0x0F, b[1] >> 4, b[1] & 0x0F] {
        let d = match nib {
            0x0A => 0,
            1..=9 => nib as u16,
            _ => return Value::Null,
        };
        n = n * 10 + d;
    }
    json!(n)
}

/// A track location: railroad, line, track and milepost. The milepost is
/// in feet scaled so that every mile has 5280.
pub fn location(b: &[u8]) -> Value {
    let line = u16::from_le_bytes([b[2], b[3]]);
    let feet = u32::from_le_bytes([b[5], b[6], b[7], b[8]]);
    json!({
        "railroad": road(&b[0..2]),
        "line": line,
        "track": b[4],
        "milepost": (feet as f64 / 5280.0 * 1000.0).round() / 1000.0,
    })
}

/// Specification revision: 64 * version + amendment.
fn spec_revision(v: u16) -> Value {
    json!(format!("{}.{}", v / 64, v % 64))
}

pub fn equipment_name(code: u8) -> Option<&'static str> {
    Some(match code {
        1 => "mobile communications package",
        2 => "base communications package",
        3 => "cluster controller",
        4 => "front end processor",
        5 => "front end processor and cluster controller",
        6 => "on-board computer",
        7 => "sensor control unit",
        8 => "cab display unit",
        9 => "auxiliary display",
        10 => "interrogator",
        11 => "odometer",
        12 => "data recorder",
        13 => "secondary location system",
        14 => "engineman identification unit",
        15 => "dispatch computer",
        16 => "dispatch display",
        17 => "communications line",
        18 => "wayside interface unit",
        19 => "hot box detector",
        20 => "high and wide load detector",
        21 => "dragging equipment detector",
        22 => "other defect detector",
        23 => "switch monitor",
        24 => "switch controller",
        25 => "route integrity device",
        26 => "indicator light",
        27 => "track forces terminal",
        28 => "transponder",
        29 => "road crossing monitor",
        30 => "road crossing controller",
        31 => "other locomotive device",
        32 => "other field device",
        33 => "other track device",
        34 => "other central device",
        35 => "other work vehicle device",
        36 => "track integrity device",
        _ => return None,
    })
}

pub fn status_name(code: u16) -> Option<&'static str> {
    Some(match code {
        0 => "not responding or not present",
        1 => "operational and healthy",
        2 => "communications path problem",
        3 => "software fault",
        4 => "hardware fault",
        5 => "computer fault",
        6 => "device impaired",
        7 => "redundant machine fault",
        8 => "power supply fault",
        9 => "security alarm",
        10 => "out of paper or tape",
        11 => "memory failure",
        12 => "unable to complete self test",
        13 => "indicator light failure",
        14 => "power switch machine fault",
        15 => "high oil temperature",
        16 => "air brake problem",
        17 => "AC power failure",
        18 => "voltage too low",
        19 => "battery charger fault",
        20 => "input data error",
        21 => "road crossing not deactivated",
        22 => "low oil pressure",
        23 => "high oil pressure",
        24 => "voltage too high",
        25 => "mass storage fault",
        26 => "radio fault",
        27 => "sensor fault",
        28 => "mechanical fault",
        29 => "field interface fault",
        30 => "vehicle tracking data error",
        31 => "invalid requesting dispatch center",
        32 => "reset request",
        33 => "road crossing not activated",
        34 => "road crossing falsely activated",
        35 => "device under repair",
        36 => "repair completed",
        37 => "invalid requesting vehicle",
        _ => return None,
    })
}

const CONTROL_POINT_STATUS: [&str; 8] = [
    "occupied",
    "control point health bad",
    "not alerted",
    "unlocked",
    "out of correspondence",
    "interface unit health impaired",
    "switch heater on",
    "intrusion detected",
];

fn control_point_status(b: u8) -> Value {
    json!((0..8)
        .filter(|i| b >> i & 1 == 1)
        .map(|i| CONTROL_POINT_STATUS[i])
        .collect::<Vec<_>>())
}

fn named(m: &mut Map<String, Value>, key: &str, code: u32, name: Option<&'static str>) {
    m.insert(key.into(), json!(code));
    if let Some(name) = name {
        m.insert(format!("{key}_name"), json!(name));
    }
}

fn transport_reason(code: u8) -> Option<&'static str> {
    Some(match code {
        1 => "higher layer refused",
        2 => "stack shutdown",
        3 => "message incomplete",
        4 => "sender timeout",
        5 => "receiver timeout",
        6 => "vital CRC bad",
        7 => "vital bits disagree",
        8 => "non-compliant stack",
        9 => "more bits disagree",
        10 => "other",
        11 => "receiver out of buffers",
        12 => "sender out of buffers",
        13 => "duplicate rejected",
        14 => "duplicate accepted",
        _ => return None,
    })
}

fn presentation_reason(code: u8) -> Option<&'static str> {
    Some(match code {
        0 => "undefined label",
        1 => "wrong size",
        2 => "wrong session type",
        3 => "vital protection missing",
        4 => "application cannot accept",
        5 => "bad presentation CRC",
        _ => return None,
    })
}

fn location_reason(code: u8) -> Option<&'static str> {
    Some(match code {
        1 => "timer expired",
        2 => "train stopped",
        3 => "train started",
        4 => "cleared dispatcher territory",
        5 => "received query",
        6 => "query timer expired",
        7 => "encountered transponder",
        8 => "non-compliant on-board computer",
        9 => "testing",
        10 => "leaving coverage",
        11 => "entering coverage",
        _ => return None,
    })
}

fn contact_status(code: u8) -> Option<&'static str> {
    Some(match code {
        1 => "active scan",
        2 => "passive scan",
        3 => "out of coverage",
        4 => "in coverage",
        5 => "lost contact",
        6 => "failed",
        _ => return None,
    })
}

const ADDRESS_TABLE: [&str; 10] = [
    "dloc", "dhel", "ddat", "demh", "dway", "dmmi", "yard", "dmah", "dtrk", "dpac",
];

/// The health, self test and malfunction report (4.2.1, 4.2.2, 4.2.3) in
/// its three sizes.
fn health(d: &[u8], m: &mut Map<String, Value>) -> bool {
    let mut r = Reader { d, at: 0 };
    match d.len() {
        // Layout 3.
        122 => {
            let e = r.u8();
            named(m, "equipment", e as u32, equipment_name(e));
            let s = r.u16();
            named(m, "status", s as u32, status_name(s));
            m.insert("hardware_spec".into(), spec_revision(r.u16()));
            m.insert("software_spec".into(), spec_revision(r.u16()));
            m.insert("time".into(), r.time());
            m.insert("manufacturer".into(), json!(r.u16()));
            m.insert("procuring_railroad".into(), road(r.take(2)));
            m.insert("manufacturer_equipment".into(), json!(r.u8()));
            m.insert("hardware_revision".into(), r.hex(8));
            m.insert("software_revision".into(), r.hex(8));
            m.insert("serial_number".into(), r.text(15));
            reference(&mut r, m);
            m.insert("manufacturer_status".into(), json!(r.u16()));
            m.insert("description".into(), r.text(67));
        }
        // Layouts 1 and 2 (2 ends with the spec version the device was
        // built to).
        106 | 107 => {
            let e = r.u8();
            named(m, "equipment", e as u32, equipment_name(e));
            let s = r.u16();
            named(m, "status", s as u32, status_name(s));
            m.insert("time".into(), r.time());
            m.insert("manufacturer".into(), json!(r.u16()));
            m.insert("manufacturer_equipment".into(), json!(r.u8()));
            m.insert("revision".into(), r.hex(8));
            reference(&mut r, m);
            m.insert("manufacturer_status".into(), json!(r.u16()));
            m.insert("description".into(), r.text(80));
            if r.rest() == 1 {
                m.insert("built_to".into(), json!(r.u8()));
            }
        }
        _ => return false,
    }
    true
}

fn reference(r: &mut Reader, m: &mut Map<String, Value>) {
    let kind = r.u8();
    let value = r.u32();
    match kind {
        1 => m.insert("minutes_since_reset".into(), json!(value)),
        2 => m.insert("cycles_since_reset".into(), json!(value)),
        _ => None,
    };
}

/// Decode the octets after the version octet for `label`. `None` when the
/// label has no layout here or the length does not fit it.
pub fn decode_fields(label: Label, d: &[u8]) -> Option<Map<String, Value>> {
    let mut m = Map::new();
    let mut r = Reader { d, at: 0 };
    let n = d.len();
    // An optional last octet: the spec version the sender was built to.
    let built_to = |r: &mut Reader, m: &mut Map<String, Value>| {
        if r.rest() == 1 {
            m.insert("built_to".into(), json!(r.u8()));
        }
    };
    match (label.group, label.major, label.minor) {
        (4, 2, 1..=3) => {
            if !health(d, &mut m) {
                return None;
            }
        }
        (4, 1, 1..=3) | (4, 1, 6) if n == 8 || n == 9 => {
            m.insert("answer_to".into(), r.addr());
            built_to(&mut r, &mut m);
        }
        (4, 1, 4 | 5) | (4, 2, 8) | (9, 1, 6) if n == 5 || n == 6 => {
            m.insert("time".into(), r.time());
            built_to(&mut r, &mut m);
        }
        (4, 2, 15) if n == 17 => {
            m.insert("interface_unit".into(), r.addr());
            m.insert("device".into(), r.addr());
            m.insert("status".into(), control_point_status(r.u8()));
        }
        (4, 3, 1) if n == 18 || n == 19 => {
            m.insert("device".into(), r.addr());
            m.insert("report_to".into(), r.addr());
            m.insert("interval_seconds".into(), json!(r.u16() as u32 * 10));
            built_to(&mut r, &mut m);
        }
        (6, 1, 1) if n == 12 => {
            m.insert("send_to".into(), r.addr());
            m.insert("copies".into(), json!(r.s16()));
            m.insert("interval_seconds".into(), json!(r.u16() as u32 * 10));
        }
        (6, 1, 8) | (6, 2, 28) if n == 8 => {
            m.insert("vehicle".into(), r.addr());
        }
        (6, 2, 1) if n == 50 => {
            m.insert("time".into(), r.time());
            m.insert("location".into(), r.location());
            m.insert("speed_mph".into(), json!(r.s16() as f64 / 10.0));
            m.insert("authority_start".into(), r.location());
            m.insert("authority_end".into(), r.location());
            let status = r.u8();
            m.insert("coupled".into(), json!(status & 1 != 0));
            m.insert("in_control_point".into(), json!(status & 2 != 0));
            m.insert("last_transponder".into(), r.hex(5));
            m.insert("end_of_train".into(), r.location());
            let reason = r.u8();
            named(&mut m, "reason", reason as u32, location_reason(reason));
        }
        (6, 2, 20) if n == 5 => {
            m.insert("transponder".into(), r.hex(5));
        }
        (6, 2, 26) if n == 14 => {
            m.insert("location".into(), r.location());
            m.insert("time".into(), r.time());
        }
        (6, 2, 29) if n == 22 => {
            m.insert("vehicle".into(), r.addr());
            m.insert("location".into(), r.location());
            m.insert("time".into(), r.time());
        }
        (6, 2, 30) if n == 40 => {
            m.insert("time".into(), r.time());
            m.insert("location".into(), r.location());
            m.insert("speed_mph".into(), json!(r.s16() as f64 / 10.0));
            m.insert("last_transponder".into(), r.hex(5));
            let reason = r.u8();
            named(&mut m, "reason", reason as u32, location_reason(reason));
            m.insert("authority_start".into(), r.location());
            m.insert("authority_end".into(), r.location());
        }
        (6, 2, 32) if n == 32 => {
            m.insert("location".into(), r.location());
            m.insert("time".into(), r.time());
            m.insert("authority_start".into(), r.location());
            m.insert("authority_end".into(), r.location());
        }
        (9, 0, 3) if n == 5 => {
            m.insert("time".into(), r.time());
        }
        (9, 1, 1) if n == 13 => {
            m.insert("answer_to".into(), r.addr());
            m.insert("time".into(), r.time());
        }
        (9, 2, 1 | 2) if n == 6 => {
            m.insert("status".into(), control_point_status(r.u8()));
            m.insert("time".into(), r.time());
        }
        (9, 2, 5) if n == 19 => {
            m.insert("vehicle".into(), r.addr());
            m.insert("cars".into(), json!(r.u16()));
            m.insert("axles".into(), json!(r.u16()));
            m.insert("length_feet".into(), json!(r.s16()));
            m.insert("time".into(), r.time());
        }
        (9, 2, 6) if n == 13 => {
            m.insert("vehicle".into(), r.addr());
            m.insert("time".into(), r.time());
        }
        (9, 2, 10) if n == 6 => {
            m.insert("crossing_ok".into(), json!(r.u8() != 0));
            m.insert("time".into(), r.time());
        }
        (17, 1, 1) if n == 8 => {
            m.insert("answer_to".into(), r.addr());
        }
        (17, 2, 1) | (17, 3, 3 | 7 | 8) if n == 1 => {
            m.insert("channel".into(), json!(r.u8()));
        }
        (17, 2, 4) if (5..=10).contains(&n) => {
            m.insert("channel".into(), json!(r.u8()));
            let c = r.u8();
            named(&mut m, "contact", c as u32, contact_status(c));
            let count = r.u8() as usize;
            m.insert("scan_number".into(), json!(r.u8() as i8));
            if count != r.rest() {
                return None;
            }
            m.insert("channels".into(), json!(r.take(count)));
        }
        (17, 3, 4) if (5..=55).contains(&n) => {
            m.insert("time".into(), r.time());
            let rest = r.rest();
            m.insert("capabilities".into(), json!(r.take(rest)));
        }
        (17, 3, 5 | 6) if n <= 50 => {
            m.insert("capabilities".into(), json!(r.take(n)));
        }
        (17, 3, 9) if (3..=8).contains(&n) => {
            let f = r.u8();
            let name = match f {
                1 => Some("start passive scan"),
                2 => Some("abort ground contact"),
                3 => Some("report contact status"),
                _ => None,
            };
            named(&mut m, "function", f as u32, name);
            let count = r.u8() as usize;
            if count != r.rest() {
                return None;
            }
            m.insert("channels".into(), json!(r.take(count)));
        }
        (22, 2, 1) if n == 11 => {
            m.insert("lost_contact".into(), json!(r.u8() != 0));
            m.insert("motion_detection".into(), json!(r.u8() != 0));
            m.insert("moving".into(), json!(r.u8() != 0));
            m.insert("brake_pipe_psi".into(), json!(r.s16()));
            m.insert("end_of_train_application".into(), json!(r.u8() != 0));
            m.insert("time".into(), r.time());
        }
        (106, 4, 1) if n == 1 => {
            m.insert("highest_received".into(), json!(r.u8() >> 1));
        }
        (106, 4, 2) if (2..=121).contains(&n) => {
            m.insert("highest_received".into(), json!(r.u8() >> 1));
            let rest = r.rest();
            let missing: Vec<u8> = r.take(rest).iter().map(|p| p >> 1).collect();
            m.insert("missing".into(), json!(missing));
        }
        (106, 4, 3..=6) if n == 1 => {
            let c = r.u8();
            named(&mut m, "reason", c as u32, transport_reason(c));
        }
        (106, 4, 8) if n == 5 => {
            let c = r.u8();
            named(&mut m, "reason", c as u32, presentation_reason(c));
            let l = r.take(2);
            let l = Label::from_octets(l[0], l[1]);
            m.insert("rejected_label".into(), json!(l.to_string()));
            if let Some(name) = l.name() {
                m.insert("rejected_label_name".into(), json!(name));
            }
            m.insert("rejected_length".into(), json!(r.s16()));
        }
        (107, 1, 1 | 2) if n == 8 => {
            m.insert("send_to".into(), r.addr());
        }
        (107, 4, 2) if n == 7 => {
            m.insert("time".into(), r.time());
            m.insert("year".into(), json!(r.s16()));
        }
        (107, 4, 3) if n == 13 => {
            m.insert("cluster_controller".into(), r.addr());
            m.insert("time".into(), r.time());
        }
        (107, 4, 1 | 4 | 5) if n == 80 => {
            for key in ADDRESS_TABLE {
                m.insert(key.into(), r.addr());
            }
        }
        _ => return None,
    }
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(group: u8, major: u8, minor: u8) -> Label {
        Label {
            group,
            major,
            minor,
        }
    }

    /// 7.620.002.014.01.02 as a message address: zero is written as A.
    const ADDR: [u8; 8] = [0x76, 0x2A, 0xAA, 0x2A, 0x14, 0xA1, 0xA2, 0x0E];

    #[test]
    fn address_inside_a_message() {
        assert_eq!(address_digits(&ADDR).as_deref(), Some("76200020140102"));
        assert_eq!(address_digits(&[0; 8]), None);
        let m = decode_fields(label(17, 1, 1), &ADDR).unwrap();
        assert_eq!(m["answer_to"], json!("7.620.002.014.01.02"));
    }

    #[test]
    fn time_without_a_clock_is_null() {
        assert_eq!(time(&[5, 4, 3, 2, 1]), json!("01-02 03:04:05"));
        assert_eq!(time(&[0, 0, 0, 32, 13]), Value::Null);
    }

    #[test]
    fn health_report_layout_3() {
        let mut d = vec![18u8]; // wayside interface unit
        d.extend(17u16.to_le_bytes()); // AC power failure
        d.extend((3u16 * 64).to_le_bytes());
        d.extend((3u16 * 64 + 1).to_le_bytes());
        d.extend([30, 15, 12, 9, 7]);
        d.extend(42u16.to_le_bytes());
        d.extend([0x08, 0x2A]); // road 820
        d.push(5);
        d.extend([0x11; 8]);
        d.extend([0x22; 8]);
        d.extend(b"SN12345        ");
        d.push(1);
        d.extend(600u32.to_le_bytes());
        d.extend(7u16.to_le_bytes());
        let mut text = b"mains off, on battery".to_vec();
        text.resize(67, b' ');
        d.extend(text);
        assert_eq!(d.len(), 122);
        let m = decode_fields(label(4, 2, 2), &d).unwrap();
        assert_eq!(m["equipment_name"], json!("wayside interface unit"));
        assert_eq!(m["status_name"], json!("AC power failure"));
        assert_eq!(m["software_spec"], json!("3.1"));
        assert_eq!(m["time"], json!("07-09 12:15:30"));
        assert_eq!(m["procuring_railroad"], json!(820));
        assert_eq!(m["serial_number"], json!("SN12345"));
        assert_eq!(m["minutes_since_reset"], json!(600));
        assert_eq!(m["description"], json!("mains off, on battery"));
        // One octet short: left alone.
        assert!(decode_fields(label(4, 2, 2), &d[..121]).is_none());
    }

    #[test]
    fn location_report() {
        let loc = |mile: u32| {
            let mut l = vec![0x08, 0x2A];
            l.extend(12u16.to_le_bytes());
            l.push(2);
            l.extend((mile * 5280 + 2640).to_le_bytes());
            l
        };
        let mut d = vec![0, 30, 14, 25, 12];
        d.extend(loc(100));
        d.extend((-455i16).to_le_bytes());
        d.extend(loc(110));
        d.extend(loc(90));
        d.push(1);
        d.extend([1, 2, 3, 4, 5]);
        d.extend(loc(101));
        d.push(7);
        let m = decode_fields(label(6, 2, 1), &d).unwrap();
        assert_eq!(m["speed_mph"], json!(-45.5));
        assert_eq!(
            m["location"],
            json!({"railroad": 820, "line": 12, "track": 2, "milepost": 100.5})
        );
        assert_eq!(m["coupled"], json!(true));
        assert_eq!(m["reason_name"], json!("encountered transponder"));
    }

    #[test]
    fn radio_and_transport_messages() {
        let m = decode_fields(label(17, 2, 4), &[3, 4, 2, 0, 1, 3]).unwrap();
        assert_eq!(m["contact_name"], json!("in coverage"));
        assert_eq!(m["channels"], json!([1, 3]));
        // Count says 3 channels, 2 follow.
        assert!(decode_fields(label(17, 2, 4), &[3, 4, 3, 0, 1, 3]).is_none());
        let m = decode_fields(label(106, 4, 8), &[1, 0x12, 0x8B, 9, 0]).unwrap();
        assert_eq!(m["reason_name"], json!("wrong size"));
        assert_eq!(m["rejected_label"], json!("9.2.11"));
        assert_eq!(m["rejected_length"], json!(9));
        let m = decode_fields(label(9, 2, 2), &[0b0001_0001, 0, 0, 0, 32, 13]).unwrap();
        assert_eq!(m["status"], json!(["occupied", "out of correspondence"]));
        assert!(decode_fields(label(98, 2, 3), &[1, 2, 3]).is_none());
    }
}
