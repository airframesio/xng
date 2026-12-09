//! ATN upper layers (ULCS, ICAO Doc 9705 SV IV / Doc 9880 Part IV) between
//! COTP and the ATN-B1 applications.
//!
//! The layering is the one in ICAO Doc 9880 Part IV and ISO 8327-1/8823-1
//! Amd 1 (short-form session and presentation):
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
//!   the application PDU. An AARQ's calling AE-qualifier names the
//!   application (22 CPDLC, 1 CM, 0 ADS-C); otherwise each is tried in turn,
//!   in the direction the frame was sent: CPDLC (Protected*PDUs, then the
//!   ATC message inside start/send), CM, then ADS-C v2 (ADS*PDUs, then the
//!   ADS message inside reports, acknowledgements and contract requests).
//!   CPDLC aborts are only accepted in an ABRT.
//!
//! Every structure is decoded with the table-driven unaligned PER decoder
//! ([`crate::asn1per`]), and must use the whole buffer (up to seven padding
//! bits), which is what keeps one application's PDU from being read as
//! another's. The decoded trees are kept (`acse_asn1`, `app_asn1`); `acse`
//! and `app` are summaries made from them (CPDLC message text through
//! [`crate::cpdlc_text`]).

use serde_json::{json, Value};

use crate::asn1per::{choice, decode_complete, value_bytes};
use crate::cpdlc_text;

/// ICAO application types (AE-qualifier form 2).
const APP_ADS: i64 = 0;
const APP_CM: i64 = 1;
const APP_CPDLC: i64 = 22;

/// Keys [`parse`] may set on a COTP node.
pub const KEYS: &[&str] = &[
    "session",
    "acse",
    "acse_asn1",
    "presentation_context",
    "app",
    "app_asn1",
    "app_undecoded_len",
    "app_undecoded",
    "acse_undecoded_len",
];

/// Decode COTP user data through session, presentation and ACSE.
///
/// `air` is true when the aircraft sent the frame, false when a ground
/// station did, and `None` when unknown (both directions are tried).
/// Returns an object holding any of `session`, `acse`/`acse_asn1`,
/// `presentation_context` and `app`/`app_asn1`, or `None` when the data is
/// none of these.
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
            _ => {
                out["acse_undecoded_len"] = json!(b.len() - 2);
                out["app_undecoded"] = json!(hex(&b[2..]));
            }
        }
    }
    Some(out)
}

/// X.226 Fully-encoded-data (null session and presentation encoding).
fn parse_fully_encoded_data(b: &[u8], air: Option<bool>) -> Option<Value> {
    let fed = decode_complete("Fully-encoded-data", b)?;
    let pdv = &fed[0];
    let (alt, bits) = choice(&pdv["presentation-data-values"])?;
    if alt != "arbitrary" {
        return None;
    }
    let data = value_bytes(bits)?;
    match pdv["presentation-context-identifier"].as_i64()? {
        1 => {
            let mut v = parse_acse(&data, air)?;
            v["presentation_context"] = json!(1);
            Some(v)
        }
        3 => {
            // An application PDU that does not decode leaves the data to the
            // bare ACSE-apdu attempt, then to the caller as undecoded.
            let mut v = json!({ "presentation_context": 3 });
            put_app(&mut v, &data, air, None, None);
            v.get("app").is_some().then_some(v)
        }
        _ => None,
    }
}

/// ACSE-apdu (ACSE-1, ULCS profile) and the application PDU in its
/// user-information.
fn parse_acse(b: &[u8], air: Option<bool>) -> Option<Value> {
    let tree = decode_complete("ACSE-apdu", b)?;
    let (kind, apdu) = choice(&tree)?;
    let mut out = json!({ "acse": acse_summary(kind, apdu), "acse_asn1": tree.clone() });
    let ae_qualifier = (kind == "aarq")
        .then(|| {
            apdu.get("calling-AE-qualifier")?
                .get("ae-qualifier-form2")?
                .as_i64()
        })
        .flatten();
    let Some(info) = apdu.get("user-information") else {
        return Some(out);
    };
    let Some(("arbitrary", bits)) = choice(&info[0]["encoding"]) else {
        return Some(out);
    };
    if let Some(data) = value_bytes(bits) {
        put_app(&mut out, &data, air, ae_qualifier, Some(kind));
    }
    Some(out)
}

