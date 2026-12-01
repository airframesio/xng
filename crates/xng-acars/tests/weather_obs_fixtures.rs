//! Shared weather observation fixtures (real H1 messages from November and
//! December 2026): acars-decoder-typescript, xng and the event digger must
//! read the same observations. `expect` is `null` for messages that are not
//! weather reports.

use serde_json::Value;
use xng_acars::{decode, wxobs, AcarsApp};

fn fixtures() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/weather-obs-fixtures.json")).unwrap()
}

fn close(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() < 1e-5
        }
        _ => a == b,
    }
}

#[test]
fn parser_matches_shared_fixtures() {
    let mut failures = Vec::new();
    for (i, f) in fixtures().iter().enumerate() {
        let text = f["text"].as_str().unwrap();
        let got = wxobs::parse(text);
        let want = &f["expect"];
        match (got, want.is_null()) {
            (None, true) => {}
            (Some(r), false) => {
                let g = serde_json::to_value(&r).unwrap();
                for key in ["tail", "flight", "departure", "arrival"] {
                    if !close(&g[key], &want[key]) {
                        failures.push(format!("#{i} {key}: expected {} got {}", want[key], g[key]));
                    }
                }
                let (go, wo) = (
                    g["observations"].as_array().unwrap(),
                    want["observations"].as_array().unwrap(),
                );
                if go.len() != wo.len() {
                    failures.push(format!(
                        "#{i}: {} observations, expected {}",
                        go.len(),
                        wo.len()
                    ));
                    continue;
                }
                for (j, (a, b)) in go.iter().zip(wo).enumerate() {
                    let (a, b) = (a.as_object().unwrap(), b.as_object().unwrap());
                    let keys: std::collections::BTreeSet<_> = a.keys().chain(b.keys()).collect();
                    for k in keys {
                        let (x, y) = (
                            a.get(k).unwrap_or(&Value::Null),
                            b.get(k).unwrap_or(&Value::Null),
                        );
                        if !close(x, y) {
                            failures.push(format!("#{i} obs {j} {k}: expected {y} got {x}"));
                        }
                    }
                }
            }
            (got, _) => failures.push(format!("#{i}: expected {want}, got {got:?}")),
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
fn decode_emits_weather_app_on_h1() {
    for f in fixtures() {
        let d = decode("H1", f["text"].as_str().unwrap(), true);
        let is_wx = matches!(d.app, Some(AcarsApp::WeatherObs(_)));
        assert_eq!(is_wx, !f["expect"].is_null(), "{}: {:?}", f["text"], d.app);
    }
}
