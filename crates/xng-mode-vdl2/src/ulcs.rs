//! ATN upper layers (ULCS, ICAO Doc 9705 SV IV / Doc 9880 Part IV) between
//! COTP and the ATN-B1 applications.
//!
//! The layering follows dumpvdl2's `icao_apdu_parse` (icao.c):
//!
//! * COTP user data whose first octet has bit 8 set is an X.225 short-form
//!   SPDU (Short Connect, Accept, Accept Continue, Refuse, Refuse Continue),
//!   then one X.226 presentation octet (low two bits 2 = unaligned PER),
//!   then an ACSE-apdu.
//! * Otherwise session and presentation use the null encoding and the data
//!   is X.226 Fully-encoded-data: presentation context 1 carries an
//!   ACSE-apdu, 3 the application PDU itself. When that does not decode, the
//!   data is read as a bare ACSE-apdu (CPDLC aborts in COTP DR TPDUs).
//! * The ACSE user-information is an EXTERNAL whose `arbitrary` BIT STRING is
//!   the application PDU: CPDLC (ProtectedAircraft/GroundPDUs), then CM. An
//!   AARQ's calling AE-qualifier names the application (22 CPDLC, 1 CM,
//!   0 ADS); other APDUs try each in turn. CPDLC aborts are only accepted in
//!   an ABRT.
//!
//! The structures are from docs/asn1/atn-ulcs.asn (ULCS and ACSE-1), encoded
//! with unaligned PER (ITU-T X.691). Like dumpvdl2's `uper_decode_complete`,
//! a Fully-encoded-data or ACSE-apdu must use the whole buffer (up to seven
//! padding bits), which keeps CPDLC data from being read as one of them.
//!
//! ADS-C v2 (ADSAircraftPDUs/ADSGroundPDUs) is recognised by its AE-qualifier
//! but not decoded.

use serde_json::{Value, json};

use crate::atn_cpdlc::{Per, parse_cm_ground, parse_cm_logon, parse_pdus};

/// ICAO application types (AE-qualifier form 2, dumpvdl2 icao.h).
const APP_ADS: i64 = 0;
const APP_CM: i64 = 1;
const APP_CPDLC: i64 = 22;

/// Decode COTP user data through session, presentation and ACSE.
///
/// `air` is true when the aircraft sent the frame, false when a ground
/// station did, and `None` when unknown (both directions are tried).
/// Returns an object holding any of `session`, `acse`,
/// `presentation_context` and `app` (the CPDLC or CM PDU), or `None` when
/// the data is none of these.
pub fn parse(user: &[u8], air: Option<bool>) -> Option<Value> {
    let first = *user.first()?;
    if first & 0x80 != 0 {
        return parse_spdu(user, air);
    }
    parse_fully_encoded_data(user, air).or_else(|| parse_acse(user, air))
}

/// X.225 short-form SPDU, X.226 PPDU octet and the ACSE-apdu after them.
fn parse_spdu(b: &[u8], air: Option<bool>) -> Option<Value> {
    let id = b[0] & 0xF8;
    let name = match id {
        0xE8 => "Short Connect",
        0xF0 => "Short Accept",
        0xD8 => "Short Accept Continue",
        0xE0 => "Short Refuse",
        0xA0 => "Short Refuse Continue",
        _ => return None,
    };
    // Parameters are not used in the ATN: the p-bit must be clear.
    if b[0] & 0x04 != 0 {
        return None;
    }
    let mut session = json!({ "spdu_id": id, "spdu_type": name });
    if id == 0xE0 {
        let special = b[0] & 0x03;
        session["refusal"] = json!(if special & 1 != 0 {
            "persistent"
        } else {
            "transient"
        });
        session["transport_connection"] = json!(if special & 2 != 0 {
            "release"
        } else {
            "retain"
        });
    }
    let mut out = json!({ "session": session });
    let Some(&ppdu) = b.get(1) else {
        return Some(out);
    };
    // X.226 Amd 1 PCI: the low two bits give the encoding, 2 = unaligned PER.
    if ppdu & 0x03 != 2 {
        return None;
    }
    if b.len() > 2 {
        match parse_acse(&b[2..], air) {
            Some(Value::Object(m)) => {
                for (k, v) in m {
                    out[k] = v;
                }
            }
            _ => out["acse_undecoded_len"] = json!(b.len() - 2),
        }
    }
    Some(out)
}

