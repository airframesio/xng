//! What rides in unicast packets: fragments, and the messages in them.
//!
//! A unicast packet carries up to fifteen 12-byte segments of one
//! fragment. Its link header gives the fragment's serial number and the
//! position of the packet's first segment within the fragment. The first
//! segment of a fragment is a 12-byte network header that ends with the
//! length of what follows, so a receiver knows how many segments to wait
//! for. Fragments are joined here from the packets of one transmitter
//! and receiver pair that share a serial number.
//!
//! Where this comes from: the segment size, the serial and sequence
//! numbers and the segment count are in Meteorcomm's patent
//! US 8,340,056 (tables 15 and 20). The network header's field order is
//! the one the open monitor itcmon publishes. The joining rule was
//! checked by sending generated packets through itcmon's receiver. No
//! unicast packet from a real radio has been decoded with a good CRC
//! yet, so none of this is confirmed off the air.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};

use crate::packet::Unicast;

/// Bytes in a segment.
pub const SEGMENT: usize = 12;
/// A sequence number is one byte, so a fragment has at most this many
/// segments.
pub const MAX_SEGMENTS: usize = 255;
/// Fragments that stay incomplete this long are dropped.
pub const FRAGMENT_SECONDS: u64 = 120;
/// Incomplete fragments kept at once.
pub const MAX_PENDING: usize = 64;

fn u24(b: &[u8]) -> u32 {
    (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The 12-byte network header that starts a fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkHeader {
    /// Radio the fragment comes from and goes to. They can differ from
    /// the packet's transmitter and receiver when a radio relays.
    pub source: u32,
    pub destination: u32,
    pub flags1: u8,
    pub serial: u8,
    pub priority: u8,
    /// 1 and 0xE are the two values the open monitor describes.
    pub kind: u8,
    pub flags2: u8,
    /// Bytes that follow the header.
    pub length: u16,
}

impl NetworkHeader {
    pub fn parse(d: &[u8]) -> Option<Self> {
        if d.len() < SEGMENT {
            return None;
        }
        Some(Self {
            source: u24(d),
            destination: u24(&d[3..6]),
            flags1: d[6],
            serial: d[7],
            priority: d[8] >> 4,
            kind: d[8] & 0xF,
            flags2: d[9],
            length: u16::from_be_bytes([d[10], d[11]]),
        })
    }

    /// Segments the whole fragment takes, header included.
    pub fn segments(&self) -> usize {
        (SEGMENT + usize::from(self.length)).div_ceil(SEGMENT)
    }

    /// False when the length cannot be reached with one-byte sequence
    /// numbers: such a header is not a fragment start.
    pub fn plausible(&self) -> bool {
        self.segments() <= MAX_SEGMENTS
    }
}

/// A fragment, whole or as far as it has arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragment {
    pub header: NetworkHeader,
    /// The bytes after the header, at most `header.length` of them. When
    /// the fragment is not complete this is only the run that directly
    /// follows the header.
    pub body: Vec<u8>,
    pub complete: bool,
    /// Packets that brought new segments.
    pub packets: usize,
    pub segments_received: usize,
}

/// What a fragment's body holds, for the two kinds with a known layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// Kind 1: a radio announces the name of the unit it serves.
    Name { radio: u32, name: String },
    /// Kind 0xE: a message of the railroad messaging system with the
    /// routing names of its two ends.
    Message {
        names: Vec<String>,
        message: Option<Emp>,
    },
}

