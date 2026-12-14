//! Shared MIAM round 2 fixtures (base-41 single transfers on H1, LZMA,
//! non-ACARS application bodies): acars-decoder-typescript, xng and the
//! event digger must read the same fields.

use serde_json::{json, Value};
use xng_acars::miam::MiamFrame;
use xng_acars::miam_apps::{AppBody, MiamApplication};
use xng_acars::{decode, AcarsApp};

fn application(label: &str, text: &str) -> Option<(MiamApplication, Option<String>)> {
    let d = decode(label, text, true);
    match d.app {
        Some(AcarsApp::Miam {
            frame: MiamFrame::SingleTransfer(p),
            ..
        }) => p.application.map(|a| (*a, d.sublabel)),
        _ => None,
    }
}

fn is_h1_miam(text: &str) -> bool {
    matches!(decode("H1", text, true).app, Some(AcarsApp::Miam { .. }))
}

/// The decoder's raw fields for what the application holds.
fn raw(app: &MiamApplication) -> Value {
    let mut r = json!({ "miam_application": app.id });
    match &app.body {
        Some(AppBody::WeatherObservations {
            day,
            departure,
            arrival,
            observations,
        }) => {
            r["day"] = json!(day);
            r["departure_icao"] = json!(departure);
            r["arrival_icao"] = json!(arrival);
            r["weather_observations"] = observations
                .iter()
                .map(|o| {
                    json!({
                        "latitude": o.latitude, "longitude": o.longitude, "day": o.day,
                        "time": o.time, "altitude": o.altitude, "temperature": o.temperature,
                        "windDirection": o.wind_direction, "windSpeed": o.wind_speed,
                    })
                })
                .collect();
        }
        Some(AppBody::Winds {
            cruise_winds,
            climb_winds,
            descent_winds,
        }) => {
            if !cruise_winds.is_empty() {
                r["wind_data"] = cruise_winds
                    .iter()
                    .map(|w| {
                        let mut v = json!({
                            "waypoint": { "name": w.waypoint }, "flightLevel": w.flight_level,
                            "windDirection": w.wind_direction, "windSpeed": w.wind_speed,
                        });
                        if let (Some(fl), Some(t)) = (w.temperature_level, w.temperature) {
                            v["temperature"] = json!({ "flightLevel": fl, "degreesC": t });
                        }
                        v
                    })
                    .collect();
            }
            for (key, winds) in [
                ("climb_winds", climb_winds),
                ("descent_winds", descent_winds),
            ] {
                if !winds.is_empty() {
                    r[key] = winds
                        .iter()
                        .map(|w| {
                            json!({ "flightLevel": w.flight_level, "windDirection": w.wind_direction,
                                    "windSpeed": w.wind_speed })
                        })
                        .collect();
                }
            }
        }
        Some(AppBody::WeatherRequest { kind, stations }) => {
            r["weather_request"] = json!({ "kind": kind, "stations": stations });
        }
        Some(AppBody::OutOffOnIn {
            flight,
            departure_day,
            departure,
            scheduled_departure,
            out_time,
            off_time,
            on_time,
            in_time,
            out_fuel,
            in_fuel,
        }) => {
            r["flight_number"] = json!(flight);
            r["departure_day"] = json!(departure_day);
            r["departure_icao"] = json!(departure);
            if let Some(s) = scheduled_departure {
                r["scheduled_departure_time"] = json!(s);
            }
            r["out_time"] = json!(out_time);
            r["off_time"] = json!(off_time);
            r["on_time"] = json!(on_time);
            r["in_time"] = json!(in_time);
            if let Some(f) = out_fuel {
                r["out_fuel"] = json!(f);
            }
            if let Some(f) = in_fuel {
                r["in_fuel"] = json!(f);
            }
        }
        Some(AppBody::Json { data }) => r["miam_data"] = data.clone(),
        _ => {}
    }
    r
}

/// Numbers compared as numbers (5200 and 5200.0 are the same).
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() < 1e-6
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

#[test]
fn miam_applications_match_shared_fixtures() {
    let doc: Value =
        serde_json::from_str(include_str!("fixtures/miam-round2-fixtures.json")).unwrap();
    let mut failures = Vec::new();
    let mut checked = 0;
    for c in doc["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let label = c["label"].as_str().unwrap();
        let text = c["text"].as_str().unwrap();
        let decoder = c["decoder"].as_str().unwrap_or("none");
        let expected = &c["raw"];
        if label == "H1" && decoder != "label-h1-miam" {
            if is_h1_miam(text) {
                failures.push(format!("{name}: taken for MIAM, decoder says {decoder}"));
            }
            continue;
        }
        if expected.get("miam_application").is_none() {
            continue; // ACARS applications: miam-fixtures.json
        }
        checked += 1;
        let Some((app, sublabel)) = application(label, text) else {
            failures.push(format!("{name}: no MIAM application"));
            continue;
        };
        let mut want = expected.clone();
        if let Some(s) = want.as_object_mut().unwrap().remove("sublabel") {
            if sublabel.as_deref() != s.as_str() {
                failures.push(format!("{name}: sublabel {sublabel:?} != {s}"));
            }
        }
        let got = raw(&app);
        if !same(&got, &want) {
            failures.push(format!("{name}: raw\n  ours {got}\n  want {want}"));
        }
        let rem = c["remaining"].as_str();
        if app.remaining.as_deref().filter(|r| !r.is_empty()) != rem.filter(|r| !r.is_empty()) {
            failures.push(format!("{name}: remaining {:?} != {rem:?}", app.remaining));
        }
        if decoder == "label-h1-miam" && app.full != (c["level"] == "full") {
            failures.push(format!(
                "{name}: full {} but level {}",
                app.full, c["level"]
            ));
        }
    }
    assert!(checked >= 15, "only {checked} cases checked");
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
