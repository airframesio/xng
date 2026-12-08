//! Standard Airbus A318-A321 reports (AIDS <01>-<19>) as received:
//! acars-decoder-typescript (`lib/utils/airbus_dmu_reports.ts`), xng and the
//! event digger must read the same header, air data and body values.
//! `expected` was written by that decoder (`scripts/gen_airbus_dmu_shared.ts`).

use serde_json::{json, Map, Value};
use xng_acars::maintenance;

fn close(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() < 1e-6
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| close(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| close(v, w)))
        }
        _ => a == b,
    }
}

/// The report in the fixtures' shape.
fn shape(r: &maintenance::MaintenanceReport) -> Value {
    let mut o = Map::new();
    let mut set = |k: &str, v: Value| {
        if !v.is_null() {
            o.insert(k.to_string(), v);
        }
    };
    set("report", json!(r.report.strip_prefix("REP0")));
    set("name", json!(r.name));
    set("aircraft_type", json!(r.aircraft_type));
    set("tail", json!(r.tail));
    set("month", json!(r.month));
    set("day", json!(r.day));
    set(
        "time",
        json!(r.time.as_ref().map(|t| {
            let n: Vec<u32> = t.split(':').map(|v| v.parse().unwrap()).collect();
            n[0] * 3600 + n[1] * 60 + n[2]
        })),
    );
    set("departure", json!(r.departure));
    set("arrival", json!(r.arrival));
    set("flight", json!(r.flight));
    if let Some(d) = &r.dmu {
        set("phase", json!(d.phase));
        set("trigger", json!(d.trigger));
        set("trigger_meaning", json!(d.trigger_meaning));
        set("counter", json!(d.counter));
        set("previous_report", json!(d.previous_report));
        set("tat", json!(d.tat));
        set("altitude", json!(d.altitude_ft));
        set("cas", json!(d.cas));
        set("mach", json!(d.mach));
        set("gross_weight", json!(d.gross_weight));
        set("gross_weight_unit", json!(d.gross_weight_unit));
        set("cg", json!(d.cg));
        set("dmu_software", json!(d.dmu_software));
    }
    o.insert(
        "parameters".into(),
        serde_json::to_value(&r.parameters).unwrap(),
    );
    Value::Object(o)
}

#[test]
fn parser_matches_shared_fixtures() {
    let doc: Value =
        serde_json::from_str(include_str!("fixtures/airbus-dmu-fixtures.json")).unwrap();
    let mut failures = Vec::new();
    for c in doc["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let Some(r) = maintenance::parse(c["text"].as_str().unwrap()) else {
            failures.push(format!("{name}: not decoded"));
            continue;
        };
        let got = shape(&r);
        let want = &c["expected"];
        for (key, w) in want.as_object().unwrap() {
            let g = got.get(key).cloned().unwrap_or(Value::Null);
            if key == "parameters" {
                let (g, w) = (g.as_array().unwrap(), w.as_array().unwrap());
                if g.len() != w.len() {
                    failures.push(format!("{name}: {} parameters, want {}", g.len(), w.len()));
                }
                for (x, y) in g.iter().zip(w) {
                    if !close(x, y) {
                        failures.push(format!("{name}: parameter {x} want {y}"));
                        break;
                    }
                }
            } else if !close(&g, w) {
                failures.push(format!("{name}: {key} = {g}, want {w}"));
            }
        }
        for key in got.as_object().unwrap().keys() {
            if want.get(key).is_none() {
                failures.push(format!("{name}: unexpected {key} = {}", got[key]));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
