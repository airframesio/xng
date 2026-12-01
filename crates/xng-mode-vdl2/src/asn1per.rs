//! Table-driven unaligned PER (X.691) decoder for the ATN-B1 ASN.1 modules
//! (ULCS/ACSE, protected-mode CPDLC, CM, ADS-C v2).
//!
//! The tables in `data/atn_asn1.json` describe each ASN.1 type: its kind,
//! members, PER-visible constraints, defaults and enumeration names (see
//! PROVENANCE.md). The decoder follows the asn1c PER runtime rules, so that
//! a value decodes here exactly when the reference decoders accept it,
//! including whole-buffer consumption ([`decode_complete`]).
//!
//! Values come out as plain JSON named after the ASN.1 definitions:
//! - SEQUENCE: an object of the members present (DEFAULT members filled in);
//! - CHOICE: an object with one key, the chosen alternative;
//! - SEQUENCE OF: an array;
//! - INTEGER: a number; ENUMERATED: the enumeration name (the number when
//!   unknown); BOOLEAN: a bool; NULL: null;
//! - character strings: a string;
//! - BIT STRING: `{"bits": n, "hex": "..."}`;
//! - OCTET STRING, OBJECT IDENTIFIER, RELATIVE-OID, ANY: `{"hex": "..."}`.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::{json, Map, Value};

/// One PER constraint: flags (1 semi-constrained, 2 constrained,
/// 4 extensible), range bits, effective bits, lower and upper bound.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Constraint(pub i64, pub i64, pub i64, pub i64, pub i64);

const APC_SEMI_CONSTRAINED: i64 = 1;
const APC_CONSTRAINED: i64 = 2;
const APC_EXTENSIBLE: i64 = 4;

impl Constraint {
    fn flags(&self) -> i64 {
        self.0
    }
    fn range_bits(&self) -> i64 {
        self.1
    }
    fn effective_bits(&self) -> i64 {
        self.2
    }
    fn lower(&self) -> i64 {
        self.3
    }
    fn upper(&self) -> i64 {
        self.4
    }
}

/// Value and size constraints, plus the permitted-alphabet code table.
#[derive(Debug, Clone, Deserialize)]
pub struct Constraints {
    pub v: Constraint,
    pub s: Constraint,
    #[serde(default)]
    pub c2v: Option<Vec<i32>>,
}

#[derive(Debug, Deserialize)]
pub struct Member {
    /// ASN.1 member name.
    pub n: String,
    /// Member type (index into the type table).
    pub t: usize,
    /// OPTIONAL or DEFAULT.
    #[serde(default)]
    pub o: u8,
    #[serde(default)]
    pub pc: Option<Constraints>,
    /// DEFAULT value, filled in when the member is absent.
    #[serde(default)]
    pub dv: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub struct Type {
    /// ASN.1 type name.
    pub n: String,
    /// SEQUENCE, CHOICE, SEQUENCE_OF, INT, BIGINT, ENUM, BOOL, NULL, STR,
    /// BITS, OCTETS, OID, RELOID or ANY.
    pub k: String,
    #[serde(default)]
    pub pc: Option<Constraints>,
    #[serde(default)]
    pub el: Vec<Member>,
    #[serde(default)]
    pub roms: usize,
    #[serde(default)]
    pub aoms: usize,
    #[serde(default)]
    pub ext_after: i64,
    #[serde(default)]
    pub ext_before: i64,
    #[serde(default)]
    pub ext_start: i64,
    #[serde(default)]
    pub canon: Option<Vec<usize>>,
    /// ENUMERATED: 1 + the number of root values when extensible, else 0.
    #[serde(default)]
    pub ext: i64,
    #[serde(default)]
    pub unsigned: i64,
    /// (value, name) pairs in PER index order.
    #[serde(default, rename = "enum")]
    pub enums: Vec<(i64, String)>,
}

#[derive(Debug, Deserialize)]
pub struct Schema {
    pub roots: HashMap<String, usize>,
    pub types: Vec<Type>,
    #[serde(skip)]
    by_name: HashMap<String, usize>,
}

impl Schema {
    /// The ATN-B1 schema embedded in this crate.
    pub fn atn() -> &'static Schema {
        static S: OnceLock<Schema> = OnceLock::new();
        S.get_or_init(|| {
            let mut s: Schema = serde_json::from_str(include_str!("../data/atn_asn1.json"))
                .expect("embedded ATN ASN.1 tables parse");
            s.by_name = s
                .types
                .iter()
                .enumerate()
                .map(|(i, t)| (t.n.clone(), i))
                .collect();
            s
        })
    }