impl Fragment {
    /// Reads the body by the layouts the open monitor publishes. `None`
    /// for other kinds or when the bytes do not fit.
    pub fn content(&self) -> Option<Content> {
        let b = &self.body;
        match self.header.kind {
            0x1 => {
                // 5 unknown bytes, radio id, 1 unknown, length-prefixed name.
                let radio = u24(b.get(5..8)?);
                let n = usize::from(*b.get(9)?);
                let name = b.get(10..10 + n)?;
                printable(name).then(|| Content::Name {
                    radio,
                    name: String::from_utf8_lossy(name).into_owned(),
                })
            }
            0xE => {
                // 7 unknown bytes, two zero-terminated names, the message.
                let mut at = 7;
                let mut names = Vec::new();
                for _ in 0..2 {
                    let rest = b.get(at..)?;
                    let end = rest.iter().position(|&x| x == 0)?;
                    if !printable(&rest[..end]) {
                        return None;
                    }
                    names.push(String::from_utf8_lossy(&rest[..end]).into_owned());
                    at += end + 1;
                }
                let message = Emp::parse(&b[at..], self.complete);
                Some(Content::Message { names, message })
            }
            _ => None,
        }
    }

    pub(crate) fn fill_details(&self, obj: &mut Map<String, Value>) {
        let h = &self.header;
        obj.insert("source_radio".into(), format!("{:06x}", h.source).into());
        obj.insert(
            "destination_radio".into(),
            format!("{:06x}", h.destination).into(),
        );
        obj.insert("fragment_kind".into(), json!(h.kind));
        obj.insert("fragment_serial".into(), json!(h.serial));
        obj.insert("fragment_length".into(), json!(h.length));
        obj.insert("fragment_segments".into(), json!(h.segments()));
        obj.insert(
            "fragment_segments_received".into(),
            json!(self.segments_received),
        );
        obj.insert("fragment_complete".into(), json!(self.complete));
        obj.insert("fragment_packets".into(), json!(self.packets));
        if self.complete {
            obj.insert("fragment_body".into(), hex(&self.body).into());
        }
        match self.content() {
            Some(Content::Name { radio, name }) => {
                obj.insert("origin_radio".into(), format!("{radio:06x}").into());
                if let Some(unit) = unit_name(&name) {
                    obj.insert("locomotive".into(), unit.into());
                }
                obj.insert("names".into(), json!([name]));
            }
            Some(Content::Message { names, message }) => {
                if let Some(unit) = names.iter().find_map(|n| unit_name(n)) {
                    obj.insert("locomotive".into(), unit.into());
                }
                obj.insert("names".into(), json!(names));
                if let Some(m) = message {
                    m.fill_details(obj);
                }
            }
            None => {}
        }
    }
}

fn printable(b: &[u8]) -> bool {
    b.iter().all(|c| (0x20..0x7F).contains(c))
}

/// How the part of a message after its fixed header was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmpLayout {
    /// As the Edge Message Protocol defines it: a size byte, the
    /// variable header of that size, the body, a 4-byte integrity value.
    Standard,
    /// As the open monitor reads radio traffic: two bytes, then the body.
    /// (Radios can carry messages with parts of the header removed.)
    Short,
}

/// A message in the Edge Message Protocol envelope (AAR S-9354).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Emp {
    pub header_version: u8,
    pub number: u16,
    pub version: u8,
    pub flags: u8,
    /// Length of the body.
    pub length: u32,
    pub sequence: u32,
    /// Creation time, when the flags say the field is an absolute time
    /// and it is not zero.
    pub time: Option<DateTime<Utc>>,
    pub layout: EmpLayout,
    /// True when the bytes present are exactly what the layout and the
    /// body length call for. Only meaningful on a complete fragment.
    pub length_ok: bool,
    pub time_to_live: Option<u16>,
    pub qos: Option<u16>,
    pub source: Option<String>,
    pub destination: Option<String>,
    /// Body bytes present.
    pub body: Vec<u8>,
    /// The integrity value, when all of the message is present.
    pub integrity: Option<u32>,
    /// Result of the CRC-32 check, when the flags say the integrity
    /// value is a CRC and the whole message is present. A value kept by
    /// the application (an authentication code) cannot be checked.
    pub crc_ok: Option<bool>,
}

/// Bytes of the envelope before the variable header size.
const EMP_FIXED: usize = 16;

