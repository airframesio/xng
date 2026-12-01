//! Shared FANS text fixtures (production D-ATIS, AFN and clearance messages
//! with callsigns, registrations and ICAO addresses replaced): every
//! Airframes parser (acars-decoder-typescript, xng, event digger) must
//! produce exactly the expected envelope and message.

use serde_json::{json, Value};
use xng_acars::{decode, fans_text, AcarsApp};

fn fixtures() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/fans-text-fixtures.json")).unwrap()
}

/// Compare JSON numerically, so 56 (JS) equals 56.0 (f64 in Rust). serde_json
/// without `float_roundtrip` can read the fixture's last digit one ulp off, so
/// allow that much.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_f64(), y.as_f64()) {
            (Some(x), Some(y)) => (x - y).abs() <= 1e-12 * x.abs().max(1.0),
            _ => false,
        },
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(v, w)| same(v, w))
        }
        _ => a == b,
    }
}

#[test]
fn parsers_match_shared_fixtures() {
    let mut failures = Vec::new();
    for (i, f) in fixtures().iter().enumerate() {
        let text = f["text"].as_str().unwrap();
        let env = fans_text::parse_envelope(text).expect("envelope");
        let mut got_env = serde_json::to_value(&env).unwrap();
        got_env.as_object_mut().unwrap().remove("prefix");
        if !same(&got_env, &f["envelope"]) {
            failures.push(format!(
                "{i} envelope:\n  expected {}\n  got      {got_env}",
                f["envelope"]
            ));
        }
        let (key, got) = if f.get("atis").is_some() {
            (
                "atis",
                serde_json::to_value(fans_text::parse_atis(&env.text)).unwrap(),
            )
        } else if f.get("afn").is_some() {
            (
                "afn",
                serde_json::to_value(fans_text::parse_afn(&env.text)).unwrap(),
            )
        } else {
            (
                "clearance",
                serde_json::to_value(fans_text::parse_clearance(&env.text)).unwrap(),
            )
        };
        if !same(&got, &f[key]) {
            failures.push(format!(
                "{i} {key}:\n  expected {}\n  got      {got}",
                f[key]
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} fixture(s) differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn decode_emits_fans_text_app() {
    for f in fixtures() {
        let label = f["label"].as_str().unwrap();
        let d = decode(label, f["text"].as_str().unwrap(), true);
        assert!(
            matches!(d.app, Some(AcarsApp::FansText(_))),
            "label {label}: {:?}",
            d.app
        );
        let v = serde_json::to_value(&d.app).unwrap();
        assert_eq!(v["app"], "fans_text");
        assert_eq!(v["gs_addr"], f["envelope"]["ground_address"]);
    }
}

#[test]
fn bare_oceanic_clearance_acknowledgement() {
    let d = decode(
        "B2",
        "/PIKCLYA.CLA 1359 261201 EGGX CLRNCE 045\rXXX9MC CLRD TO KBNA VIA RESNO\rNAT C\rRESNO 56N020W 57N030W 5630N040W 55N050W LOMSI\rFM RESNO/1506 MNTN F360 M084\rEND OF MESSAGE",
        true,
    );
    let v = serde_json::to_value(&d.app).unwrap();
    assert_eq!(v["app"], "fans_text");
    assert_eq!(v["gs_addr"], "PIKCLYA");
    assert!(v.get("imi").is_none());
    assert_eq!(v["clearance"]["message_type"], "CLA");
    assert_eq!(v["clearance"]["track"], "C");
    assert_eq!(v["clearance"]["mach"], "0.84");
    assert_eq!(
        v["clearance"]["route"],
        json!("RESNO 56N020W 57N030W 5630N040W 55N050W LOMSI")
    );
}

#[test]
fn b3_requests_are_not_fans_text() {
    let d = decode(
        "B3",
        "/CYWG.DC1/RCD 024\r\nXXX110-CYWG-GATE 12-CYOW\r\nATIS O\r\n-TYP/CRJ9912E",
        true,
    );
    assert!(!matches!(d.app, Some(AcarsApp::FansText(_))));
}