    /// Index of a type by ASN.1 name.
    pub fn type_id(&self, name: &str) -> Option<usize> {
        self.by_name.get(name).copied()
    }

    pub fn ty(&self, id: usize) -> &Type {
        &self.types[id]
    }
}

/// Defaults asn1c applies to OCTET STRING-based types without constraints.
const OCTET_STRING_VALUE: Constraint = Constraint(APC_CONSTRAINED, 8, 8, 0, 255);
const OCTET_STRING_SIZE: Constraint = Constraint(APC_SEMI_CONSTRAINED, -1, -1, 0, 0);

/// Bit reader over a byte buffer, MSB first.
struct Bits<'a> {
    buf: &'a [u8],
    nbits: usize,
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Bits {
            buf,
            nbits: buf.len() * 8,
            pos: 0,
        }
    }

    fn bit_at(&self, i: usize) -> u32 {
        ((self.buf[i / 8] >> (7 - i % 8)) & 1) as u32
    }

    /// Up to 31 bits as a number; `None` when the data runs out.
    fn get(&mut self, n: usize) -> Option<u32> {
        if n > 31 || self.pos + n > self.nbits {
            return None;
        }
        let mut v = 0u32;
        for i in 0..n {
            v = (v << 1) | self.bit_at(self.pos + i);
        }
        self.pos += n;
        Some(v)
    }

    /// `n` bits packed MSB first into bytes.
    fn get_many(&mut self, n: usize) -> Option<Vec<u8>> {
        if self.pos + n > self.nbits {
            return None;
        }
        let mut out = vec![0u8; n.div_ceil(8)];
        for i in 0..n {
            out[i / 8] |= (self.bit_at(self.pos + i) as u8) << (7 - i % 8);
        }
        self.pos += n;
        Some(out)
    }

    /// X.691 length determinant (`ebits` >= 0: a constrained length).
    /// Returns (length, repeat): repeat marks a 16K fragment.
    fn length(&mut self, ebits: i64) -> Option<(usize, bool)> {
        if ebits >= 0 {
            return Some((self.get(ebits as usize)? as usize, false));
        }
        let v = self.get(8)?;
        if v & 0x80 == 0 {
            return Some(((v & 0x7F) as usize, false));
        }
        if v & 0x40 == 0 {
            let lo = self.get(8)?;
            return Some(((((v & 0x3F) << 8) | lo) as usize, false));
        }
        let m = v & 0x3F;
        if !(1..=4).contains(&m) {
            return None;
        }
        Some((16384 * m as usize, true))
    }

    /// Normally small length (extension bit-map lengths).
    fn ns_length(&mut self) -> Option<usize> {
        if self.get(1)? == 0 {
            return Some(self.get(6)? as usize + 1);
        }
        match self.length(-1)? {
            (n, false) => Some(n),
            _ => None,
        }
    }

    /// Normally small non-negative whole number, read the way the asn1c
    /// runtime does.
    fn nsnnwn(&mut self) -> Option<u32> {
        let mut v = self.get(7)?;
        if v & 64 != 0 {
            v &= 63;
            v <<= 2;
            v |= self.get(2)?;
            if v & 128 != 0 {
                return None;
            }
            if v == 0 {
                return Some(0);
            }
            if v >= 3 {
                return None;
            }
            return self.get(8 * v as usize);
        }
        Some(v)
    }

    /// Constrained whole number of `n` bits (more than 31 allowed).
    fn whole(&mut self, n: usize) -> Option<u64> {
        if n <= 31 {
            return self.get(n).map(u64::from);
        }
        if n > 64 {
            return None;
        }
        let hi = self.get(31)? as u64;
        let lo = self.whole(n - 31)?;
        Some((hi << (n - 31)) | lo)
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Two's complement big-endian integer, as asn_INTEGER2long reads it.
fn int_from_bytes(b: &[u8]) -> Option<i64> {
    if b.is_empty() {
        return Some(0);
    }
    // Drop redundant leading sign octets.
    let mut s = b;
    while s.len() > 1 && ((s[0] == 0x00 && s[1] & 0x80 == 0) || (s[0] == 0xFF && s[1] & 0x80 != 0))
    {
        s = &s[1..];
    }
    if s.len() > 8 {
        return None;
    }
    let mut v: i64 = if s[0] & 0x80 != 0 { -1 } else { 0 };
    for &x in s {
        v = (v << 8) | x as i64;
    }
    Some(v)
}

struct Decoder<'s> {
    s: &'s Schema,
    depth: usize,
}

