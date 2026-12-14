//! The 77-bit FT8/FT4 message: unpacking every message type into text and
//! fields, and the callsign hash table that resolves hashed calls.
//!
//! Layouts follow "The FT4 and FT8 Communication Protocols" (QEX 2020) and
//! its published support files; see PROVENANCE.md.

use serde::Serialize;
use std::collections::HashMap;

const NTOKENS: u32 = 2_063_592;
const MAX22: u32 = 4_194_304;
const MAXGRID4: u32 = 32_400;

const A1: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const A2: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const A3: &[u8] = b"0123456789";
const A4: &[u8] = b" ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const A38: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/";
const A42: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ+-./?";

/// ARRL/RAC sections (Field Day exchange), in the order of the published list.
const SECTIONS: [&str; 84] = [
    "AB", "AK", "AL", "AR", "AZ", "BC", "CO", "CT", "DE", "EB", "EMA", "ENY", "EPA", "EWA", "GA",
    "GTA", "IA", "ID", "IL", "IN", "KS", "KY", "LA", "LAX", "MAR", "MB", "MDC", "ME", "MI", "MN",
    "MO", "MS", "MT", "NC", "ND", "NE", "NFL", "NH", "NL", "NLI", "NM", "NNJ", "NNY", "NT", "NTX",
    "NV", "OH", "OK", "ONE", "ONN", "ONS", "OR", "ORG", "PAC", "PR", "QC", "RI", "SB", "SC", "SCV",
    "SD", "SDG", "SF", "SFL", "SJV", "SK", "SNJ", "STX", "SV", "TN", "UT", "VA", "VI", "VT", "WCF",
    "WI", "WMA", "WNY", "WPA", "WTX", "WV", "WWA", "WY", "DX",
];

/// US states and Canadian provinces (RTTY Roundup exchange).
const STATES: [&str; 65] = [
    "AL", "AK", "AZ", "AR", "CA", "CO", "CT", "DE", "FL", "GA", "HI", "ID", "IL", "IN", "IA", "KS",
    "KY", "LA", "ME", "MD", "MA", "MI", "MN", "MS", "MO", "MT", "NE", "NV", "NH", "NJ", "NM", "NY",
    "NC", "ND", "OH", "OK", "OR", "PA", "RI", "SC", "SD", "TN", "TX", "UT", "VT", "VA", "WA", "WV",
    "WI", "WY", "NB", "NS", "QC", "ON", "MB", "SK", "AB", "BC", "NWT", "NF", "LB", "NU", "YT",
    "PEI", "DC",
];

/// The 22-bit hash of a callsign (the 12- and 10-bit hashes are its top bits).
pub fn hash22(call: &str) -> Option<u32> {
    let mut n: u64 = 0;
    let b = call.as_bytes();
    if b.is_empty() || b.len() > 11 {
        return None;
    }
    for i in 0..11 {
        let c = b.get(i).copied().unwrap_or(b' ');
        let j = A38.iter().position(|&x| x == c)? as u64;
        n = n.wrapping_mul(38).wrapping_add(j);
    }
    Some((n.wrapping_mul(47_055_833_459) >> (64 - 22)) as u32)
}

/// Callsigns heard so far, by hash. Messages carry some calls only as a
/// 10-, 12- or 22-bit hash; a receiver shows them once it has heard the
/// full call in another message.
#[derive(Debug, Default, Clone)]
pub struct CallHash {
    h22: HashMap<u32, String>,
    h12: HashMap<u32, String>,
    h10: HashMap<u32, String>,
}

impl CallHash {
    pub fn new() -> Self {
        Self::default()
    }

    /// Remember a full callsign.
    pub fn insert(&mut self, call: &str) {
        if call.len() < 3 || call.starts_with('<') {
            return;
        }
        if let Some(h) = hash22(call) {
            self.h22.insert(h, call.to_string());
            self.h12.insert(h >> 10, call.to_string());
            self.h10.insert(h >> 12, call.to_string());
        }
    }

    fn show(c: Option<&String>) -> String {
        match c {
            Some(c) => format!("<{c}>"),
            None => "<...>".to_string(),
        }
    }

    /// True when this exact callsign has been heard.
    pub fn knows(&self, call: &str) -> bool {
        hash22(call).is_some_and(|h| self.h22.get(&h).is_some_and(|c| c == call))
    }

    pub fn len(&self) -> usize {
        self.h22.len()
    }

    pub fn is_empty(&self) -> bool {
        self.h22.is_empty()
    }
}

