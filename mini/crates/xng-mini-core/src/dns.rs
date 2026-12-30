//! Two small DNS responders: during setup every name leads to the board, so
//! that a phone opens the settings page by itself; on a home network the
//! board announces itself over multicast DNS (RFC 6762 and 6763).

use alloc::{string::String, vec, vec::Vec};

/// As Airwaves OS and Airframes' other boards announce themselves; the TXT
/// record says which product it is.
pub const SERVICE: [&str; 3] = ["_http", "_tcp", "local"];
const ALL_SERVICES: [&str; 4] = ["_services", "_dns-sd", "_udp", "local"];
const A: u16 = 1;
const PTR: u16 = 12;
const TXT: u16 = 16;
const SRV: u16 = 33;
/// Says which kinds of record a name has, and so which it has not.
const NSEC: u16 = 47;
const ANY: u16 = 255;
/// "This is the only record of its kind": drop what is cached.
const FLUSH: u16 = 0x8000;
const TTL_S: u32 = 120;

struct Question {
    name: Vec<String>,
    kind: u16,
    /// Where the question ends in the packet.
    end: usize,
}

fn name(packet: &[u8], mut at: usize) -> Option<(Vec<String>, usize)> {
    let (mut labels, mut end) = (Vec::new(), None);
    // A pointer must lead back, so this always ends.
    let mut limit = packet.len();
    loop {
        match *packet.get(at)? as usize {
            0 => return Some((labels, end.unwrap_or(at + 1))),
            n @ 1..=63 => {
                labels.push(String::from_utf8_lossy(packet.get(at + 1..at + 1 + n)?).into_owned());
                at += 1 + n;
            }
            n @ 0xC0.. => {
                let to = (n & 0x3F) << 8 | *packet.get(at + 1)? as usize;
                end.get_or_insert(at + 2);
                if to >= at.min(limit) {
                    return None;
                }
                limit = to;
                at = to;
            }
            _ => return None,
        }
        if labels.len() > 16 {
            return None;
        }
    }
}

/// The questions of a query; `None` for anything else.
fn questions(packet: &[u8]) -> Option<Vec<Question>> {
    let word = |at: usize| Some(u16::from_be_bytes(packet.get(at..at + 2)?.try_into().ok()?));
    // A response, or another operation than a query.
    if word(2)? & 0xF800 != 0 {
        return None;
    }
    let (mut at, mut out) = (12, Vec::new());
    for _ in 0..word(4)?.min(16) {
        let (name, end) = name(packet, at)?;
        let kind = word(end)?;
        word(end + 2)?;
        at = end + 4;
        out.push(Question { name, kind, end: at });
    }
    Some(out)
}

fn is(name: &[String], labels: &[&str]) -> bool {
    name.len() == labels.len() && name.iter().zip(labels).all(|(a, b)| a.eq_ignore_ascii_case(b))
}

fn put_name(out: &mut Vec<u8>, labels: &[&str]) {
    for l in labels {
        out.push(l.len() as u8);
        out.extend_from_slice(l.as_bytes());
    }
    out.push(0);
}

fn encoded(labels: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    put_name(&mut out, labels);
    out
}

fn put_record(out: &mut Vec<u8>, labels: &[&str], kind: u16, class: u16, ttl: u32, data: &[u8]) {
    put_name(out, labels);
    out.extend(kind.to_be_bytes());
    out.extend(class.to_be_bytes());
    out.extend(ttl.to_be_bytes());
    out.extend((data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
}

/// During setup: every name is this board.
pub fn captive(query: &[u8], ip: [u8; 4]) -> Option<Vec<u8>> {
    let q = questions(query)?.into_iter().next()?;
    let answers = (q.kind == A) as u16;
    let mut out = query[..2].to_vec();
    // Response, authoritative, recursion as asked.
    out.extend([0x84 | query[2] & 1, 0, 0, 1, 0, answers as u8, 0, 0, 0, 0]);
    out.extend_from_slice(&query[12..q.end]);
    if answers > 0 {
        let labels: Vec<&str> = q.name.iter().map(String::as_str).collect();
        put_record(&mut out, &labels, A, 1, 0, &ip);
    }
    Some(out)
}

/// What the board announces.
pub struct Announcement<'a> {
    /// What people see: the board's name.
    pub instance: &'a str,
    /// `<host>.local`.
    pub host: &'a str,
    pub ip: [u8; 4],
    pub port: u16,
    /// `key=value` pairs.
    pub txt: &'a [&'a str],
}