impl Decoder<'_> {
    fn decode(&mut self, t: usize, pc: Option<&Constraints>, b: &mut Bits) -> Option<Value> {
        self.depth += 1;
        if self.depth > 64 {
            return None;
        }
        let ty = self.s.ty(t);
        let pc = pc.or(ty.pc.as_ref());
        let v = match ty.k.as_str() {
            "SEQUENCE" => self.sequence(ty, b),
            "CHOICE" => self.choice(ty, pc, b),
            "SEQUENCE_OF" => self.sequence_of(ty, pc, b),
            "INT" | "BIGINT" => integer(ty, pc, b).map(Value::from),
            "ENUM" => enumerated(ty, pc, b),
            "BOOL" => b.get(1).map(|x| Value::Bool(x == 1)),
            "NULL" => Some(Value::Null),
            "STR" | "OCTETS" | "OID" | "RELOID" | "BITS" => octet_string(ty, pc, b),
            "ANY" => any(b),
            _ => None,
        };
        self.depth -= 1;
        v
    }

    fn sequence(&mut self, ty: &Type, b: &mut Bits) -> Option<Value> {
        let in_ext = |i: usize| (i as i64) > ty.ext_after && (i as i64) < ty.ext_before;
        let extended = if ty.ext_before >= 0 {
            b.get(1)? == 1
        } else {
            false
        };
        let presence = b.get_many(ty.roms)?;
        let mut pbits = Bits {
            buf: &presence,
            nbits: ty.roms,
            pos: 0,
        };
        let mut out = Map::new();
        for (i, m) in ty.el.iter().enumerate() {
            if in_ext(i) {
                continue;
            }
            if m.o != 0 && pbits.get(1) == Some(0) {
                if let Some(d) = self.default(m) {
                    out.insert(m.n.clone(), d);
                }
                continue;
            }
            let v = self.decode(m.t, m.pc.as_ref(), b)?;
            out.insert(m.n.clone(), v);
        }
        if extended {
            let n = b.ns_length()?;
            let map = b.get_many(n)?;
            let mut ebits = Bits {
                buf: &map,
                nbits: n,
                pos: 0,
            };
            let start = (ty.ext_after + 1).max(0) as usize;
            for (i, m) in ty.el.iter().enumerate().skip(start) {
                if !in_ext(i) {
                    continue;
                }
                match ebits.get(1) {
                    None => break,
                    Some(0) => continue,
                    Some(_) => {}
                }
                let v = self.open_type(m.t, m.pc.as_ref(), b)?;
                out.insert(m.n.clone(), v);
            }
            // The runtime skips at most one unknown extension addition.
            loop {
                match ebits.get(1) {
                    None => break,
                    Some(0) => continue,
                    Some(_) => {
                        open_type_bytes(b)?;
                        break;
                    }
                }
            }
        }
        for m in ty.el.iter().skip(ty.roms).take(ty.aoms) {
            if let Some(d) = self.default(m) {
                out.entry(m.n.clone()).or_insert(d);
            }
        }
        Some(Value::Object(out))
    }

    /// A member's DEFAULT value, shaped like a decoded value.
    fn default(&self, m: &Member) -> Option<Value> {
        let d = m.dv.as_ref()?;
        let ty = self.s.ty(m.t);
        Some(match (ty.k.as_str(), d.as_i64()) {
            ("ENUM", Some(n)) => ty
                .enums
                .iter()
                .find(|(v, _)| *v == n)
                .map_or(json!(n), |(_, name)| json!(name)),
            ("BOOL", Some(n)) => json!(n != 0),
            _ => d.clone(),
        })
    }

    fn choice(&mut self, ty: &Type, pc: Option<&Constraints>, b: &mut Bits) -> Option<Value> {
        let mut ct = pc.map(|c| c.v);
        if let Some(c) = ct {
            if c.flags() & APC_EXTENSIBLE != 0 && b.get(1)? == 1 {
                ct = None;
            }
        }
        let (mut idx, open) = match ct {
            Some(c) if c.range_bits() >= 0 => {
                let v = b.get(c.range_bits() as usize)? as i64;
                if v > c.upper() {
                    return None;
                }
                (v as usize, false)
            }
            _ => {
                if ty.ext_start == -1 {
                    return None;
                }
                let v = b.nsnnwn()? as i64 + ty.ext_start;
                if v >= ty.el.len() as i64 {
                    return None;
                }
                (v as usize, true)
            }
        };
        if let Some(canon) = &ty.canon {
            idx = *canon.get(idx)?;
        }
        let m = ty.el.get(idx)?;
        let v = if open {
            self.open_type(m.t, m.pc.as_ref(), b)?
        } else {
            self.decode(m.t, m.pc.as_ref(), b)?
        };
        let mut out = Map::new();
        out.insert(m.n.clone(), v);
        Some(Value::Object(out))
    }

    fn sequence_of(&mut self, ty: &Type, pc: Option<&Constraints>, b: &mut Bits) -> Option<Value> {
        let elm = ty.el.first()?;
        let mut ct = pc.map(|c| c.s);
        if let Some(c) = ct {
            if c.flags() & APC_EXTENSIBLE != 0 && b.get(1)? == 1 {
                ct = None;
            }
        }
        let mut n: i64 = match ct {
            Some(c) if c.effective_bits() >= 0 => {
                b.get(c.effective_bits() as usize)? as i64 + c.lower()
            }
            _ => -1,
        };
        let mut out = Vec::new();
        loop {
            let mut repeat = false;
            if n < 0 {
                let (len, r) = b.length(ct.map_or(-1, |c| c.effective_bits()))?;
                n = len as i64;
                repeat = r;
            }
            for _ in 0..n {
                out.push(self.decode(elm.t, elm.pc.as_ref(), b)?);
            }
            n = -1;
            if !repeat {
                break;
            }
        }
        Some(Value::Array(out))
    }

    /// An open type: a length-prefixed octet string holding the value,
    /// padded with zero bits.
    fn open_type(&mut self, t: usize, pc: Option<&Constraints>, b: &mut Bits) -> Option<Value> {
        let buf = open_type_bytes(b)?;
        let mut inner = Bits::new(&buf);
        let v = self.decode(t, pc, &mut inner)?;
        let padding = inner.nbits - inner.pos;
        let ok = (padding < 8 || (inner.pos == 0 && inner.nbits == 8))
            && inner.get(padding.min(31)) == Some(0);
        ok.then_some(v)
    }
}