/// X.226 Fully-encoded-data (null session and presentation encoding).
fn parse_fully_encoded_data(b: &[u8], air: Option<bool>) -> Option<Value> {
    let mut store = Vec::new();
    let mut p = Per::new(b, &mut store);
    // SEQUENCE SIZE (1, ..., 2..MAX) OF PDV-list: one list unless extended.
    let count = if p.bit()? == 0 { 1 } else { p.length()? };
    if count != 1 {
        return None;
    }
    // PDV-list: transfer-syntax-name OPTIONAL (not used in the ATN).
    if p.bit()? != 0 {
        return None;
    }
    // Presentation-context-identifier INTEGER (1..127, ...).
    if p.bit()? != 0 {
        return None;
    }
    let pci = p.constrained(1, 127)?;
    // presentation-data-values CHOICE: only `arbitrary` (index 2) is used.
    if p.uint(2)? != 2 {
        return None;
    }
    let nbits = p.length()?;
    let data = p.remaining_bytes(nbits)?;
    if !complete(&p, b.len()) {
        return None;
    }
    match pci {
        1 => {
            let mut v = parse_acse(&data, air)?;
            v["presentation_context"] = json!(1);
            Some(v)
        }
        3 => {
            let mut v = json!({ "presentation_context": 3 });
            match application(&data, air, None, None) {
                Some(app) => v["app"] = app,
                None => v["app_undecoded_len"] = json!(data.len()),
            }
            Some(v)
        }
        _ => None,
    }
}

/// True when the reader used the whole buffer, bar the final octet's padding.
fn complete(p: &Per, len: usize) -> bool {
    p.pos.div_ceil(8) == len
}