impl Emp {
    /// `whole` says whether `d` runs to the end of the message (the
    /// fragment is complete), which lets the layout be told from the
    /// lengths.
    pub fn parse(d: &[u8], whole: bool) -> Option<Self> {
        if d.len() < EMP_FIXED + 2 {
            return None;
        }
        let flags = d[4];
        let length = u24(&d[5..8]);
        let secs = u32::from_be_bytes([d[12], d[13], d[14], d[15]]);
        let rest = &d[EMP_FIXED..];
        let n = length as usize;
        let var = usize::from(rest[0]);
        let standard_total = 1 + var + n + 4;
        // The standard layout wins when it accounts for every byte; the
        // short one when only it does; otherwise the standard layout if
        // its variable header size could be real.
        let var_possible = var == 0 || (6..=132).contains(&var);
        let layout = if whole && rest.len() == standard_total && var_possible {
            EmpLayout::Standard
        } else if whole && (rest.len() == 2 + n || rest.len() == 2 + n + 4) {
            EmpLayout::Short
        } else if var_possible && (!whole || rest.len() >= standard_total) {
            EmpLayout::Standard
        } else {
            EmpLayout::Short
        };
        let mut m = Emp {
            header_version: d[0],
            number: u16::from_be_bytes([d[1], d[2]]),
            version: d[3],
            flags,
            length,
            sequence: u32::from_be_bytes([d[8], d[9], d[10], d[11]]),
            time: (flags & 1 == 1 && secs != 0)
                .then(|| DateTime::from_timestamp(i64::from(secs), 0))
                .flatten(),
            layout,
            length_ok: false,
            time_to_live: None,
            qos: None,
            source: None,
            destination: None,
            body: Vec::new(),
            integrity: None,
            crc_ok: None,
        };
        let (body_at, tail) = match layout {
            EmpLayout::Standard => {
                if let Some(v) = rest.get(1..1 + var).filter(|v| v.len() >= 4) {
                    m.time_to_live = Some(u16::from_be_bytes([v[0], v[1]]));
                    m.qos = Some(u16::from_be_bytes([v[2], v[3]]));
                    let mut names = v[4..].split(|&b| b == 0);
                    let mut name = || {
                        names
                            .next()
                            .filter(|s| !s.is_empty() && printable(s))
                            .map(|s| String::from_utf8_lossy(s).into_owned())
                    };
                    m.source = name();
                    m.destination = name();
                }
                (1 + var, 4)
            }
            EmpLayout::Short => {
                m.qos = Some(u16::from_be_bytes([rest[0], rest[1]]));
                (2, if rest.len() == 2 + n + 4 { 4 } else { 0 })
            }
        };
        let body = rest.get(body_at..).unwrap_or(&[]);
        m.body = body[..body.len().min(n)].to_vec();
        m.length_ok = whole && rest.len() == body_at + n + tail;
        if m.length_ok && tail == 4 {
            let at = EMP_FIXED + body_at + n;
            let value = u32::from_be_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]]);
            m.integrity = Some(value);
            // Flag bits 3 and 4: 1 means the value is a CRC-32 of
            // everything before it.
            if (flags >> 3) & 3 == 1 {
                let ok = crc32(&d[..at]) == value;
                // With a shortened header the CRC was made over bytes
                // that are not all here, so a mismatch says nothing.
                if ok || layout == EmpLayout::Standard {
                    m.crc_ok = Some(ok);
                }
            }
        }
        Some(m)
    }

    /// Priority (0 to 7) from the quality-of-service field.
    pub fn priority(&self) -> Option<u8> {
        self.qos.map(|q| ((q >> 3) & 7) as u8)
    }

    fn fill_details(&self, obj: &mut Map<String, Value>) {
        obj.insert("message_number".into(), json!(self.number));
        if let Some(n) = crate::packet::message_name(self.number) {
            obj.insert("message_name".into(), n.into());
        }
        obj.insert("message_version".into(), json!(self.version));
        obj.insert("message_flags".into(), json!(self.flags));
        obj.insert("message_sequence".into(), json!(self.sequence));
        obj.insert("message_length".into(), json!(self.length));
        if let Some(t) = self.time {
            obj.insert("message_time_utc".into(), t.to_rfc3339().into());
        }
        obj.insert(
            "message_layout".into(),
            match self.layout {
                EmpLayout::Standard => "standard",
                EmpLayout::Short => "short",
            }
            .into(),
        );
        if let Some(t) = self.time_to_live {
            obj.insert("message_time_to_live".into(), json!(t));
        }
        if let Some(q) = self.qos {
            obj.insert("message_qos".into(), json!(q));
        }
        for (key, name) in [
            ("message_source", &self.source),
            ("message_destination", &self.destination),
        ] {
            if let Some(name) = name {
                obj.insert(key.into(), name.clone().into());
                if !obj.contains_key("locomotive") {
                    if let Some(unit) = unit_name(name) {
                        obj.insert("locomotive".into(), unit.into());
                    }
                }
            }
        }
        obj.insert(
            "message_complete".into(),
            json!(self.body.len() as u32 >= self.length),
        );
        obj.insert("message_length_ok".into(), json!(self.length_ok));
        if let Some(ok) = self.crc_ok {
            obj.insert("message_crc_ok".into(), json!(ok));
        }
        obj.insert("message_body".into(), hex(&self.body).into());
    }
}

