//! Shared position report fixtures, round 5 (label 10 slash, Cathay 32 APR
//! V03 in degrees and decimal minutes, Jetstar 3L with spaces, KLM `(POS-`
//! with tenths of a minute): acars-decoder-typescript, xng and the event
//! digger must read the same positions, and none where the decoder reads
//! none.

use serde_json::Value;
use xng_acars::position;

#[test]
fn positions_match_shared_fixtures() {
    let doc: Value =
        serde_json::from_str(include_str!("fixtures/position-round5-fixtures.json")).unwrap();
    let mut failures = Vec::new();
    for c in doc["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let label = c["label"].as_str().unwrap();
        let text = c["text"].as_str().unwrap();
        let want = &c["raw"]["position"];
        let got = position::decode(label, text);
        match (want.is_object(), got) {
            (false, None) => {}
            (true, Some(p))
                if (p.latitude - want["latitude"].as_f64().unwrap()).abs() < 1e-5
                    && (p.longitude - want["longitude"].as_f64().unwrap()).abs() < 1e-5 => {}
            (_, got) => failures.push(format!("{name} {text:?}: got {got:?}, want {want}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
