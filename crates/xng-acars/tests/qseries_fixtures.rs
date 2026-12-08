//! QP/QQ/QR/QS OUT/OFF/ON/IN report fixtures shared with
//! acars-decoder-typescript (`lib/utils/testdata/qseries-fixtures.json`)
//! and microservice-event-digger (`pkg/handlers/testdata/`).

use serde_json::Value;
use xng_acars::{decode, AcarsApp};

#[test]
fn qseries_reports_match_shared_fixtures() {
    let doc: Value = serde_json::from_str(include_str!("fixtures/qseries-fixtures.json")).unwrap();
    let mut failures = Vec::new();
    for c in doc["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let label = c["label"].as_str().unwrap();
        let text = c["text"].as_str().unwrap();
        let e = &c["expected"];
        let d = decode(label, text, true);

        let o = serde_json::to_value(d.oooi.clone().unwrap_or_default()).unwrap();
        let time_key = match label {
            "QP" => "gtout",
            "QQ" => "wloff",
            "QR" => "wlin",
            _ => "gtin",
        };
        for (want, got) in [
            (&e["departure"], &o["depa"]),
            (&e["arrival"], &o["dsta"]),
            (&e["time"], &o[time_key]),
        ] {
            if want != got {
                failures.push(format!("{name}: oooi expected {want} got {got}"));
            }
        }

        let Some(AcarsApp::QSeries(q)) = d.app else {
            failures.push(format!("{name}: no QSeries app"));
            continue;
        };
        let Some(r) = q.report else {
            failures.push(format!("{name}: no report"));
            continue;
        };
        let g = serde_json::to_value(&r).unwrap();
        for (fixture_key, key) in [
            ("fuel", "fuel"),
            ("station", "ops_station"),
            ("door_closed", "door_closed"),
            ("door_open", "door_open"),
            ("parking_brake", "parking_brake"),
            ("cargo_closed", "cargo_door_closed"),
            ("cargo_open", "cargo_door_open"),
            ("engine_start", "engine_start"),
            ("engine_stop", "engine_stop"),
            ("apu_minutes", "apu_minutes"),
            ("flight", "flight"),
        ] {
            if e[fixture_key] != g[key] {
                failures.push(format!(
                    "{name}: {key} expected {} got {}",
                    e[fixture_key], g[key]
                ));
            }
        }
        if e["remaining"].as_str().unwrap() != r.remaining {
            failures.push(format!(
                "{name}: remaining expected {} got {:?}",
                e["remaining"], r.remaining
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn non_report_labels_carry_no_report() {
    let d = decode("Q0", "", true);
    let Some(AcarsApp::QSeries(q)) = d.app else {
        panic!("no QSeries")
    };
    assert!(q.report.is_none());
    let d = decode("QQ", "KJFKKBOS1015\r\n001FE011015N40123W073456", true);
    let Some(AcarsApp::QSeries(q)) = d.app else {
        panic!("no QSeries")
    };
    assert!(q.report.is_none());
}