/// Decode an application PDU into `out`: `app_asn1` and `app` when it is
/// one, else the undecoded octets.
fn put_app(
    out: &mut Value,
    data: &[u8],
    air: Option<bool>,
    ae_qualifier: Option<i64>,
    acse: Option<&str>,
) {
    let directions: &[bool] = match air {
        Some(true) => &[true],
        Some(false) => &[false],
        None => &[true, false],
    };
    for &downlink in directions {
        if let Some((key, ty, value)) = application(data, downlink, ae_qualifier, acse) {
            out["app"] = summary(key, &ty, value.as_ref(), data, downlink);
            out["app_asn1"] = json!({ "key": key, "type": ty, "value": value });
            return;
        }
    }
    out["app_undecoded_len"] = json!(data.len());
    out["app_undecoded"] = json!(hex(data));
}

/// The application PDU in an `arbitrary` BIT STRING, as (feed key, decoded
/// type, value). The value is `None` for a CPDLC start/send without a
/// message.
fn application(
    data: &[u8],
    downlink: bool,
    ae_qualifier: Option<i64>,
    acse: Option<&str>,
) -> Option<(&'static str, String, Option<Value>)> {
    let wants = |app: i64| ae_qualifier.is_none_or(|q| q == app);
    if wants(APP_CPDLC) {
        if let Some((ty, v)) = cpdlc(data, downlink, acse) {
            return Some(("cpdlc", ty, v));
        }
    }
    if wants(APP_CM) {
        let ty = if downlink {
            "CMAircraftMessage"
        } else {
            "CMGroundMessage"
        };
        if let Some(v) = decode_complete(ty, data) {
            return Some(("context_mgmt", ty.into(), Some(v)));
        }
    }
    if wants(APP_ADS) {
        if let Some((ty, v)) = adsc(data, downlink) {
            return Some(("adsc_v2", ty, Some(v)));
        }
    }
    None
}

/// CPDLC (ProtectedAircraftPDUs / ProtectedGroundPDUs, Doc 9880 Part I).
fn cpdlc(data: &[u8], downlink: bool, acse: Option<&str>) -> Option<(String, Option<Value>)> {
    let (outer, inner) = if downlink {
        ("ProtectedAircraftPDUs", "ATCDownlinkMessage")
    } else {
        ("ProtectedGroundPDUs", "ATCUplinkMessage")
    };
    let pdus = decode_complete(outer, data)?;
    let (alt, v) = choice(&pdus)?;
    let msg = match (alt, downlink) {
        ("startdown", true) => &v["startDownlinkMessage"],
        ("send", _) | ("startup", false) => v,
        ("abortUser" | "abortProvider", _) => {
            // Aborts appear in ABRT APDUs only; elsewhere the bits are more
            // likely another application (a CM contact response, say).
            return acse
                .is_none_or(|k| k == "abrt")
                .then(|| (outer.to_string(), Some(pdus.clone())));
        }
        _ => return None,
    };
    match msg.get("protectedMessage") {
        None => Some((inner.into(), None)),
        Some(bits) => {
            let m = decode_complete(inner, &value_bytes(bits)?)?;
            Some((inner.into(), Some(m)))
        }
    }
}

/// ADS-C v2 (ADSAircraftPDUs / ADSGroundPDUs, Doc 9880 Part I). Reports,
/// acknowledgements and contract requests carry the ADS message as a BIT
/// STRING, decoded in a second pass; the other PDUs are returned whole.
fn adsc(data: &[u8], downlink: bool) -> Option<(String, Value)> {
    let outer = if downlink {
        "ADSAircraftPDUs"
    } else {
        "ADSGroundPDUs"
    };
    let pdus = decode_complete(outer, data)?;
    let pdu = if downlink {
        &pdus["adsAircraftPdu"]
    } else {
        &pdus["adsGroundPdu"]
    };
    let (alt, v) = choice(pdu)?;
    let (inner, msg) = match alt {
        "aDS-report-PDU" => ("ADSReport", &v["ic-report"]["aDSMessage"]),
        "aDS-accepted-PDU" => ("ADSAccept", &v["ic-report"]["aDSMessage"]),
        "aDS-rejected-PDU" => ("ADSReject", &v["ic-reject"]["aDSMessage"]),
        "aDS-ncn-PDU" => ("ADSNonCompliance", &v["ic-ncn"]["aDSMessage"]),
        "aDS-positive-acknowledgement-PDU" => (
            "ADSPositiveAcknowledgement",
            &v["ic-positive-ack"]["aDSPositiveAck"],
        ),
        "aDS-contract-PDU" => (
            "ADSRequestContract",
            &v["ic-contract-request"]["aDSMessage"],
        ),
        "aDS-cancel-positive-acknowledgement-PDU"
        | "aDS-cancel-negative-acknowledgement-PDU"
        | "aDS-cancel-all-contracts-PDU"
        | "aDS-cancel-contract-PDU"
        | "aDS-provider-abort-PDU"
        | "aDS-user-abort-PDU" => return Some((outer.into(), pdus.clone())),
        _ => return None,
    };
    let m = decode_complete(inner, &value_bytes(msg)?)?;
    Some((inner.into(), m))
}