/// A decoded message: the text as WSJT-X prints it, plus its parts.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Unpacked {
    /// Message text in the conventional form, e.g. `CQ K1ABC FN42`.
    pub text: String,
    /// Message type as `i3.n3` (n3 only for i3 = 0), e.g. `1`, `0.5`.
    pub kind: String,
    /// What the type is called.
    pub kind_name: &'static str,
    /// The station called (first callsign field), when the type has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// The sending station, when the type has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Four- or six-character locator, when sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grid: Option<String>,
    /// Signal report in dB, when sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<i32>,
    /// Full callsigns this message revealed (to add to the hash table).
    #[serde(skip)]
    pub calls: Vec<String>,
}

fn field(bits: u128, start: usize, len: usize) -> u64 {
    ((bits >> (77 - start - len)) & ((1u128 << len) - 1)) as u64
}

/// Unpack a 28-bit callsign field. Returns the text and, for a real
/// (unhashed) callsign, the same text to remember.
fn unpack28(n28: u32, hash: &CallHash) -> Option<(String, Option<String>)> {
    if n28 < NTOKENS {
        return match n28 {
            0 => Some(("DE".into(), None)),
            1 => Some(("QRZ".into(), None)),
            2 => Some(("CQ".into(), None)),
            3..=1002 => Some((format!("CQ {:03}", n28 - 3), None)),
            1003..=532_443 => {
                let mut n = n28 - 1003;
                let mut s = [b' '; 4];
                for i in (0..4).rev() {
                    s[i] = A4[(n % 27) as usize];
                    n /= 27;
                }
                let t = String::from_utf8_lossy(&s).trim().to_string();
                if t.contains(' ') || t.is_empty() {
                    return None;
                }
                Some((format!("CQ {t}"), None))
            }
            _ => None,
        };
    }
    let n = n28 - NTOKENS;
    if n < MAX22 {
        return Some((CallHash::show(hash.h22.get(&n)), None));
    }
    let mut n = n - MAX22;
    let i6 = n % 27;
    n /= 27;
    let i5 = n % 27;
    n /= 27;
    let i4 = n % 27;
    n /= 27;
    let i3 = n % 10;
    n /= 10;
    let i2 = n % 36;
    n /= 36;
    if n >= 37 {
        return None;
    }
    let raw = [
        A1[n as usize],
        A2[i2 as usize],
        A3[i3 as usize],
        A4[i4 as usize],
        A4[i5 as usize],
        A4[i6 as usize],
    ];
    let mut call = String::from_utf8_lossy(&raw).trim().to_string();
    if call.contains(' ') || call.len() < 3 {
        return None;
    }
    // Two prefixes that do not fit the pattern are sent under stand-ins.
    if let Some(rest) = call.strip_prefix("3D0") {
        call = format!("3DA0{rest}");
    } else if call.starts_with('Q') && call.as_bytes()[1].is_ascii_uppercase() {
        call = format!("3X{}", &call[1..]);
    }
    Some((call.clone(), Some(call)))
}

fn grid4(n: u32) -> String {
    let d = n % 10;
    let c = (n / 10) % 10;
    let b = (n / 100) % 18;
    let a = n / 1800;
    format!(
        "{}{}{}{}",
        (b'A' + a as u8) as char,
        (b'A' + b as u8) as char,
        c,
        d
    )
}

fn base_text(mut v: u128, alphabet: &[u8], len: usize) -> String {
    let mut s = vec![b' '; len];
    let base = alphabet.len() as u128;
    for i in (0..len).rev() {
        s[i] = alphabet[(v % base) as usize];
        v /= base;
    }
    String::from_utf8_lossy(&s).trim().to_string()
}

fn with_suffix(call: &str, flag: u64, suffix: &str) -> String {
    if flag == 1 && call.len() >= 3 && !call.starts_with("CQ") {
        format!("{call}{suffix}")
    } else if flag == 1 && call.len() >= 3 {
        format!("{call}{suffix}")
    } else {
        call.to_string()
    }
}

fn strip_brackets(s: &str) -> Option<String> {
    if s == "<...>" {
        None
    } else {
        Some(s.trim_start_matches('<').trim_end_matches('>').to_string())
    }
}