/// ACSE-apdu (ACSE-1, ULCS profile) and the application PDU in its
/// user-information.
fn parse_acse(b: &[u8], air: Option<bool>) -> Option<Value> {
    let mut store = Vec::new();
    let mut p = Per::new(b, &mut store);
    // Extensible CHOICE of five root alternatives.
    if p.bit()? != 0 {
        return None;
    }
    let kind = match p.uint(3)? {
        0 => "aarq",
        1 => "aare",
        2 => "rlrq",
        3 => "rlre",
        4 => "abrt",
        _ => return None,
    };
    let mut acse = json!({ "pdu": kind });
    // Each APDU is a SEQUENCE with an extension marker pair: one extension
    // bit, then a presence bit per root OPTIONAL/DEFAULT component, in order.
    let _extended = p.bit()?;
    let mut ae_qualifier = None;
    let user_info = match kind {
        "aarq" => {
            let present = presence(&mut p, 15)?;
            if present[0] {
                bit_string(&mut p)?; // protocol-version
            }
            acse["application_context_name"] = json!(oid(&mut p)?);
            if present[1] {
                acse["called_ap_title"] = ap_title(&mut p)?;
            }
            if present[2] {
                acse["called_ae_qualifier"] = json!(ae_qualifier_value(&mut p)?);
            }
            if present[3] {
                integer(&mut p)?;
            }
            if present[4] {
                integer(&mut p)?;
            }
            if present[5] {
                acse["calling_ap_title"] = ap_title(&mut p)?;
            }
            if present[6] {
                let q = ae_qualifier_value(&mut p)?;
                acse["calling_ae_qualifier"] = json!(q);
                ae_qualifier = Some(q);
            }
            if present[7] {
                integer(&mut p)?;
            }
            if present[8] {
                integer(&mut p)?;
            }
            if present[9] {
                bit_string(&mut p)?; // sender-acse-requirements
            }
            if present[10] {
                oid(&mut p)?; // mechanism-name
            }
            // calling-authentication-value and application-context-name-list
            // are not used in the ATN (Doc 9705 ed 1/2).
            if present[11] || present[12] {
                return None;
            }
            if present[13] {
                octets(&mut p)?; // implementation-information
            }
            present[14]
        }
        "aare" => {
            let present = presence(&mut p, 11)?;
            if present[0] {
                bit_string(&mut p)?;
            }
            acse["application_context_name"] = json!(oid(&mut p)?);
            // Associate-result INTEGER (0..2, ...).
            if p.bit()? != 0 {
                return None;
            }
            let result = p.constrained(0, 2)?;
            acse["result"] = json!(result);
            acse["result_text"] = json!(match result {
                0 => "accept",
                1 => "reject (permanent)",
                _ => "reject (transient)",
            });
            // Associate-source-diagnostic CHOICE { acse-service-user
            // INTEGER (0..14, ...), acse-service-provider INTEGER (0..2, ...) }.
            let provider = p.bit()? == 1;
            if p.bit()? != 0 {
                return None;
            }
            let diag = p.constrained(0, if provider { 2 } else { 14 })?;
            acse["source_diagnostic"] = json!({
                "source": if provider { "acse-service-provider" } else { "acse-service-user" },
                "value": diag,
                "text": source_diagnostic(provider, diag),
            });
            if present[1] {
                acse["responding_ap_title"] = ap_title(&mut p)?;
            }
            if present[2] {
                acse["responding_ae_qualifier"] = json!(ae_qualifier_value(&mut p)?);
            }
            if present[3] {
                integer(&mut p)?;
            }
            if present[4] {
                integer(&mut p)?;
            }
            if present[5] {
                bit_string(&mut p)?;
            }
            if present[6] {
                oid(&mut p)?;
            }
            if present[7] || present[8] {
                return None;
            }
            if present[9] {
                octets(&mut p)?;
            }
            present[10]
        }
        "rlrq" | "rlre" => {
            let present = presence(&mut p, 2)?;
            if present[0] {
                // Release-request/response-reason (0 | 1 | 30, ...): five
                // bits per the ULCS encoding guidance (2.5.10).
                if p.bit()? != 0 {
                    return None;
                }
                let r = p.uint(5)?;
                acse["reason"] = json!(r);
                let text = match (kind, r) {
                    (_, 0) => Some("normal"),
                    ("rlrq", 1) => Some("urgent"),
                    ("rlre", 1) => Some("not-finished"),
                    (_, 30) => Some("user-defined"),
                    _ => None,
                };
                if let Some(t) = text {
                    acse["reason_text"] = json!(t);
                }
            }
            present[1]
        }
        _ => {
            // ABRT: abort-diagnostic OPTIONAL, user-information OPTIONAL.
            let present = presence(&mut p, 2)?;
            // ABRT-source INTEGER (0..1, ...).
            if p.bit()? != 0 {
                return None;
            }
            acse["abort_source"] = json!(if p.bit()? == 0 {
                "acse-service-user"
            } else {
                "acse-service-provider"
            });
            if present[0] {
                // ABRT-diagnostic ENUMERATED (1..6, ...).
                if p.bit()? != 0 {
                    return None;
                }
                const D: [&str; 6] = [
                    "no-reason-given",
                    "protocol-error",
                    "authentication-mechanism-name-not-recognized",
                    "authentication-mechanism-name-required",
                    "authentication-failure",
                    "authentication-required",
                ];
                let d = p.uint(3)? as usize;
                acse["abort_diagnostic"] = json!(*D.get(d)?);
            }
            present[1]
        }
    };
    let payload = if user_info {
        Some(external(&mut p)?)
    } else {
        None
    };
    if !complete(&p, b.len()) {
        return None;
    }
    let mut out = json!({ "acse": acse });
    if let Some(data) = payload {
        match application(&data, air, ae_qualifier, Some(kind)) {
            Some(app) => out["app"] = app,
            None => out["app_undecoded_len"] = json!(data.len()),
        }
    }
    Some(out)
}

/// The application PDU in an `arbitrary` BIT STRING: CPDLC, then CM.
fn application(
    data: &[u8],
    air: Option<bool>,
    ae_qualifier: Option<i64>,
    acse: Option<&str>,
) -> Option<Value> {
    let wants = |app: i64| ae_qualifier.is_none_or(|q| q == app);
    let directions: &[bool] = match air {
        Some(true) => &[true],
        Some(false) => &[false],
        None => &[true, false],
    };
    for &downlink in directions {
        if wants(APP_CPDLC) {
            if let Some(v) = parse_pdus(data, downlink) {
                let abort = v["pdu"].as_str().is_some_and(|k| k.starts_with("abort"));
                // Aborts appear in ABRT APDUs only; elsewhere the bits are
                // more likely another application (dumpvdl2 does the same).
                if !abort || acse.is_none_or(|k| k == "abrt") {
                    return Some(v);
                }
            }
        }
        if wants(APP_CM) {
            let cm = if downlink {
                parse_cm_logon(data)
            } else {
                parse_cm_ground(data)
            };
            if cm.is_some() {
                return cm;
            }
        }
    }
    if ae_qualifier == Some(APP_ADS) {
        return Some(json!({
            "application": "ADS-C",
            "version": "ATN-B1",
            "note": "ADS-C v2 PDU, not decoded",
            "len": data.len(),
        }));
    }
    None
}

