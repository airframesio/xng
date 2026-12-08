//! Shared ARINC 702 FMS fixtures: acars-decoder-typescript
//! (`lib/utils/testdata/arinc702-fms-fixtures.json`), xng and the event
//! digger read the same elements.

use serde_json::{json, Value};
use xng_acars::{arinc702, decode, AcarsApp};

fn fixtures() -> Vec<Value> {
    let v: Value =
        serde_json::from_str(include_str!("fixtures/arinc702-fms-fixtures.json")).unwrap();
    v["cases"].as_array().unwrap().clone()
}

/// The fixture shape of a parsed report (nulls for absent groups).
fn shape(r: &arinc702::FmsReport) -> Value {
    let g = serde_json::to_value(r).unwrap();
    let list = |k: &str| g.get(k).cloned().unwrap_or(Value::Null);
    let response = r
        .response
        .as_ref()
        .map(|x| json!({"code": x.code, "reference": x.reference, "times": x.times}));
    let destination = r.destination.as_ref().map(|d| {
        json!({
            "airport": d.airport, "runway": d.runway, "fuel_lb": d.fuel_lb,
            "eta": d.eta, "distance_nm": d.distance_nm, "report_stimulus": d.report_stimulus,
        })
    });
    let runways = (!r.takeoff_runways.is_empty()).then(|| {
        r.takeoff_runways
            .iter()
            .map(|t| {
                json!({"runway": t.runway, "oat": t.oat, "wind_direction": t.wind_direction,
                       "wind_speed": t.wind_speed, "v1": t.v1, "vr": t.vr, "v2": t.v2})
            })
            .collect::<Vec<_>>()
    });
    json!({
        "imi": r.imi,
        "response": response,
        "requested": list("requested"),
        "destination": destination,
        "cruise_winds": list("cruise_winds"),
        "climb_winds": list("climb_winds"),
        "descent_winds": list("descent_winds"),
        "takeoff_runways": runways,
        "airport": r.airport,
        "qnh": r.qnh.as_ref().map(|q| json!({"value": q.value, "unit": q.unit})),
    })
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() < 1e-9
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q))
        }
        (Value::Object(x), Value::Object(y)) => x.keys().chain(y.keys()).all(|k| {
            same(
                x.get(k).unwrap_or(&Value::Null),
                y.get(k).unwrap_or(&Value::Null),
            )
        }),
        _ => a == b,
    }
}

#[test]
fn parser_matches_shared_fixtures() {
    let mut failures = Vec::new();
    for c in fixtures() {
        let name = c["name"].as_str().unwrap();
        let text = c["text"].as_str().unwrap();
        let Some(r) = arinc702::parse(text) else {
            failures.push(format!("{name}: not parsed"));
            continue;
        };
        let got = shape(&r);
        let want = &c["expected"];
        for (k, w) in want.as_object().unwrap() {
            if k == "full" {
                continue;
            }
            if !same(&got[k], w) {
                failures.push(format!("{name} {k}: expected {w} got {}", got[k]));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn decode_routes_h1_reports_here() {
    for c in fixtures() {
        let text = c["text"].as_str().unwrap();
        let d = decode("H1", text, !text.starts_with("PWI"));
        assert!(
            matches!(d.app, Some(AcarsApp::Fms(_))),
            "{}: {:?}",
            c["name"],
            d.app
        );
    }
    // behind a sublabel, as received
    let d = decode(
        "H1",
        "#M1BPRG/DTKLAX,25L,71,062920,042/FNTST710/CA/TS055911,081226795D",
        true,
    );
    assert!(matches!(d.app, Some(AcarsApp::Fms(_))));
    let d = decode("H1", "- #MDREQPOS,DT.PR.RPC8E5", false);
    assert!(matches!(d.app, Some(AcarsApp::Fms(_))));
}
