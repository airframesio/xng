//! Shared AOC fixtures (labels 1L/3L/4L): acars-decoder-typescript, xng and
//! the event digger must pick the same table set and read the same fields.

use serde_json::Value;
use xng_acars::aoc;

fn f(v: &Value) -> Option<f64> {
    v.as_f64()
}

#[test]
fn aoc_messages_match_shared_fixtures() {
    let doc: Value =
        serde_json::from_str(include_str!("fixtures/aoc-cipher-fixtures.json")).unwrap();
    let mut failures = Vec::new();
    let mut checked = 0;
    for c in doc["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let label = c["label"].as_str().unwrap();
        let text = c["text"].as_str().unwrap();
        if !matches!(label, "1L" | "3L" | "4L") {
            continue;
        }
        let ours = c["decoder"] == "label-1l-3l-4l-aoc-cipher";
        let got = aoc::parse(label, text);
        checked += 1;
        let Some(m) = got else {
            if ours {
                failures.push(format!("{name}: not decoded, want {}", c["raw"]));
            }
            continue;
        };
        if !ours {
            failures.push(format!(
                "{name}: decoded {m:?}, the decoder gives {}",
                c["decoder"]
            ));
            continue;
        }
        let raw = &c["raw"];
        let mut diff = |what: &str, ok: bool| {
            if !ok {
                failures.push(format!("{name}: {what} differs: got {m:?}, want {raw}"));
            }
        };
        diff(
            "tables",
            raw["aoc_tables"].as_str() == m.tables.as_deref() || raw["aoc_tables"].is_null(),
        );
        diff("type", raw["aoc_type"].as_str() == m.aoc_type.as_deref());
        diff("text", raw["text"].as_str() == m.text.as_deref());
        diff(
            "position",
            match (&raw["position"], m.latitude, m.longitude) {
                (Value::Null, None, None) => true,
                (p, Some(la), Some(lo)) => {
                    (f(&p["latitude"]).unwrap_or(999.0) - la).abs() < 1e-6
                        && (f(&p["longitude"]).unwrap_or(999.0) - lo).abs() < 1e-6
                }
                _ => false,
            },
        );
        diff(
            "time",
            raw["message_timestamp"].as_u64() == m.time.map(u64::from),
        );
        diff("altitude", raw["altitude"].as_i64() == m.altitude);
        diff("eta", raw["eta_time"].as_u64() == m.eta.map(u64::from));
        diff(
            "event_time",
            raw["event_time"].as_u64() == m.event_time.map(u64::from),
        );
        diff(
            "flight",
            raw["flight_number"].as_str() == m.flight.as_deref(),
        );
        diff(
            "arrival",
            raw["arrival_icao"].as_str() == m.arrival.as_deref(),
        );
        diff(
            "departure",
            raw["departure_icao"].as_str() == m.departure.as_deref(),
        );
        diff("tail", raw["tail"].as_str() == m.tail.as_deref());
        diff("station", raw["station"].as_str() == m.station.as_deref());
        diff("fuel", raw["fuel_on_board"].as_u64() == m.fuel_on_board);
        diff(
            "wind",
            raw["wind_direction"].as_u64() == m.wind_direction.map(u64::from)
                && raw["wind_speed"].as_u64() == m.wind_speed.map(u64::from),
        );
        diff(
            "temperature",
            raw["outside_air_temperature"].as_i64() == m.temperature,
        );
        diff("mach", f(&raw["mach"]) == m.mach);
        diff(
            "ground speed",
            raw["groundspeed"].as_u64() == m.ground_speed.map(u64::from),
        );
        diff(
            "waypoints",
            raw["waypoint"].as_str() == m.waypoint.as_deref()
                && raw["next_waypoint"].as_str() == m.next_waypoint.as_deref(),
        );
        diff(
            "airports",
            raw["airports"].as_array().map(|a| {
                a.iter()
                    .map(|x| x.as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
            }) == m.airports,
        );
        diff(
            "remaining",
            c["remaining"].as_str() == m.remaining.as_deref(),
        );
    }
    assert!(checked > 30, "only {checked} cases");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