/// CRC-32 as used by Ethernet and zip (reflected 0x04C11DB7, start and
/// final XOR all ones).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// The locomotive an address names, such as "UP 1234". Two forms are
/// read: the messaging address `up.l.up.1234:itc` (railroad, `l`,
/// initials, number, then a name after the colon) and the routing name
/// the open monitor shows, `l.up.up+1234`.
pub fn unit_name(address: &str) -> Option<String> {
    let host = address.split(':').next()?;
    let parts: Vec<&str> = host.split('.').collect();
    match parts.as_slice() {
        [_, "l", initials, number]
            if !initials.is_empty()
                && !number.is_empty()
                && number.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Some(format!("{} {number}", initials.to_ascii_uppercase()))
        }
        ["l", _, unit, ..] if !unit.is_empty() => Some(unit.replace('+', " ").to_ascii_uppercase()),
        _ => None,
    }
}

struct Pending {
    segments: Vec<Option<[u8; SEGMENT]>>,
    packets: usize,
    last: Instant,
}

impl Pending {
    fn header(&self) -> Option<NetworkHeader> {
        self.segments
            .first()
            .copied()
            .flatten()
            .and_then(|s| NetworkHeader::parse(&s))
            .filter(NetworkHeader::plausible)
    }

    fn received(&self) -> usize {
        self.segments.iter().flatten().count()
    }

    fn fragment(&self) -> Option<Fragment> {
        let header = self.header()?;
        let need = header.segments();
        let complete =
            self.segments.len() >= need && self.segments[..need].iter().all(Option::is_some);
        let mut body: Vec<u8> = self
            .segments
            .iter()
            .skip(1)
            .map_while(|s| s.as_ref())
            .flatten()
            .copied()
            .collect();
        body.truncate(usize::from(header.length));
        Some(Fragment {
            header,
            body,
            complete,
            packets: self.packets,
            segments_received: self.received(),
        })
    }
}

/// Joins the fragments of unicast packets.
#[derive(Default)]
pub struct Reassembler {
    pending: HashMap<(u32, u32, u8), Pending>,
}

impl Reassembler {
    /// Takes one unicast packet. Returns the fragment it belongs to as
    /// far as it is known: complete when this packet brought the last
    /// missing segment, otherwise partial. `None` when the packet is a
    /// repeat that brought nothing new, when it holds no whole segment,
    /// or when the start of its fragment has not been heard.
    pub fn add(&mut self, u: &Unicast) -> Option<Fragment> {
        self.add_at(u, Instant::now())
    }