/// Unpack a 77-bit message (first bit most significant in the low 77 bits
/// of `bits`). Returns `None` for bit patterns no message type produces.
/// Does not modify the hash table: the caller adds `calls` once it accepts
/// the decode.
pub fn unpack77(bits: u128, hash: &CallHash) -> Option<Unpacked> {
    let i3 = field(bits, 74, 3);
    let n3 = field(bits, 71, 3);
    let mut u = Unpacked {
        text: String::new(),
        kind: if i3 == 0 {
            format!("0.{n3}")
        } else {
            i3.to_string()
        },
        kind_name: "",
        to: None,
        from: None,
        grid: None,
        report: None,
        calls: Vec::new(),
    };
    match (i3, n3) {
        (0, 0) => {
            u.kind_name = "free text";
            let v = bits >> 6;
            if v >= 42u128.pow(13) {
                return None;
            }
            u.text = base_text(v, A42, 13);
            if u.text.is_empty() {
                return None;
            }
        }
        (0, 1) => {
            u.kind_name = "DXpedition";
            let (c1, k1) = unpack28(field(bits, 0, 28) as u32, hash)?;
            let (c2, k2) = unpack28(field(bits, 28, 28) as u32, hash)?;
            k1.as_ref()?;
            k2.as_ref()?;
            let h10 = field(bits, 56, 10) as u32;
            let rpt = 2 * field(bits, 66, 5) as i32 - 30;
            let c3 = CallHash::show(hash.h10.get(&h10));
            u.text = format!("{c1} RR73; {c2} {c3} {rpt:+03}");
            u.to = Some(c2.clone());
            u.from = strip_brackets(&c3);
            u.report = Some(rpt);
            u.calls.extend(k1.into_iter().chain(k2));
        }
        (0, 3) | (0, 4) => {
            u.kind_name = "ARRL Field Day";
            let (c1, k1) = unpack28(field(bits, 0, 28) as u32, hash)?;
            let (c2, k2) = unpack28(field(bits, 28, 28) as u32, hash)?;
            if c1.starts_with("CQ") || c1 == "DE" || c1 == "QRZ" || k2.is_none() {
                return None;
            }
            let r = field(bits, 56, 1);
            let ntx = field(bits, 57, 4) + 1 + if n3 == 4 { 16 } else { 0 };
            let class = (b'A' + field(bits, 61, 3) as u8) as char;
            let isec = field(bits, 64, 7) as usize;
            if isec < 1 || isec > SECTIONS.len() {
                return None;
            }
            let sec = SECTIONS[isec - 1];
            u.text = if r == 1 {
                format!("{c1} {c2} R {ntx}{class} {sec}")
            } else {
                format!("{c1} {c2} {ntx}{class} {sec}")
            };
            u.to = strip_brackets(&c1);
            u.from = Some(c2);
            u.calls.extend(k1.into_iter().chain(k2));
        }
        (0, 5) => {
            u.kind_name = "telemetry";
            let v = bits >> 6;
            let s = format!("{v:018X}");
            let t = s.trim_start_matches('0');
            u.text = if t.is_empty() { "0".into() } else { t.into() };
        }
        (1, _) | (2, _) => {
            u.kind_name = if i3 == 1 { "standard" } else { "EU VHF" };
            let suffix = if i3 == 1 { "/R" } else { "/P" };
            let (c1, k1) = unpack28(field(bits, 0, 28) as u32, hash)?;
            let (c2, k2) = unpack28(field(bits, 29, 28) as u32, hash)?;
            if c2.starts_with("CQ") || c2 == "DE" || c2 == "QRZ" {
                return None;
            }
            let c1 = with_suffix(&c1, field(bits, 28, 1), suffix);
            let c2 = with_suffix(&c2, field(bits, 57, 1), suffix);
            let r = field(bits, 58, 1);
            let g = field(bits, 59, 15) as u32;
            let cq = c1.starts_with("CQ");
            if g <= MAXGRID4 {
                let grid = grid4(g);
                if r == 1 {
                    if cq {
                        return None;
                    }
                    u.text = format!("{c1} {c2} R {grid}");
                } else {
                    u.text = format!("{c1} {c2} {grid}");
                }
                // The locator RR73 (open sea in the Arctic) is how "RR73" is
                // sent to end a contact: not a position.
                if grid != "RR73" || cq {
                    u.grid = Some(grid);
                }
            } else {
                let irpt = g - MAXGRID4;
                if cq && irpt >= 2 {
                    return None;
                }
                match irpt {
                    1 => u.text = format!("{c1} {c2}"),
                    2 => u.text = format!("{c1} {c2} RRR"),
                    3 => u.text = format!("{c1} {c2} RR73"),
                    4 => u.text = format!("{c1} {c2} 73"),
                    _ => {
                        let mut snr = irpt as i32 - 35;
                        if snr > 50 {
                            snr -= 101;
                        }
                        if !(-50..=49).contains(&snr) {
                            return None;
                        }
                        u.text = if r == 1 {
                            format!("{c1} {c2} R{snr:+03}")
                        } else {
                            format!("{c1} {c2} {snr:+03}")
                        };
                        u.report = Some(snr);
                    }
                }
            }
            if !cq && c1 != "DE" && c1 != "QRZ" {
                u.to = strip_brackets(c1.trim_end_matches(suffix));
            }
            u.from = strip_brackets(&c2);
            u.calls.extend(k1.into_iter().chain(k2));
        }
        (3, _) => {
            u.kind_name = "RTTY Roundup";
            let tu = field(bits, 0, 1);
            let (c1, k1) = unpack28(field(bits, 1, 28) as u32, hash)?;
            let (c2, k2) = unpack28(field(bits, 29, 28) as u32, hash)?;
            if c1.starts_with("CQ") || c1 == "DE" || c1 == "QRZ" || k2.is_none() {
                return None;
            }
            let r = field(bits, 57, 1);
            let rst = format!("5{}9", field(bits, 58, 3) + 2);
            let nexch = field(bits, 61, 13) as usize;
            let exch = if nexch > 8000 {
                let i = nexch - 8000;
                if i < 1 || i > STATES.len() {
                    return None;
                }
                STATES[i - 1].to_string()
            } else {
                if nexch < 1 {
                    return None;
                }
                format!("{nexch:04}")
            };
            u.text = format!(
                "{}{c1} {c2} {}{rst} {exch}",
                if tu == 1 { "TU; " } else { "" },
                if r == 1 { "R " } else { "" }
            );
            u.to = strip_brackets(&c1);
            u.from = Some(c2);
            u.calls.extend(k1.into_iter().chain(k2));
        }
        (4, _) => {
            u.kind_name = "nonstandard call";
            let h12 = field(bits, 0, 12) as u32;
            let n58 = field(bits, 12, 58);
            let flip = field(bits, 70, 1);
            let rpt = field(bits, 71, 2);
            let cq = field(bits, 73, 1);
            if n58 >= 38u64.pow(11) {
                return None;
            }
            let c11 = base_text(n58 as u128, A38, 11);
            if c11.len() < 3 || c11.contains(' ') {
                return None;
            }
            let c3 = CallHash::show(hash.h12.get(&h12));
            if cq == 1 {
                u.text = format!("CQ {c11}");
                u.from = Some(c11.clone());
            } else {
                let (a, b) = if flip == 0 {
                    (c3.clone(), c11.clone())
                } else {
                    (c11.clone(), c3.clone())
                };
                let tail = ["", " RRR", " RR73", " 73"][rpt as usize];
                u.text = format!("{a} {b}{tail}");
                u.to = strip_brackets(&a);
                u.from = strip_brackets(&b);
            }
            u.calls.push(c11);
        }
        (5, _) => {
            u.kind_name = "EU VHF contest";
            let h12 = field(bits, 0, 12) as u32;
            let h22 = field(bits, 12, 22) as u32;
            let r = field(bits, 34, 1);
            let rs = 52 + field(bits, 35, 3);
            let serial = field(bits, 38, 11);
            let mut g = field(bits, 49, 25) as u32;
            if g >= 18 * 18 * 10 * 10 * 24 * 24 {
                return None;
            }
            let f = g % 24;
            g /= 24;
            let e = g % 24;
            g /= 24;
            let grid = format!(
                "{}{}{}",
                grid4(g),
                (b'A' + e as u8) as char,
                (b'A' + f as u8) as char
            );
            let c1 = CallHash::show(hash.h12.get(&h12));
            let c2 = CallHash::show(hash.h22.get(&h22));
            u.text = format!(
                "{c1} {c2} {}{rs}{serial:04} {grid}",
                if r == 1 { "R " } else { "" }
            );
            u.to = strip_brackets(&c1);
            u.from = strip_brackets(&c2);
            u.grid = Some(grid);
        }
        _ => return None,
    }
    Some(u)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(s: &str) -> u128 {
        s.bytes().fold(0u128, |a, b| (a << 1) | (b - b'0') as u128)
    }

    #[test]
    fn hash_matches_published_program() {
        // hash22calc (WSJT-X 2.7.0) for "K1ABC".
        assert_eq!(hash22("K1ABC"), Some(2920267));
        assert_eq!(hash22("PJ4/K1ABC"), Some(1420834));
        let mut t = CallHash::new();
        t.insert("K1ABC");
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn standard_message() {
        let u = unpack77(
            bits("00000000000000000000000000100000010011011110111100011010100010100001100110001"),
            &CallHash::new(),
        )
        .unwrap();
        assert_eq!(u.text, "CQ K1ABC FN42");
        assert_eq!(u.from.as_deref(), Some("K1ABC"));
        assert_eq!(u.grid.as_deref(), Some("FN42"));
    }
}