/// `n` presence bits of a SEQUENCE preamble.
fn presence(p: &mut Per, n: usize) -> Option<Vec<bool>> {
    (0..n).map(|_| p.bit().map(|b| b == 1)).collect()
}

/// Unconstrained BIT STRING: a length in bits, then the bits.
fn bit_string(p: &mut Per) -> Option<Vec<u8>> {
    let n = p.length()?;
    p.remaining_bytes(n)
}

/// Unconstrained OCTET STRING.
fn octets(p: &mut Per) -> Option<Vec<u8>> {
    let n = p.length()?;
    p.remaining_bytes(n * 8)
}

/// Unconstrained INTEGER: a length in octets, then two's complement.
fn integer(p: &mut Per) -> Option<i64> {
    let bytes = octets(p)?;
    if bytes.is_empty() || bytes.len() > 8 {
        return None;
    }
    let mut v: i64 = if bytes[0] & 0x80 != 0 { -1 } else { 0 };
    for b in bytes {
        v = (v << 8) | b as i64;
    }
    Some(v)
}

/// OBJECT IDENTIFIER: a length in octets, then the BER contents, as arcs.
fn oid(p: &mut Per) -> Option<Vec<u64>> {
    let bytes = octets(p)?;
    let mut arcs = Vec::new();
    let mut v: u64 = 0;
    for (i, b) in bytes.iter().enumerate() {
        v = v.checked_mul(128)? | (b & 0x7F) as u64;
        if b & 0x80 == 0 {
            if arcs.is_empty() {
                let first = (v / 40).min(2);
                arcs.push(first);
                arcs.push(v - first * 40);
            } else {
                arcs.push(v);
            }
            v = 0;
        } else if i + 1 == bytes.len() {
            return None;
        }
    }
    Some(arcs)
}

/// AP-title CHOICE (extensible): only the OBJECT IDENTIFIER form is used.
fn ap_title(p: &mut Per) -> Option<Value> {
    if p.bit()? != 0 || p.bit()? != 0 {
        return None;
    }
    Some(json!(oid(p)?))
}

/// AE-qualifier CHOICE (extensible): only the INTEGER form is used.
fn ae_qualifier_value(p: &mut Per) -> Option<i64> {
    if p.bit()? != 0 || p.bit()? != 0 {
        return None;
    }
    integer(p)
}

/// Association-information: one EXTERNAL whose encoding is `arbitrary`.
fn external(p: &mut Per) -> Option<Vec<u8>> {
    // SEQUENCE SIZE (1, ..., 0 | 2..MAX) OF EXTERNALt.
    let count = if p.bit()? == 0 { 1 } else { p.length()? };
    if count != 1 {
        return None;
    }
    // EXTERNAL: direct-reference, indirect-reference, data-value-descriptor
    // OPTIONAL, then the encoding CHOICE.
    let present = presence(p, 3)?;
    if present[0] {
        oid(p)?;
    }
    if present[1] {
        integer(p)?;
    }
    if present[2] {
        octets(p)?;
    }
    match p.uint(2)? {
        2 => bit_string(p),
        _ => None,
    }
}

fn source_diagnostic(provider: bool, v: i64) -> &'static str {
    if provider {
        return match v {
            0 => "null",
            1 => "no-reason-given",
            _ => "no-common-acse-version",
        };
    }
    match v {
        0 => "null",
        1 => "no-reason-given",
        2 => "application-context-name-not-supported",
        3 => "calling-AP-title-not-recognized",
        4 => "calling-AP-invocation-identifier-not-recognized",
        5 => "calling-AE-qualifier-not-recognized",
        6 => "calling-AE-invocation-identifier-not-recognized",
        7 => "called-AP-title-not-recognized",
        8 => "called-AP-invocation-identifier-not-recognized",
        9 => "called-AE-qualifier-not-recognized",
        10 => "called-AE-invocation-identifier-not-recognized",
        11 => "authentication-mechanism-name-not-recognized",
        12 => "authentication-mechanism-name-required",
        13 => "authentication-failure",
        _ => "authentication-required",
    }
}