    pub fn add_at(&mut self, u: &Unicast, now: Instant) -> Option<Fragment> {
        let limit = Duration::from_secs(FRAGMENT_SECONDS);
        self.pending
            .retain(|_, p| now.saturating_duration_since(p.last) < limit);
        let count = u.data.len() / SEGMENT;
        let first = usize::from(u.sequence);
        if count == 0 || first + count > MAX_SEGMENTS {
            return None;
        }
        let key = (u.transmitter, u.receiver, u.serial);
        // A new first segment under a serial already in use starts a new
        // fragment: serial numbers come round again.
        if first == 0 {
            let restart = self.pending.get(&key).is_some_and(|p| {
                p.segments
                    .first()
                    .copied()
                    .flatten()
                    .is_some_and(|s| s[..] != u.data[..SEGMENT])
            });
            if restart {
                self.pending.remove(&key);
            }
        }
        if !self.pending.contains_key(&key) && self.pending.len() >= MAX_PENDING {
            if let Some(oldest) = self
                .pending
                .iter()
                .min_by_key(|(_, p)| p.last)
                .map(|(k, _)| *k)
            {
                self.pending.remove(&oldest);
            }
        }
        let p = self.pending.entry(key).or_insert_with(|| Pending {
            segments: Vec::new(),
            packets: 0,
            last: now,
        });
        p.last = now;
        if p.segments.len() < first + count {
            p.segments.resize(first + count, None);
        }
        let mut new = false;
        for (i, seg) in u.data.chunks_exact(SEGMENT).enumerate() {
            let slot = &mut p.segments[first + i];
            if slot.is_none() {
                *slot = Some(seg.try_into().expect("12 bytes"));
                new = true;
            }
        }
        if !new {
            return None;
        }
        p.packets += 1;
        let fragment = p.fragment();
        if fragment.as_ref().is_some_and(|f| f.complete) {
            self.pending.remove(&key);
        }
        fragment
    }

    /// Fragments still waiting for segments.
    pub fn waiting(&self) -> usize {
        self.pending.len()
    }
}

