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
            if got.is_some() {
                failures.push(format!("{name}: expected no report, got {got:?}"));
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

fn fixture_text(name: &str) -> String {
    let doc: Value =
        serde_json::from_str(include_str!("fixtures/maintenance-round6-fixtures.json")).unwrap();
    doc["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap()["text"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn doors_page_year_bad_clock_and_title_only() {
    let r = maintenance::parse(&fixture_text("emirates_doors_page")).unwrap();
    assert_eq!((r.year, r.month, r.day), (Some(2026), Some(12), Some(8)));
    let bad = "<REP512B PRECESION PILOT REPORT - DOORS PAGE>\r\nDATE:99-99-26\r\n\
               L1 DOOR OPEN   :08,25:12:30 ..,..:..:..\r\nL1 DOOR CLOSED :08,05:40:02\r\n";
    let r = maintenance::parse(bad).unwrap();
    assert_eq!(r.doors.len(), 1);
    assert_eq!(r.doors[0].state, "closed");
    assert_eq!((r.year, r.month, r.day), (None, None, None));
    let title_only = "<REP100 SOMETHING DOOR PAGE>\r\nTHIS BODY IS NOT DOOR TIMES 12345";
    assert!(maintenance::parse(title_only).is_none_or(|r| r.family != "door_report"));
}

#[test]
fn datafuel_altitude_window() {
    let r = maintenance::parse("OP DATAFUEL\r\n0558 99999 2.15 0.7").unwrap();
    assert_eq!(r.time.as_deref(), Some("05:58:00"));
    assert_eq!(r.altitude_ft, None);
}

#[test]
fn qantas_apu_with_bare_cr() {
    let text = fixture_text("qantas_r86_apu_usage").replace("\r\n", "\r");
    let r = maintenance::parse(&text).unwrap();
    assert_eq!(r.tail.as_deref(), Some("VH-XQA"));
    assert_eq!(r.timestamp, Some(1796709549));
    assert_eq!(r.apu.unwrap().hours, Some(22042));
}

#[test]
fn a220_position_only_on_r715() {
    let text = fixture_text("a220_r001").replace(",40050,00", ",38.8533,-77.0425");
    let r = maintenance::parse(&text).unwrap();
    assert_eq!(r.latitude, None);
}

#[test]
fn embraer_mm_rejects_bad_day_and_null_island() {
    let feb = maintenance::parse("MM1200000231ACB\r\n05065502 361 13\r\n");
    assert!(feb.is_none_or(|r| r.family != "embraer_mm"));
    let zero =
        maintenance::parse("MM05584612080000.000000/0.000000\r\n055641152102 13\r\n").unwrap();
    assert_eq!(zero.latitude, None);
}

#[test]
fn wrapped_c1_with_bare_cr() {
    let text = fixture_text("a330_r02_no_digit_line").replace("\r\n", "\r");
    let lf = maintenance::parse(&fixture_text("a330_r02_no_digit_line")).unwrap();
    let cr = maintenance::parse(&text).unwrap();
    assert!(lf.tail.is_some());
    assert_eq!(
        (cr.tail, cr.timestamp, cr.departure),
        (lf.tail, lf.timestamp, lf.departure)
    );
}
