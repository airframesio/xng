//! Shared ADS-C fixtures (real messages: registrations and binary reports
//! only). acars-decoder-typescript (`lib/plugins/testdata`) and
//! microservice-event-digger (`pkg/adsc/testdata`) test the same file; their
//! decoders are ports of `adsc.rs`, so change them together.

use serde_json::Value;
use xng_acars::{decode, AcarsApp};

fn fixtures() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/adsc-fixtures.json")).unwrap()
}

/// Compare JSON with a small tolerance for numbers (f64 vs JS doubles).
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() < 1e-9
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(v, w)| same(v, w))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

#[test]
fn adsc_matches_shared_fixtures() {
    let mut failures = Vec::new();
    for f in fixtures() {
        let text = f["text"].as_str().unwrap();
        let expected = &f["expected"];
        // The direction comes from the ACARS block; the fixture records it.
        let downlink = expected["downlink"].as_bool().unwrap();
        let app = decode(f["label"].as_str().unwrap(), text, downlink).app;
        let Some(AcarsApp::Adsc { envelope, message }) = &app else {
            failures.push(format!("{text}: not decoded as ADS-C"));
            continue;
        };
        let got = serde_json::json!({
            "downlink": downlink,
            "crc_ok": envelope.crc_ok,
            "err": message.err,
            "tags": serde_json::to_value(&message.tags).unwrap(),
        });
        if !same(&got, expected) {
            failures.push(format!("{text}:\n  expected {expected}\n  got      {got}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} fixture(s) differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