fn open_type_bytes(b: &mut Bits) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    loop {
        let (n, repeat) = b.length(-1)?;
        buf.extend(b.get_many(n * 8)?);
        if !repeat {
            break;
        }
    }
    Some(buf)
}

fn integer(_ty: &Type, pc: Option<&Constraints>, b: &mut Bits) -> Option<i64> {
    let mut ct = pc.map(|c| c.v);
    if let Some(c) = ct {
        if c.flags() & APC_EXTENSIBLE != 0 && b.get(1)? == 1 {
            ct = None;
        }
    }
    if let Some(c) = ct {
        if c.flags() != 0 && c.range_bits() >= 0 {
            let v = b.whole(c.range_bits() as usize)?;
            return Some((v as i64).wrapping_add(c.lower()));
        }
    }
    // Length-prefixed octets. A semi-constrained value is non-negative
    // (the runtime keeps a leading zero octet before it).
    let semi = ct.is_some_and(|c| c.flags() & APC_SEMI_CONSTRAINED != 0);
    let mut bytes = if semi { vec![0u8] } else { Vec::new() };
    loop {
        let (n, repeat) = b.length(-1)?;
        bytes.extend(b.get_many(n * 8)?);
        if !repeat {
            break;
        }
    }
    let v = int_from_bytes(&bytes)?;
    match ct {
        Some(c) if c.lower() != 0 => v.checked_add(c.lower()),
        _ => Some(v),
    }
}