/// Unaligned-PER bit writer for building test vectors.
#[cfg(test)]
pub(crate) struct Bits(pub Vec<u8>);

#[cfg(test)]
impl Bits {
    pub fn new() -> Self {
        Bits(Vec::new())
    }
    pub fn push(&mut self, v: u64, n: usize) -> &mut Self {
        for k in (0..n).rev() {
            self.0.push(((v >> k) & 1) as u8);
        }
        self
    }
    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        for &x in b {
            self.push(x as u64, 8);
        }
        self
    }
    /// A length determinant then the bits of `data` (`nbits`).
    pub fn bit_string(&mut self, data: &[u8], nbits: usize) -> &mut Self {
        if nbits < 128 {
            self.push(0, 1).push(nbits as u64, 7);
        } else {
            self.push(0b10, 2).push(nbits as u64, 14);
        }
        for i in 0..nbits {
            self.0.push((data[i / 8] >> (7 - i % 8)) & 1);
        }
        self
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn octets(&self) -> Vec<u8> {
        self.0
            .chunks(8)
            .map(|c| {
                c.iter()
                    .enumerate()
                    .fold(0u8, |v, (i, &b)| v | (b << (7 - i)))
            })
            .collect()
    }
}

/// Wrap an application PDU of `nbits` bits as Fully-encoded-data in
/// presentation context 3 (the null session/presentation encoding).
#[cfg(test)]
pub(crate) fn fully_encoded(apdu: &[u8], nbits: usize) -> Vec<u8> {
    let mut b = Bits::new();
    b.push(0, 1) // one PDV-list
        .push(0, 1) // no transfer-syntax-name
        .push(0, 1) // context id not extended
        .push(3 - 1, 7) // user-ase-apdu
        .push(2, 2) // arbitrary
        .bit_string(apdu, nbits);
    b.octets()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CM logon request as `parse_cm_logon` reads it: flight id GAF159 and
    /// the long TSAP, other optionals absent.
    fn cm_logon_request() -> (Vec<u8>, usize) {
        let mut b = Bits::new();
        b.push(0, 1).push(0, 2); // CMAircraftMessage: cmLogonRequest
        b.push(0, 6); // six absent optionals
        b.push(4, 3); // IA5 SIZE(2..8): 6 characters
        for c in b"GAF159" {
            b.push(*c as u64, 7);
        }
        b.bytes(&[0x41, 0x47, 0x41, 0x46, 0x00]); // rDP
        b.push(1, 1).bytes(&[0x3F, 0x44, 0x7A]); // aRS
        b.push(1, 1)
            .bytes(&[0, 0, 0x41, 0x43, 0x52, 0x30, 0x30, 0x31, 1, 1, 1]);
        let n = b.len();
        (b.octets(), n)
    }

    #[test]
    fn short_connect_carries_aarq_with_cm_logon() {
        let (cm, cm_bits) = cm_logon_request();
        let mut b = Bits::new();
        b.push(0, 1).push(0, 3); // ACSE-apdu: aarq
        b.push(0, 1); // no extension additions
        // presence: calling-AP-title, calling-AE-qualifier, user-information
        b.push(0b000001100000001, 15);
        // application-context-name 1.3.27.3.1
        b.push(0, 1).push(4, 7).bytes(&[0x2B, 27, 3, 1]);
        // calling-AP-title form2: 1.3.27.1.4146298.0
        let arcs = oid_bytes(&[1, 3, 27, 1, 4146298, 0]);
        b.push(0, 1)
            .push(0, 1)
            .push(0, 1)
            .push(arcs.len() as u64, 7)
            .bytes(&arcs);
        // calling-AE-qualifier form2: INTEGER 1 (CM)
        b.push(0, 1).push(0, 1).push(0, 1).push(1, 7).bytes(&[1]);
        // user-information: one EXTERNAL, no references, arbitrary
        b.push(0, 1).push(0, 3).push(2, 2).bit_string(&cm, cm_bits);
        let acse = b.octets();

        let mut frame = vec![0xE8, 0x02];
        frame.extend(&acse);
        let v = parse(&frame, Some(true)).unwrap();
        assert_eq!(v["session"]["spdu_type"], "Short Connect");
        assert_eq!(v["acse"]["pdu"], "aarq");
        assert_eq!(
            v["acse"]["application_context_name"],
            json!([1, 3, 27, 3, 1])
        );
        assert_eq!(
            v["acse"]["calling_ap_title"],
            json!([1, 3, 27, 1, 4146298, 0])
        );
        assert_eq!(v["acse"]["calling_ae_qualifier"], 1);
        assert_eq!(v["app"]["application"], "CM");
        assert_eq!(v["app"]["pdu"], "logon-request");
        assert_eq!(v["app"]["flight_id"], "GAF159");
    }

    fn oid_bytes(arcs: &[u64]) -> Vec<u8> {
        let mut out = vec![(arcs[0] * 40 + arcs[1]) as u8];
        for &a in &arcs[2..] {
            let mut tmp = vec![(a & 0x7F) as u8];
            let mut v = a >> 7;
            while v > 0 {
                tmp.push(((v & 0x7F) as u8) | 0x80);
                v >>= 7;
            }
            tmp.reverse();
            out.extend(tmp);
        }
        out
    }

    #[test]
    fn short_refuse_with_aare_reject() {
        let mut b = Bits::new();
        b.push(0, 1).push(1, 3).push(0, 1).push(0, 11); // aare, nothing optional
        b.push(0, 1).push(4, 7).bytes(&[0x2B, 27, 3, 1]);
        b.push(0, 1).push(1, 2); // result: rejected-permanent
        b.push(0, 1).push(0, 1).push(1, 4); // acse-service-user: no-reason-given
        let mut frame = vec![0xE0 | 0x02, 0x02];
        frame.extend(b.octets());
        let v = parse(&frame, Some(false)).unwrap();
        assert_eq!(v["session"]["spdu_type"], "Short Refuse");
        assert_eq!(v["session"]["refusal"], "transient");
        assert_eq!(v["session"]["transport_connection"], "release");
        assert_eq!(v["acse"]["result_text"], "reject (permanent)");
        assert_eq!(v["acse"]["source_diagnostic"]["text"], "no-reason-given");
        assert!(v.get("app").is_none());
    }

    #[test]
    fn fully_encoded_data_carries_cpdlc() {
        let apdu = crate::atn_cpdlc::build_downlink_wilco_for_test();
        let fed = fully_encoded(&apdu, apdu.len() * 8);
        let v = parse(&fed, Some(true)).unwrap();
        assert_eq!(v["presentation_context"], 3);
        assert_eq!(v["app"]["application"], "CPDLC");
        assert_eq!(v["app"]["pdu"], "send");
        assert_eq!(v["app"]["message"]["elements"][0]["element"], "dM0NULL");
    }

    #[test]
    fn bare_abrt_carries_cpdlc_user_abort() {
        // ProtectedAircraftPDUs abortUser, reason 0.
        let mut app = Bits::new();
        app.push(0, 1).push(0, 2).push(0, 1).push(0, 4);
        let n = app.len();
        let mut b = Bits::new();
        b.push(0, 1).push(4, 3).push(0, 1).push(0b11, 2); // abrt, diag + user-info
        b.push(0, 1).push(0, 1); // abort-source: user
        b.push(0, 1).push(0, 3); // no-reason-given
        b.push(0, 1)
            .push(0, 3)
            .push(2, 2)
            .bit_string(&app.octets(), n);
        let v = parse(&b.octets(), Some(true)).unwrap();
        assert_eq!(v["acse"]["pdu"], "abrt");
        assert_eq!(v["acse"]["abort_source"], "acse-service-user");
        assert_eq!(v["acse"]["abort_diagnostic"], "no-reason-given");
        assert_eq!(v["app"]["pdu"], "abort-user");
    }

    #[test]
    fn spdu_with_parameters_is_rejected() {
        assert!(parse(&[0xEC, 0x02, 0x00], None).is_none());
    }
}