/// A short summary of the application PDU (`app`). CPDLC and CM use the
/// field decoders in [`crate::atn_cpdlc`]; ADS-C is read from the tree.
fn summary(key: &str, ty: &str, value: Option<&Value>, data: &[u8], downlink: bool) -> Value {
    match key {
        "cpdlc" => cpdlc_summary(ty, value, data, downlink),
        "context_mgmt" => value
            .map(cm_summary)
            .unwrap_or_else(|| json!({ "application": "CM", "type": ty })),
        "adsc_v2" => value
            .map(|v| adsc_summary(ty, v))
            .unwrap_or_else(|| json!({ "application": key, "type": ty })),
        _ => json!({ "application": key, "type": ty }),
    }
}

/// CPDLC: the PDU (start, send, forward, aborts), the abort reasons and
/// the ATC message with its elements' text.
fn cpdlc_summary(ty: &str, value: Option<&Value>, data: &[u8], downlink: bool) -> Value {
    let mut out = json!({
        "application": "CPDLC",
        "version": "ATN-B1",
        "direction": if downlink { "downlink" } else { "uplink" },
    });
    let outer = if downlink {
        "ProtectedAircraftPDUs"
    } else {
        "ProtectedGroundPDUs"
    };
    let pdus = decode_complete(outer, data);
    let Some((alt, v)) = pdus.as_ref().and_then(choice) else {
        out["type"] = json!(ty);
        return out;
    };
    out["pdu"] = json!(match alt {
        "abortUser" => "abort-user",
        "abortProvider" => "abort-provider",
        "forwardresponse" => "forward-response",
        other => other,
    });
    match alt {
        "abortUser" | "abortProvider" | "forwardresponse" => {
            out["reason"] = v.clone();
        }
        "startdown" => {
            out["mode"] = v.get("mode").cloned().unwrap_or(json!("cpdlc"));
        }
        "forward" => {
            let h = &v["forwardHeader"];
            let mut fwd = json!({
                "aircraft_id": h["aircraftID"],
                "aircraft_address": h["aircraftAddress"]["hex"],
            });
            if let Some(ts) = cpdlc_text::timestamp(&h["dateTime"]) {
                fwd["timestamp"] = json!(ts);
            }
            if let Some((dir, bits)) = choice(&v["forwardMessage"]) {
                let carried_down = dir == "downElementIDs";
                fwd["carried_direction"] = json!(if carried_down { "downlink" } else { "uplink" });
                let inner = if carried_down {
                    "ATCDownlinkMessageData"
                } else {
                    "ATCUplinkMessageData"
                };
                if let Some(d) = value_bytes(bits).and_then(|b| decode_complete(inner, &b)) {
                    if let Value::Object(m) = cpdlc_text::message_data(&d, carried_down) {
                        fwd.as_object_mut().map(|o| o.extend(m));
                    }
                }
            }
            out["forward"] = fwd;
        }
        _ => {}
    }
    if let Some(m) = value.filter(|_| matches!(ty, "ATCUplinkMessage" | "ATCDownlinkMessage")) {
        out["message"] = cpdlc_text::message(m, downlink);
    }
    out
}

