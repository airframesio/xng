//! Shared business aviation fixtures (label 41/42 uplinks, downlink
//! reports, label 17 POA, 8X REJ, label 44 keyed and plain):
//! acars-decoder-typescript, xng and the event digger must read the same
//! fields.

use serde_json::Value;
use xng_acars::bizjet;

const OURS: [&str; 8] = [
    "label-41-42-bizjet",
    "label-bizjet-downlink",
    "label-44-bizjet",
    "label-44-pos",
    "label-44-eta",
    "label-44-in",
    "label-44-on",
    "label-44-off",
];

fn ours(decoder: &str) -> bool {
    OURS.iter()
        .any(|o| decoder == *o || decoder.starts_with("label-44-bizjet-"))
}

fn close(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => (a - b).abs() < 1e-6,
        _ => false,
    }
}

#[test]
fn bizjet_messages_match_shared_fixtures() {
    let doc: Value = serde_json::from_str(include_str!("fixtures/bizjet-fixtures.json")).unwrap();
    let mut failures = Vec::new();
    let mut checked = 0;
    for c in doc["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let label = c["label"].as_str().unwrap();
        let text = c["text"].as_str().unwrap();
        let decoder = c["decoder"].as_str().unwrap();
        let got = bizjet::parse(label, text);
        let Some(m) = got else {
            if ours(decoder) {
                failures.push(format!("{name}: not decoded, want {decoder} {}", c["raw"]));
            }
            continue;
        };
        if !ours(decoder) {
            failures.push(format!(
                "{name}: decoded {m:?}, the decoder gives {decoder}"
            ));
            continue;
        }
        checked += 1;
        let raw = &c["raw"];
        let mut diff = |what: &str, ok: bool| {
            if !ok {
                failures.push(format!(
                    "{name}: {what} differs:\n  got  {m:?}\n  want {raw}"
                ));
            }
        };
        let pos = &raw["position"];
        diff(
            "position",
            close(pos["latitude"].as_f64(), m.latitude)
                && close(pos["longitude"].as_f64(), m.longitude),
        );
        diff("altitude", close(raw["altitude"].as_f64(), m.altitude));
        diff(
            "departure",
            raw["departure_icao"].as_str() == m.departure.as_deref(),
        );
        diff(
            "arrival",
            raw["arrival_icao"].as_str() == m.arrival.as_deref(),
        );
        diff(
            "time",
            raw["message_timestamp"].as_u64() == m.time.map(u64::from),
        );
        diff("eta", raw["eta_time"].as_u64() == m.eta.map(u64::from));
        diff(
            "ooi",
            raw["off_time"].as_u64() == m.off_time.map(u64::from)
                && raw["on_time"].as_u64() == m.on_time.map(u64::from)
                && raw["in_time"].as_u64() == m.in_time.map(u64::from),
        );
        diff(
            "fuel",
            close(raw["fuel_remaining"].as_f64(), m.fuel_remaining)
                && close(raw["fuel_in_tons"].as_f64(), m.fuel_in_tons),
        );
        diff(
            "wind",
            close(raw["wind_direction"].as_f64(), m.wind_direction)
                && close(raw["wind_speed"].as_f64(), m.wind_speed),
        );
        diff(
            "temperature",
            close(raw["outside_air_temperature"].as_f64(), m.temperature),
        );
        diff(
            "day",
            raw["day"].as_u64() == m.day.map(u64::from)
                && raw["month"].as_u64() == m.month.map(u64::from),
        );
        diff(
            "type",
            raw["message_type"].as_str() == m.message_type.as_deref()
                || raw["message_type"].is_null(),
        );
        diff(
            "key",
            raw["table_key"].as_u64() == m.table_key.map(u64::from)
                || (raw["table_key"].is_null() && m.form != "label44" && m.table_key.is_none())
                || (raw["table_key"].is_null() && m.table_key == Some(0) && m.form == "label44"),
        );
        diff(
            "text",
            raw["text"].as_str() == m.text.as_deref()
                || (raw["text"].is_null() && m.form == "uplink" && false),
        );
        diff(
            "flight id",
            raw["flight_id"].as_str() == m.flight_id.as_deref(),
        );
        diff(
            "reject",
            raw["reject_reason"].as_str() == m.reject_reason.as_deref(),
        );
        diff(
            "weather",
            raw["weather_request"]["stations"].as_array().map(|a| {
                a.iter()
                    .map(|x| x.as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
            }) == m.weather_request.as_ref().map(|w| w.1.clone()),
        );
        if m.form != "label44" || !decoder.starts_with("label-44-bizjet") {
            diff(
                "remaining",
                c["remaining"].as_str() == m.remaining.as_deref(),
            );
        }
    }
    assert!(checked > 60, "only {checked} cases");
    assert!(
        failures.is_empty(),
        "{} failures\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn decode_routes_aoc_and_bizjet_messages() {
    // Keyed label 44 position report: app and position.
    let d = xng_acars::decode(
        "44",
        "08,suL}Zqec}`c~LcYevcZ`}LZzmx0ZzyWJZYeYYZeLvaZeeLcZLY`[L",
        true,
    );
    assert!(
        matches!(d.app, Some(xng_acars::AcarsApp::Bizjet(_))),
        "{d:?}"
    );
    assert!(d.position.is_some());
    // Plain AOC 209 position report on 1L.
    let d = xng_acars::decode(
        "1L",
        "00009209200N51102E011119WETFI,124748280RIPAT,,M45,330005110,79013191, ",
        true,
    );
    assert!(matches!(d.app, Some(xng_acars::AcarsApp::Aoc(_))), "{d:?}");
    let p = d.position.unwrap();
    assert!((p.latitude - 51.17).abs() < 1e-6 && (p.longitude - 11.198).abs() < 1e-6);
}