impl Announcement<'_> {
    /// The answer to a multicast query; `None` when it asks for something
    /// else. `one_shot`: the asker did not send from port 5353, and wants an
    /// ordinary answer to itself.
    pub fn answer(&self, query: &[u8], one_shot: bool) -> Option<Vec<u8>> {
        let asked = questions(query)?;
        let instance = [&[self.instance], &SERVICE[..]].concat();
        let host = [self.host, "local"];
        let wanted = |q: &&Question| {
            let of = |kind: u16| q.kind == kind || q.kind == ANY;
            is(&q.name, &SERVICE) && of(PTR)
                || is(&q.name, &ALL_SERVICES) && of(PTR)
                || is(&q.name, &instance) && (of(SRV) || of(TXT))
                // Of any kind: Macs ask for an IPv6 address too, and wait 5 s
                // unless they are told that there is none.
                || is(&q.name, &host)
        };
        let q = asked.iter().find(wanted)?;
        let services = is(&q.name, &ALL_SERVICES);
        Some(if one_shot {
            self.records(&query[..2], Some(&query[12..asked[0].end]), services)
        } else {
            self.records(&[0, 0], None, services)
        })
    }

    /// Unasked, when the board has joined the network.
    pub fn hello(&self) -> Vec<u8> {
        self.records(&[0, 0], None, false)
    }

    fn records(&self, id: &[u8], question: Option<&[u8]>, services: bool) -> Vec<u8> {
        let instance = [&[self.instance], &SERVICE[..]].concat();
        let host = [self.host, "local"];
        let flush = if question.is_some() { 0 } else { FLUSH };
        let mut out = id.to_vec();
        out.extend([0x84, 0, 0, question.is_some() as u8, 0, 5 + services as u8, 0, 0, 0, 0]);
        out.extend_from_slice(question.unwrap_or_default());
        if services {
            put_record(&mut out, &ALL_SERVICES, PTR, 1, TTL_S, &encoded(&SERVICE));
        }
        put_record(&mut out, &SERVICE, PTR, 1, TTL_S, &encoded(&instance));
        let mut srv = vec![0, 0, 0, 0];
        srv.extend(self.port.to_be_bytes());
        put_name(&mut srv, &host);
        put_record(&mut out, &instance, SRV, 1 | flush, TTL_S, &srv);
        let txt: Vec<u8> = self.txt.iter().flat_map(|t| [&[t.len() as u8], t.as_bytes()].concat()).collect();
        put_record(&mut out, &instance, TXT, 1 | flush, TTL_S, &txt);
        put_record(&mut out, &host, A, 1 | flush, TTL_S, &self.ip);
        // One byte of kinds, of which only the A record's bit is set.
        let only_a = [&encoded(&host)[..], &[0, 1, 0x80 >> A]].concat();
        put_record(&mut out, &host, NSEC, 1 | flush, TTL_S, &only_a);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(labels: &[&str], kind: u16) -> Vec<u8> {
        let mut q = vec![0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        put_name(&mut q, labels);
        q.extend(kind.to_be_bytes());
        q.extend([0, 1]);
        q
    }

    const BOARD: Announcement = Announcement {
        instance: "Roof. North",
        host: "airframes-8ad404",
        ip: [192, 168, 1, 7],
        port: 80,
        txt: &["product=Airframes Decoder"],
    };

    #[test]
    fn every_name_leads_to_the_board_during_setup() {
        let q = query(&["captive", "apple", "com"], A);
        let a = captive(&q, [192, 168, 4, 1]).unwrap();
        assert_eq!(a[..12], [0x12, 0x34, 0x85, 0, 0, 1, 0, 1, 0, 0, 0, 0]);
        assert!(a.ends_with(&[0, 4, 192, 168, 4, 1]));
        // IPv6: no such record, rather than silence.
        assert_eq!(captive(&query(&["a"], 28), [1; 4]).unwrap()[7], 0);
        assert!(captive(&a, [1; 4]).is_none());
    }

    #[test]
    fn answers_for_its_own_names_only() {
        for (labels, kind, yes) in [
            (&SERVICE[..], PTR, true),
            (&["_HTTP", "_tcp", "LOCAL"], ANY, true),
            (&ALL_SERVICES, PTR, true),
            (&["Roof. North", "_http", "_tcp", "local"], SRV, true),
            (&["airframes-8ad404", "local"], A, true),
            (&["airframes-8ad404", "local"], 28, true),
            (&["airframes-000000", "local"], 28, false),
            (&["_ipp", "_tcp", "local"], PTR, false),
            (&["airframes-000000", "local"], A, false),
        ] {
            assert_eq!(BOARD.answer(&query(labels, kind), false).is_some(), yes, "{labels:?} {kind}");
        }
        let a = BOARD.answer(&query(&SERVICE, PTR), false).unwrap();
        assert_eq!(a, BOARD.hello());
        assert_eq!(a[..12], [0, 0, 0x84, 0, 0, 0, 0, 5, 0, 0, 0, 0]);
        // The last record: this name has an IPv4 address and nothing else.
        assert!(a.ends_with(b"\x10airframes-8ad404\x05local\0\0\x01\x40"));
        let one_shot = BOARD.answer(&query(&SERVICE, PTR), true).unwrap();
        assert_eq!(one_shot[..8], [0x12, 0x34, 0x84, 0, 0, 1, 0, 5]);
    }

    #[test]
    fn hostile_packets_do_no_harm() {
        let q = query(&SERVICE, PTR);
        (0..q.len()).for_each(|n| assert!(BOARD.answer(&q[..n], true).is_none(), "{n}"));
        // A name that points to itself.
        let mut looped = q[..12].to_vec();
        looped.extend([0xC0, 12, 0, 12, 0, 1]);
        assert!(BOARD.answer(&looped, false).is_none());
        // The second question's name points into the first.
        let mut two = q.clone();
        two[5] = 2;
        two.extend([0xC0, 12, 0, 12, 0, 1]);
        assert_eq!(questions(&two).unwrap()[1].name.len(), 3);
    }
}