fn enumerated(ty: &Type, pc: Option<&Constraints>, b: &mut Bits) -> Option<Value> {
    let mut ct = Some(pc?.v);
    if let Some(c) = ct {
        if c.flags() & APC_EXTENSIBLE != 0 && b.get(1)? == 1 {
            ct = None;
        }
    }
    let idx = match ct {
        Some(c) if c.range_bits() >= 0 => {
            let v = b.get(c.range_bits() as usize)? as i64;
            let limit = if ty.ext != 0 {
                ty.ext - 1
            } else {
                ty.enums.len() as i64
            };
            if v >= limit {
                return None;
            }
            v
        }
        _ => {
            if ty.ext == 0 {
                return None;
            }
            let v = b.nsnnwn()? as i64 + ty.ext - 1;
            if v >= ty.enums.len() as i64 {
                return None;
            }
            v
        }
    };
    let (_, name) = ty.enums.get(idx as usize)?;
    Some(json!(name))
}

fn octet_string(ty: &Type, pc: Option<&Constraints>, b: &mut Bits) -> Option<Value> {
    let bit_string = ty.k == "BITS";
    let (mut cval, mut csiz) = match pc {
        Some(c) => (c.v, c.s),
        None => (OCTET_STRING_VALUE, OCTET_STRING_SIZE),
    };
    let canonical_bits = if bit_string { 1 } else { 8 };
    let mut unit_bits = canonical_bits;
    if !bit_string && cval.flags() & APC_CONSTRAINED != 0 {
        unit_bits = cval.range_bits();
    }
    let mut c2v = pc.and_then(|c| c.c2v.as_ref());
    if csiz.flags() & APC_EXTENSIBLE != 0 && b.get(1)? == 1 {
        csiz = OCTET_STRING_SIZE;
        cval = OCTET_STRING_VALUE;
        unit_bits = canonical_bits;
        c2v = None;
    }
    let mut data: Vec<u8> = Vec::new();
    let mut nbits = 0usize;
    let mut lengths = Vec::new();
    if csiz.effective_bits() == 0 {
        lengths.push(csiz.upper());
    }
    loop {
        let units = match lengths.pop() {
            Some(n) => (n, false),
            None => {
                let (len, repeat) = b.length(csiz.effective_bits())?;
                (len as i64 + csiz.lower(), repeat)
            }
        };
        let (n, repeat) = units;
        if n < 0 {
            return None;
        }
        let n = n as usize;
        if bit_string {
            let bytes = b.get_many(n)?;
            for i in 0..n {
                let bit = (bytes[i / 8] >> (7 - i % 8)) & 1;
                if nbits.is_multiple_of(8) {
                    data.push(0);
                }
                if let Some(last) = data.last_mut() {
                    *last |= bit << (7 - nbits % 8);
                }
                nbits += 1;
            }
        } else {
            for _ in 0..n {
                data.push(character(b, unit_bits, cval, c2v)?);
            }
        }
        if !repeat || csiz.effective_bits() == 0 {
            break;
        }
    }
    Some(match ty.k.as_str() {
        "BITS" => json!({ "bits": nbits, "hex": hex(&data) }),
        "STR" => json!(data.iter().map(|&c| c as char).collect::<String>()),
        _ => json!({ "hex": hex(&data) }),
    })
}

