//! Shared short-label OOOI/ops fixtures: acars-decoder-typescript, xng and
//! the event digger read the same fields from the same messages.

use serde_json::Value;
use xng_acars::{decode, AcarsApp};

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/short-label-ops-fixtures.json")).unwrap()
}

#[test]
fn decode_matches_shared_fixtures() {
    let mut failures = Vec::new();
    for c in fixtures()["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let label = c["label"].as_str().unwrap();
        let text = c["text"].as_str().unwrap();
        let want = &c["expected"];
        let Some(AcarsApp::ShortOps(r)) = decode(label, text, true).app else {
            failures.push(format!("{name}: not decoded"));
            continue;
        };
        let got = serde_json::to_value(&r).unwrap();
        for key in [
            "event",
            "time",
            "flight",
            "callsign",
            "departure",
            "arrival",
            "day",
            "door",
            "door_state",
            "text",
            "date",
        ] {
            let Some(w) = want.get(key) else { continue };
            let g = got.get(key).unwrap_or(&Value::Null);
            if g != w {
                failures.push(format!("{name}: {key} expected {w} got {g}"));
            }
        }
        // RST and ETA carry a report time the fixture leaves out.
        let rem = got.get("remaining").and_then(Value::as_str).unwrap_or("");
        if rem != want["remaining"].as_str().unwrap() {
            failures.push(format!(
                "{name}: remaining expected {} got {rem}",
                want["remaining"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn rejects_are_not_decoded() {
    let mut failures = Vec::new();
    for r in fixtures()["rejects"].as_array().unwrap() {
        let (label, text) = (r["label"].as_str().unwrap(), r["text"].as_str().unwrap());
        if let Some(AcarsApp::ShortOps(got)) = decode(label, text, true).app {
            failures.push(format!("{}: decoded as {got:?}", r["why"]));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn oooi_fields_fill_from_short_reports() {
    let d = decode("24", "INN01YX4410/08080559KLGAKDSM055912 61", true);
    let o = d.oooi.unwrap();
    assert_eq!(o.gtin.as_deref(), Some("0559"));
    assert_eq!(o.dsta.as_deref(), Some("KDSM"));
}

#[test]
fn non_ascii_digits_do_not_decode_or_panic() {
    // U+1D7D9 MATHEMATICAL DOUBLE-STRUCK DIGIT ONE in the door time.
    let d = decode(
        "4J",
        "08054J KLGA KDSM7 /FN 4410 /L1 DOOR OPEN 0\u{1D7D9}0000",
        true,
    );
    assert!(!matches!(d.app, Some(AcarsApp::ShortOps(ref r)) if r.event == Some("door")));
}

#[test]
fn loadsheet_behind_a_short_header_stays_a_loadsheet() {
    let text = "070530 KJFK LFPG7 /FN 0264 LOADSHEET ACCEPT";
    let d = decode("30", text, true);
    let expected = xng_acars::loadsheet::parse(text).is_some();
    assert_eq!(matches!(d.app, Some(AcarsApp::Loadsheet(_))), expected);
}