/// Context management: logons (flight, airports, the applications offered
/// with their versions), logon responses, updates, contact and forward
/// requests and responses, aborts.
fn cm_summary(v: &Value) -> Value {
    let mut out = json!({ "application": "CM" });
    let Some((alt, body)) = choice(v) else {
        return out;
    };
    let pdu = match alt {
        "cmLogonRequest" => "logon-request",
        "cmLogonResponse" => "logon-response",
        "cmUpdate" => "update",
        "cmContactRequest" => "contact-request",
        "cmContactResponse" => "contact-response",
        "cmForwardRequest" => "forward-request",
        "cmForwardResponse" => "forward-response",
        "cmAbortReason" => "abort",
        other => other,
    };
    out["pdu"] = json!(pdu);
    let apps = |k: &str| {
        body.get(k).and_then(Value::as_array).map(|a| {
            a.iter()
                .map(|x| json!({ "ae_qualifier": x["aeQualifier"], "version": x["apVersion"] }))
                .collect::<Vec<_>>()
        })
    };
    match alt {
        "cmLogonRequest" | "cmForwardRequest" => {
            for (from, to) in [
                ("aircraftFlightIdentification", "flight_id"),
                ("facilityDesignation", "facility_designation"),
                ("airportDeparture", "airport_departure"),
                ("airportDestination", "airport_destination"),
            ] {
                if let Some(x) = body.get(from) {
                    out[to] = x.clone();
                }
            }
            if let Some(etd) = body.get("dateTimeDepartureETD") {
                let (d, t) = (&etd["date"], &etd["time"]);
                if let (Some(y), Some(mo), Some(dd), Some(h), Some(mi)) = (
                    d["year"].as_i64(),
                    d["month"].as_i64(),
                    d["day"].as_i64(),
                    t["hours"].as_i64(),
                    t["minutes"].as_i64(),
                ) {
                    out["etd"] = json!(format!("{y:04}-{mo:02}-{dd:02}T{h:02}:{mi:02}Z"));
                }
            }
            for (from, to) in [
                (
                    "groundInitiatedApplications",
                    "ground_initiated_applications",
                ),
                (
                    "airOnlyInitiatedApplications",
                    "air_only_initiated_applications",
                ),
            ] {
                if let Some(a) = apps(from) {
                    out[to] = json!(a);
                }
            }
        }
        "cmLogonResponse" | "cmUpdate" => {
            for (from, to) in [
                ("airInitiatedApplications", "air_initiated_applications"),
                (
                    "groundOnlyInitiatedApplications",
                    "ground_only_initiated_applications",
                ),
            ] {
                if let Some(a) = apps(from) {
                    out[to] = json!(a);
                }
            }
        }
        "cmContactRequest" => {
            out["facility_designation"] = body["facilityDesignation"].clone();
        }
        "cmContactResponse" | "cmForwardResponse" => out["response"] = body.clone(),
        "cmAbortReason" => out["reason"] = body.clone(),
        _ => {}
    }
    out
}

fn adsc_summary(ty: &str, v: &Value) -> Value {
    let mut out = json!({ "application": "ADS-C", "version": "ATN-B1", "type": ty });
    let report = match ty {
        "ADSReport" => {
            let (kind, r) = choice(v).unwrap_or(("", &Value::Null));
            out["pdu"] = json!(kind);
            if let Some(e) = r.get("event-type") {
                out["event"] = e.clone();
            }
            r.get("report").unwrap_or(r)
        }
        // An accepted contract carries the first report.
        "ADSAccept" => {
            let (kind, r) = choice(v).unwrap_or(("", &Value::Null));
            out["pdu"] = json!("Accept");
            out["contract"] = json!(kind);
            if let Some(e) = r.get("event-type") {
                out["event"] = e.clone();
            }
            r.get("report").unwrap_or(r)
        }
        "ADSReject" | "ADSNonCompliance" | "ADSPositiveAcknowledgement" | "ADSRequestContract" => {
            out["pdu"] = json!(ty.trim_start_matches("ADS"));
            if let Some((kind, _)) = choice(v) {
                out["contract"] = json!(kind);
            }
            return out;
        }
        _ => {
            let pdu = v.get("adsAircraftPdu").or_else(|| v.get("adsGroundPdu"));
            if let Some((kind, _)) = pdu.and_then(choice) {
                out["pdu"] = json!(kind);
            }
            return out;
        }
    };
    if let Some(n) = report.get("contract-number") {
        out["contract_number"] = n.clone();
    }
    if let Some(p) = report.get("position") {
        let deg = |c: &Value, neg: &str| -> Option<f64> {
            let d = c.get("degrees")?.as_f64()?
                + c.get("minutes")?.as_f64()? / 60.0
                + c.get("seconds")?.as_f64()? / 36000.0;
            Some(if c.get("direction")?.as_str()? == neg {
                -d
            } else {
                d
            })
        };
        if let (Some(lat), Some(lon)) = (deg(&p["latitude"], "south"), deg(&p["longitude"], "west"))
        {
            out["lat"] = json!((lat * 1e5).round() / 1e5);
            out["lon"] = json!((lon * 1e5).round() / 1e5);
        }
        // ADS-C v2 Level: units of 10 ft.
        if let Some(l) = p.get("level").and_then(Value::as_i64) {
            out["alt_ft"] = json!(l * 10);
        }
    }
    if let Some(t) = report.get("time") {
        out["time"] = t.clone();
    }
    // Vectors: tracks and headings in 0.05 degree, ground speed in 0.5 kt,
    // vertical rates in 10 ft/min.
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64);
    if let Some(g) = report.get("ground-vector") {
        if let Some(t) = num(g, "ground-track") {
            out["track_deg"] = json!((t * 0.05 * 100.0).round() / 100.0);
        }
        if let Some(gs) = num(g, "ground-speed") {
            out["ground_speed_kt"] = json!(gs * 0.5);
        }
        if let Some(vr) = num(g, "vertical-rate") {
            out["vertical_rate_fpm"] = json!(vr * 10.0);
        }
    }
    if let Some(a) = report.get("air-vector") {
        if let Some(h) = num(a, "heading") {
            out["heading_deg"] = json!((h * 0.05 * 100.0).round() / 100.0);
        }
    }
    out
}