/// One character of a known-multiplier string (X.691 27.5.4), read the
/// way the asn1c runtime does.
fn character(b: &mut Bits, unit_bits: i64, cval: Constraint, c2v: Option<&Vec<i32>>) -> Option<u8> {
    if !(1..=31).contains(&unit_bits) {
        return None;
    }
    let ub = cval.upper();
    let code = b.get(unit_bits as usize)? as i64;
    let mut lb = cval.lower();
    if (ub as u64) <= (2u64 << (unit_bits - 1)) {
        lb = 0;
    } else if let Some(map) = c2v {
        return u8::try_from(*map.get(code as usize)?).ok();
    }
    if lb == 0 && unit_bits == 8 {
        return Some(code as u8);
    }
    let ch = code + lb;
    if ch > ub {
        return None;
    }
    u8::try_from(ch).ok()
}

fn any(b: &mut Bits) -> Option<Value> {
    let mut data = Vec::new();
    loop {
        let (n, repeat) = b.length(-1)?;
        if n == 0 && !data.is_empty() {
            break;
        }
        data.extend(b.get_many(n * 8)?);
        if !repeat {
            break;
        }
    }
    Some(json!({ "hex": hex(&data) }))
}

/// Decode `buf` as the named type, requiring the value to use the whole
/// buffer (all but the zero padding of the last octet), like
/// `uper_decode_complete` and the reference decoders.
pub fn decode_complete(type_name: &str, buf: &[u8]) -> Option<Value> {
    let s = Schema::atn();
    let t = s.type_id(type_name)?;
    let mut b = Bits::new(buf);
    let v = Decoder { s, depth: 0 }.decode(t, None, &mut b)?;
    let consumed = if b.pos > 0 {
        b.pos.div_ceil(8)
    } else if buf.first() == Some(&0) {
        1
    } else {
        return None;
    };
    (consumed == buf.len()).then_some(v)
}

/// Bytes of a decoded BIT STRING / OCTET STRING value.
pub fn value_bytes(v: &Value) -> Option<Vec<u8>> {
    let h = v.get("hex")?.as_str()?;
    (0..h.len() / 2)
        .map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok())
        .collect()
}

/// The one alternative of a decoded CHOICE value.
pub fn choice(v: &Value) -> Option<(&str, &Value)> {
    let m = v.as_object()?;
    if m.len() != 1 {
        return None;
    }
    m.iter().next().map(|(k, v)| (k.as_str(), v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_load() {
        let s = Schema::atn();
        for root in [
            "ACSE-apdu",
            "Fully-encoded-data",
            "ADSAircraftPDUs",
            "ADSReport",
            "CMAircraftMessage",
        ] {
            assert!(s.roots.contains_key(root), "{root}");
        }
    }

    #[test]
    fn fully_encoded_data_and_cpdlc_wilco() {
        // F-E-D, presentation context 3, a downlink send with a WILCO
        // (built by hand from the ASN.1: see atn_cpdlc tests).
        let wilco = crate::atn_cpdlc::build_downlink_wilco_for_test();
        let fed = crate::ulcs::fully_encoded(&wilco, wilco.len() * 8);
        let v = decode_complete("Fully-encoded-data", &fed).unwrap();
        let pdv = &v["data"];
        assert_eq!(pdv["presentation-context-identifier"], 3);
        let (alt, bits) = choice(&pdv["presentation-data-values"]).unwrap();
        assert_eq!(alt, "arbitrary");
        let app = value_bytes(bits).unwrap();
        let pdu = decode_complete("ProtectedAircraftPDUs", &app).unwrap();
        assert_eq!(choice(&pdu).unwrap().0, "send");
    }

    #[test]
    fn trailing_octets_are_rejected() {
        let wilco = crate::atn_cpdlc::build_downlink_wilco_for_test();
        let mut fed = crate::ulcs::fully_encoded(&wilco, wilco.len() * 8);
        fed.push(0);
        assert!(decode_complete("Fully-encoded-data", &fed).is_none());
    }
}
