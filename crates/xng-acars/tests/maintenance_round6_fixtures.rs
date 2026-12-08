//! Shared maintenance report fixtures, round 6 (hand-written, anonymized):
//! acars-decoder-typescript (`lib/utils/maintenance_reports.ts`), xng and
//! the event digger (engine reports and the Qantas APU usage report) must
//! read the same fields. `expect` is `null` for texts that are not reports.

use serde_json::Value;
use xng_acars::{decode, maintenance, AcarsApp};

fn fixtures() -> Vec<Value> {
    let doc: Value =
        serde_json::from_str(include_str!("fixtures/maintenance-round6-fixtures.json")).unwrap();
    doc["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["ports"].as_array().unwrap().iter().any(|p| p == "xng"))
        .cloned()
        .collect()
}

fn close(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() < 1e-6
        }
        _ => a == b,
    }
}

#[test]
fn parser_matches_shared_fixtures() {
    let mut failures = Vec::new();
    for f in fixtures() {
        let name = f["name"].as_str().unwrap();
        let got = maintenance::parse(f["text"].as_str().unwrap());
        let want = &f["expect"];
        if want.is_null() {
            if got.as_ref().is_some_and(|r| r.family == "engine_report") {
                failures.push(format!("{name}: expected no engine report, got {got:?}"));
            }
            continue;
        }
        let Some(r) = got else {
            failures.push(format!("{name}: not decoded"));
            continue;
        };
        let g = serde_json::to_value(&r).unwrap();
        for (key, w) in want.as_object().unwrap() {
            let mut v = g.get(key).cloned().unwrap_or(Value::Null);
            if key == "time" {
                // xng writes HH:MM:SS, the fixtures HHMMSS.
                v = v
                    .as_str()
                    .map(|s| Value::from(s.replace(':', "")))
                    .unwrap_or(Value::Null);
            }
            if key == "apu" {
                // Only the keys the fixture names.
                for (k, x) in w.as_object().unwrap() {
                    let y = v.get(k).cloned().unwrap_or(Value::Null);
                    if !close(&y, x) {
                        failures.push(format!("{name} apu.{k}: expected {x} got {y}"));
                    }
                }
                continue;
            }
            if !close(&v, w) {
                failures.push(format!("{name} {key}: expected {w} got {v}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} difference(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn decode_emits_maintenance_app_on_h1() {
    for f in fixtures() {
        if f["expect"].is_null() {
            continue;
        }
        let d = decode("H1", f["text"].as_str().unwrap(), true);
        assert!(
            matches!(d.app, Some(AcarsApp::Maintenance(_))),
            "{}: {:?}",
            f["name"],
            d.app
        );
    }
}