/// Fields of the ACSE-apdu summary (`acse`).
fn acse_summary(kind: &str, a: &Value) -> Value {
    let mut s = json!({ "pdu": kind });
    let oid = |v: &Value| value_bytes(v).and_then(|b| oid_arcs(&b)).map(Value::from);
    let title = |v: &Value| {
        choice(v)
            .filter(|(k, _)| *k == "ap-title-form2")
            .and_then(|(_, o)| oid(o))
    };
    let qualifier = |v: &Value| v.get("ae-qualifier-form2").cloned();
    let mut set = |k: &str, v: Option<Value>| {
        if let Some(v) = v {
            s[k] = v;
        }
    };
    if let Some(v) = a.get("application-context-name") {
        set("application_context_name", oid(v));
    }
    for (src, dst, is_title) in [
        ("called-AP-title", "called_ap_title", true),
        ("called-AE-qualifier", "called_ae_qualifier", false),
        ("calling-AP-title", "calling_ap_title", true),
        ("calling-AE-qualifier", "calling_ae_qualifier", false),
        ("responding-AP-title", "responding_ap_title", true),
        ("responding-AE-qualifier", "responding_ae_qualifier", false),
    ] {
        if let Some(v) = a.get(src) {
            set(dst, if is_title { title(v) } else { qualifier(v) });
        }
    }
    if let Some(r) = a.get("result").and_then(Value::as_i64) {
        set("result", Some(json!(r)));
        set(
            "result_text",
            Some(json!(match r {
                0 => "accept",
                1 => "reject (permanent)",
                2 => "reject (transient)",
                _ => "unknown",
            })),
        );
    }
    if let Some((src, d)) = a.get("result-source-diagnostic").and_then(choice) {
        let provider = src == "acse-service-provider";
        let d = d.as_i64().unwrap_or(-1);
        set(
            "source_diagnostic",
            Some(json!({ "source": src, "value": d, "text": source_diagnostic(provider, d) })),
        );
    }
    if let Some(r) = a.get("reason").and_then(Value::as_i64) {
        set("reason", Some(json!(r)));
        let text = match (kind, r) {
            (_, 0) => Some("normal"),
            ("rlrq", 1) => Some("urgent"),
            ("rlre", 1) => Some("not-finished"),
            (_, 30) => Some("user-defined"),
            _ => None,
        };
        set("reason_text", text.map(Value::from));
    }
    if let Some(src) = a.get("abort-source").and_then(Value::as_i64) {
        set(
            "abort_source",
            Some(json!(if src == 0 {
                "acse-service-user"
            } else {
                "acse-service-provider"
            })),
        );
    }
    set("abort_diagnostic", a.get("abort-diagnostic").cloned());
    s
}

/// OBJECT IDENTIFIER contents (BER) as arcs.
fn oid_arcs(bytes: &[u8]) -> Option<Vec<u64>> {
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

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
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
