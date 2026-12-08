//! Shared position report fixtures, round 4 (hand-written from production
//! shapes): acars-decoder-typescript, xng and the event digger must read the
//! same positions.

use serde_json::Value;
use xng_acars::position;

#[test]
fn positions_match_shared_fixtures() {
    let doc: Value =
        serde_json::from_str(include_str!("fixtures/position-round4-fixtures.json")).unwrap();
    let mut failures = Vec::new();
    for c in doc["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let label = c["label"].as_str().unwrap();
        let text = c["text"].as_str().unwrap();
        let lat = c["expected"]["latitude"].as_f64().unwrap();
        let lon = c["expected"]["longitude"].as_f64().unwrap();
        match position::decode(label, text) {
            Some(p) if (p.latitude - lat).abs() < 1e-5 && (p.longitude - lon).abs() < 1e-5 => {}
            got => failures.push(format!("{name}: got {got:?}, want {lat}, {lon}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn other_texts_on_these_labels_have_no_position() {
    for (label, text) in [
        ("17", "01ERDCXXX123 /080556ZSPDPANC 32959 300.5 -20.8"),
        ("18", "FRE01MRJCCRJTT08080554 O ANHD CK OLIVE"),
        ("41", "MSG01,080548,MESSAGE,V2 RELEASED FOR ZFW INCREASE"),
        ("2F", "HELLO"),
        ("38", "/AY0123/OFF01/081226/EFHK/EPKK//"),
        (
            "80",
            "3401 ETA 01HC/08 ENAL/ENGM .LN-XXX /ETA 0630/FOB 0350",
        ),
        ("16", "055918,21170,0655, 158,N 28.896 E 276.382"),
    ] {
        assert_eq!(position::decode(label, text), None, "{label} {text}");
    }
}
