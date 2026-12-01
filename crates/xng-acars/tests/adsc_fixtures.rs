//! Shared ADS-C fixtures (real messages: registrations and binary reports
//! only). acars-decoder-typescript (`lib/plugins/testdata`) and
//! microservice-event-digger (`pkg/adsc/testdata`) test the same file; their
//! decoders are ports of `adsc.rs`, so change them together.

use serde_json::Value;
use xng_acars::{decode, AcarsApp};

fn fixtures() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/adsc-fixtures.json")).unwrap()
}

/// Compare JSON with a small tolerance for numbers (f64 vs JS doubles).
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() < 1e-9
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(v, w)| same(v, w))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

#[test]
fn adsc_matches_shared_fixtures() {
    let mut failures = Vec::new();
    for f in fixtures() {
        let text = f["text"].as_str().unwrap();
        let expected = &f["expected"];
        // The direction comes from the ACARS block; the fixture records it.
        let downlink = expected["downlink"].as_bool().unwrap();
        let app = decode(f["label"].as_str().unwrap(), text, downlink).app;
        let Some(AcarsApp::Adsc { envelope, message }) = &app else {
            failures.push(format!("{text}: not decoded as ADS-C"));
            continue;
        };
        let got = serde_json::json!({
            "downlink": downlink,
            "crc_ok": envelope.crc_ok,
            "err": message.err,
            "tags": serde_json::to_value(&message.tags).unwrap(),
        });
        if !same(&got, expected) {
            failures.push(format!("{text}:\n  expected {expected}\n  got      {got}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} fixture(s) differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn adsc(label: &str, text: &str, downlink: bool) -> xng_acars::adsc::AdscMessage {
    match decode(label, text, downlink).app {
        Some(AcarsApp::Adsc { message, .. }) => message,
        other => panic!("{text}: not ADS-C: {other:?}"),
    }
}

/// The readable text matches acars-decoder-typescript's ADS-C plugin.
#[test]
fn adsc_display_text() {
    let report = adsc(
        "B6",
        "/CCUCAYA.ADSB-17889071440C9BC0888C9E9B41F17150501AE1888CA04AD0C156070E758200D1453F9BAB548CA0073148261B77808CA000E69A8D840000F6999A740001037B49E561189913F4161",
        true,
    );
    let summary = report.summary().unwrap();
    assert!(
        summary.starts_with("ADS-C Periodic Report EVA095 28.481 N, 78.053 E 35996 ft at 44:29"),
        "{summary}"
    );
    assert!(summary.contains("GS 432.5 kt TRK 297 M0.847 wind 295/56 -53°C"), "{summary}");
    let labels: Vec<String> = report.items().into_iter().map(|(l, _)| l).collect();
    for l in ["Periodic Report", "Flight ID", "Predicted Route", "Earth Reference", "Air Reference", "Meteo", "Fixed Projected Intent", "ICAO Address"] {
        assert!(labels.iter().any(|x| x == l), "missing {l} in {labels:?}");
    }

    let contracts = adsc("A6", "/OAKODYA.ADS.N391HA07000BC80C000D010E0110000F011500010801140A28F071", false);
    let items = contracts.items();
    assert_eq!(
        items,
        vec![
            (
                "Periodic Contract Request".to_owned(),
                "contract 0: every 9 min 36 s, predicted route every report, earth reference every report, air reference every report".to_owned()
            ),
            ("Event Contract Request".to_owned(), "contract 1: waypoint changes, lateral deviation over 5 nm".to_owned()),
        ]
    );
    assert_eq!(
        contracts.summary().unwrap(),
        "ADS-C Periodic Contract Request: contract 0: every 9 min 36 s, predicted route every report, earth reference every report, air reference every report"
    );

    let demand = adsc("A6", "/MGQCAYA.ADS.A6-EBY072E0B000E010F015CE2\r\n", false);
    assert_eq!(
        demand.items().last().unwrap(),
        &(
            "Demand Contract Request".to_owned(),
            "contract 46: one report now, earth reference every report, air reference every report".to_owned()
        )
    );

    let noncomp = adsc("B6", "/BNECAYA.ADS.VH-QPK0504030E013010800F400000", true);
    assert_eq!(
        noncomp.items().last().unwrap().1,
        "contract 4: earth reference parameter 3 unavailable, meteo not recognized, air reference unavailable"
    );

    let dis = adsc("B6", "/YULE2YA.DIS.N858NW80E659", true);
    assert_eq!(dis.summary().unwrap(), "ADS-C Disconnect: normal disconnect");

    // An ack, then an unknown tag: the summary says it is partial.
    let partial = adsc("B6", "/BNECAYA.ADS.VH-QPK036CEE01020000", true);
    assert!(partial.err);
    assert_eq!(partial.summary().unwrap(), "ADS-C Contract Acknowledged: contract 108 (partial)");

    assert_eq!(xng_acars::adsc::past_hour(1506.875), "25:06.875 past the hour");
    assert_eq!(xng_acars::adsc::past_hour(2669.0), "44:29 past the hour");
}

/// The console and TUI read the app back from its JSON.
#[test]
fn adsc_json_round_trip() {
    for f in fixtures() {
        let downlink = f["expected"]["downlink"].as_bool().unwrap();
        let m = adsc(f["label"].as_str().unwrap(), f["text"].as_str().unwrap(), downlink);
        let back: xng_acars::adsc::AdscMessage =
            serde_json::from_value(serde_json::to_value(&m).unwrap()).unwrap();
        assert_eq!(back, m);
        assert!(m.summary().is_some());
        assert!(!m.items().is_empty());
    }
}

/// A report's summary uses only the groups that follow it, up to the next
/// report.
#[test]
fn adsc_summary_stays_within_its_report() {
    use xng_acars::adsc::{AdscMessage, AdscTag, BasicReport, ReportKind};
    let report = |lat| {
        AdscTag::Report(BasicReport {
            kind: ReportKind::Basic,
            lat,
            lon: 0.0,
            alt_ft: 30000,
            timestamp_s: 60.0,
            accuracy: 7,
            nav_redundancy_ok: true,
            tcas_ok: true,
        })
    };
    let earth = |gs| AdscTag::EarthRef { true_track_valid: false, true_track_deg: 0.0, ground_speed_kt: gs, vert_speed_fpm: 0 };
    let m = AdscMessage { tags: vec![report(1.0), earth(100.0), report(2.0), earth(200.0)], err: false };
    let s = m.summary().unwrap();
    assert!(s.ends_with("GS 100 kt"), "{s}");
    assert_eq!(m.items().len(), 4);
}