/// Builds the unicast packets that carry `body` as one fragment, at
/// most `per_packet` segments in each. For tests and examples.
#[allow(clippy::too_many_arguments)]
pub fn fragment_packets(
    transmitter: u32,
    receiver: u32,
    serial: u8,
    priority: u8,
    kind: u8,
    body: &[u8],
    per_packet: usize,
) -> Vec<Vec<u8>> {
    let mut f = Vec::with_capacity(SEGMENT + body.len() + SEGMENT);
    f.extend_from_slice(&transmitter.to_be_bytes()[1..]);
    f.extend_from_slice(&receiver.to_be_bytes()[1..]);
    f.extend_from_slice(&[0, serial, (priority << 4) | (kind & 0xF), 0]);
    f.extend_from_slice(&(body.len() as u16).to_be_bytes());
    f.extend_from_slice(body);
    f.resize(f.len().div_ceil(SEGMENT) * SEGMENT, 0);
    let per_packet = per_packet.clamp(1, 15);
    f.chunks(per_packet * SEGMENT)
        .enumerate()
        .map(|(i, chunk)| {
            let mut p = Vec::with_capacity(9 + chunk.len());
            p.extend_from_slice(&transmitter.to_be_bytes()[1..]);
            p.extend_from_slice(&receiver.to_be_bytes()[1..]);
            p.push(serial);
            p.push((i * per_packet) as u8);
            p.push((priority << 4) | (chunk.len() / SEGMENT) as u8);
            p.extend_from_slice(chunk);
            p
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unicast(p: &[u8]) -> Unicast {
        Unicast::parse(p).expect("unicast")
    }

    /// A message in the standard envelope with a CRC.
    fn emp(number: u16, body: &[u8], source: &str, destination: &str) -> Vec<u8> {
        let mut m = vec![4];
        m.extend_from_slice(&number.to_be_bytes());
        m.extend_from_slice(&[1, 0x09]);
        m.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        m.extend_from_slice(&77u32.to_be_bytes());
        m.extend_from_slice(&1_765_500_000u32.to_be_bytes());
        m.push((4 + source.len() + 1 + destination.len() + 1) as u8);
        m.extend_from_slice(&[0, 120, 0x00, 0x38]);
        m.extend_from_slice(source.as_bytes());
        m.push(0);
        m.extend_from_slice(destination.as_bytes());
        m.push(0);
        m.extend_from_slice(body);
        let crc = crc32(&m);
        m.extend_from_slice(&crc.to_be_bytes());
        m
    }

    fn message_body(message: &[u8]) -> Vec<u8> {
        let mut b = vec![0; 7];
        b.extend_from_slice(b"l.up.up+1234\0b.up.bos\0");
        b.extend_from_slice(message);
        b
    }

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn joins_a_fragment_sent_in_three_packets() {
        let payload: Vec<u8> = (0..300u32).map(|i| (i * 7 + 3) as u8).collect();
        let message = emp(2080, &payload, "up.l.up.1234:itc", "up.b:itc.bos1");
        let body = message_body(&message);
        let packets = fragment_packets(0x1857A7, 0x49058A, 9, 2, 0xE, &body, 14);
        assert_eq!(packets.len(), 3);
        let mut r = Reassembler::default();
        let first = r.add(&unicast(&packets[0])).expect("start");
        assert!(!first.complete);
        assert_eq!(first.header.source, 0x1857A7);
        assert_eq!(first.header.kind, 0xE);
        assert_eq!(usize::from(first.header.length), body.len());
        // The first packet already names both ends and the message.
        let Some(Content::Message {
            names,
            message: Some(m),
        }) = first.content()
        else {
            panic!("content");
        };
        assert_eq!(names, ["l.up.up+1234", "b.up.bos"]);
        assert_eq!(m.number, 2080);
        assert_eq!(m.source.as_deref(), Some("up.l.up.1234:itc"));
        assert!(m.crc_ok.is_none());
        assert!(!r.add(&unicast(&packets[1])).expect("middle").complete);
        let whole = r.add(&unicast(&packets[2])).expect("end");
        assert!(whole.complete);
        assert_eq!(whole.packets, 3);
        assert_eq!(whole.body, body);
        assert_eq!(r.waiting(), 0);
        let Some(Content::Message {
            message: Some(m), ..
        }) = whole.content()
        else {
            panic!("content");
        };
        assert_eq!(m.layout, EmpLayout::Standard);
        assert!(m.length_ok);
        assert_eq!(m.body, payload);
        assert_eq!(m.crc_ok, Some(true));
        assert_eq!(m.time_to_live, Some(120));
        assert_eq!(m.priority(), Some(7));
        assert_eq!(m.destination.as_deref(), Some("up.b:itc.bos1"));
    }

    #[test]
    fn order_repeats_and_gaps() {
        let body: Vec<u8> = (0..100u8).collect();
        let packets = fragment_packets(1, 2, 5, 2, 0x3, &body, 3);
        assert_eq!(packets.len(), 4);
        // Out of order, with a repeat: complete once every segment is in.
        let mut r = Reassembler::default();
        assert!(r.add(&unicast(&packets[2])).is_none());
        assert!(!r.add(&unicast(&packets[0])).expect("start").complete);
        assert!(r.add(&unicast(&packets[0])).is_none());
        assert!(!r.add(&unicast(&packets[3])).expect("partial").complete);
        let whole = r.add(&unicast(&packets[1])).expect("whole");
        assert!(whole.complete);
        assert_eq!(whole.body, body);
        assert_eq!(whole.packets, 4);
        // A missing packet: never complete, and dropped after a while.
        let start = Instant::now();
        assert!(
            !r.add_at(&unicast(&packets[0]), start)
                .expect("start")
                .complete
        );
        let partial = r.add_at(&unicast(&packets[3]), start).expect("partial");
        assert!(!partial.complete);
        assert_eq!(partial.segments_received, 4);
        assert_eq!(partial.body.len(), 2 * SEGMENT);
        assert_eq!(r.waiting(), 1);
        let later = start + Duration::from_secs(FRAGMENT_SECONDS + 1);
        let other = fragment_packets(7, 8, 1, 2, 0x3, &[1, 2, 3], 15);
        assert!(r.add_at(&unicast(&other[0]), later).expect("one").complete);
        assert_eq!(r.waiting(), 0);
    }

    #[test]
    fn serials_and_radio_pairs_are_kept_apart() {
        let a: Vec<u8> = vec![0xAA; 40];
        let b: Vec<u8> = vec![0xBB; 40];
        let pa = fragment_packets(1, 2, 5, 2, 0x3, &a, 2);
        let pb = fragment_packets(1, 2, 6, 2, 0x3, &b, 2);
        let pc = fragment_packets(9, 2, 5, 2, 0x3, &b, 2);
        let mut r = Reassembler::default();
        let mut done = Vec::new();
        for p in [
            &pa[0], &pb[0], &pc[0], &pa[1], &pc[1], &pb[1], &pb[2], &pa[2], &pc[2],
        ] {
            if let Some(f) = r.add(&unicast(p)).filter(|f| f.complete) {
                done.push((f.header.source, f.header.serial, f.body));
            }
        }
        assert_eq!(done, [(1, 6, b.clone()), (1, 5, a.clone()), (9, 5, b)]);
        // The same serial used again for a different fragment restarts.
        let again = fragment_packets(1, 2, 5, 2, 0x3, &[9; 30], 2);
        assert!(!r.add(&unicast(&pa[0])).expect("old").complete);
        assert!(!r.add(&unicast(&again[0])).expect("new").complete);
        let whole = r.add(&unicast(&again[1])).expect("whole");
        assert!(whole.complete);
        assert_eq!(whole.body, [9; 30]);
    }

    #[test]
    fn name_fragment_and_addresses() {
        let mut body = vec![0; 5];
        body.extend_from_slice(&[0x12, 0x34, 0x56, 0, 12]);
        body.extend_from_slice(b"l.up.up+1234");
        body.extend_from_slice(&[1, 2, 3]);
        let packets = fragment_packets(0x123456, 0x185872, 1, 2, 0x1, &body, 1);
        let mut r = Reassembler::default();
        let whole = packets
            .iter()
            .filter_map(|p| r.add(&unicast(p)))
            .last()
            .expect("fragment");
        assert!(whole.complete);
        assert_eq!(
            whole.content(),
            Some(Content::Name {
                radio: 0x123456,
                name: "l.up.up+1234".into()
            })
        );
        assert_eq!(unit_name("l.up.up+1234").as_deref(), Some("UP 1234"));
        assert_eq!(unit_name("up.l.up.5560:tmc").as_deref(), Some("UP 5560"));
        assert_eq!(
            unit_name("ns.l.hclx.936012:itc.vtms").as_deref(),
            Some("HCLX 936012")
        );
        assert_eq!(unit_name("up.b:itc.bos1"), None);
        assert_eq!(unit_name("ns.w.123456:78.wiu"), None);
    }

    #[test]
    fn short_message_layout() {
        // Fixed header, two bytes, body: no variable header, no integrity
        // value. Told from the standard layout by the lengths.
        let mut m = vec![4, 0x08, 0x20, 1, 0x01, 0, 0, 5];
        m.extend_from_slice(&3u32.to_be_bytes());
        m.extend_from_slice(&1_765_500_000u32.to_be_bytes());
        m.extend_from_slice(&[0x00, 0x38, 1, 2, 3, 4, 5]);
        let e = Emp::parse(&m, true).expect("message");
        assert_eq!(e.layout, EmpLayout::Short);
        assert!(e.length_ok);
        assert_eq!(e.body, [1, 2, 3, 4, 5]);
        assert_eq!(e.qos, Some(0x38));
        assert_eq!(e.time.map(|t| t.timestamp()), Some(1_765_500_000));
    }
}
