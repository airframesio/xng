//! Shared AGM uplink fixtures (production C1 D-ATIS and PDC uplinks and an
//! HX undelivered D-ATIS, registrations, flight numbers and squawks
//! replaced): acars-decoder-typescript, xng and the event digger must
//! produce exactly the expected envelope, D-ATIS and clearance.

use serde_json::Value;
use xng_acars::{agm_uplink, decode, fans_text, AcarsApp};

fn fixtures() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/agm-uplink-fixtures.json")).unwrap()
}

fn json<T: serde::Serialize>(v: &Option<T>) -> Value {
    serde_json::to_value(v).unwrap()
}

#[test]
fn parsers_match_shared_fixtures() {
    let mut failures = Vec::new();
    for f in fixtures() {
        let name = f["name"].as_str().unwrap();
        let text = f["text"].as_str().unwrap();
        let mut check = |what: &str, got: Value| {
            if got != f[what] {
                failures.push(format!(
                    "{name} {what}:\n  expected {}\n  got      {got}",
                    f[what]
                ));
            }
        };
        match agm_uplink::parse_envelope(text) {
            Some(env) => {
                check("agm", serde_json::to_value(&env).unwrap());
                check("atis", json(&agm_uplink::parse_atis(&env.body)));
                check("pdc", json(&agm_uplink::parse_pdc(&env.body)));
            }
            None => {
                check("agm", Value::Null);
                let u = agm_uplink::parse_undelivered_header(text).expect("undelivered");
                check("undelivered", serde_json::to_value(&u).unwrap());
                let env = fans_text::parse_envelope(&u.text).expect("TI2 envelope");
                assert_eq!(env.imi, "TI2");
                check(
                    "atis",
                    serde_json::to_value(fans_text::parse_atis(&env.text)).unwrap(),
                );
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn decode_routes_c1_and_hx() {
    for f in fixtures() {
        let label = f["label"].as_str().unwrap();
        let text = f["text"].as_str().unwrap();
        let d = decode(label, text, false);
        let has_content = !f["atis"].is_null() || !f["pdc"].is_null();
        match (label, &d.app) {
            ("C1", Some(AcarsApp::AgmUplink(a))) => {
                assert!(has_content, "{}", f["name"]);
                assert_eq!(json(&a.pdc), f["pdc"]);
            }
            ("C1", app) => assert!(
                !has_content && !matches!(app, Some(AcarsApp::AgmUplink(_))),
                "{}",
                f["name"]
            ),
            ("HX", Some(AcarsApp::Undelivered(u))) => {
                assert_eq!(u.undelivered.label, "A9");
                assert!(u
                    .uplink
                    .summary()
                    .starts_with("D-ATIS ZSSS arrival T 0530Z"));
            }
            _ => panic!("{}: {:?}", f["name"], d.app),
        }
    }
}

#[test]
fn summaries() {
    let f = fixtures();
    let pdc = f
        .iter()
        .find(|x| x["name"] == "Qantas PDC on the dash line")
        .unwrap();
    let a = agm_uplink::parse(pdc["text"].as_str().unwrap()).unwrap();
    assert_eq!(a.summary(), "PDC QF9968 YPPH->YANG AVNEX5 sq 7215");
    let atis = f
        .iter()
        .find(|x| {
            x["name"]
                .as_str()
                .unwrap()
                .starts_with("Qantas D-ATIS with")
        })
        .unwrap();
    let a = agm_uplink::parse(atis["text"].as_str().unwrap()).unwrap();
    assert_eq!(a.summary(), "D-ATIS YPPH S 0532Z (SYDAXQF)");
}
