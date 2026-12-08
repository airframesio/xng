//! Field-by-field comparison with opendroneid-core-c, the Open Drone ID
//! reference implementation, over the corpus `oracle/gen_corpus.c` writes.
//!
//! The corpus file is generated outside cargo (see `oracle/README.md`). When
//! it is absent this test says so and passes without comparing anything.
//!
//! The reference returns "unknown" sentinels as numbers; xng-odid returns
//! `None`. The comparison maps one onto the other, so a sentinel on one side
//! and a number on the other is a failure.

use serde_json::Value;
use xng_odid::*;

fn unhex(h: &str) -> Vec<u8> {
    (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect()
}

fn f(v: &Value, k: &str) -> f64 {
    v[k].as_f64().unwrap_or_else(|| panic!("{k} missing in {v}"))
}

fn u(v: &Value, k: &str) -> u64 {
    v[k].as_u64().unwrap_or_else(|| panic!("{k} missing in {v}"))
}

/// `got` must equal the reference value when the reference value is one the
/// standard defines (`valid`), and be `None` otherwise.
fn same(what: &str, got: Option<f64>, reference: f64, valid: bool, tol: f64, ctx: &Value) {
    match (got, valid) {
        (Some(g), true) => assert!((g - reference).abs() <= tol, "{what}: {g} vs {reference} in {ctx}"),
        (None, false) => {}
        (g, v) => panic!("{what}: got {g:?}, reference {reference} (valid: {v}) in {ctx}"),
    }
}

/// The reference copies text with strncpy: bytes up to the first NUL, the
/// rest zero.
fn c_string(raw: &[u8]) -> Vec<u8> {
    let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    let mut out = raw[..end].to_vec();
    out.resize(raw.len(), 0);
    out
}

fn compare(msg: &OdidMessage, raw: &[u8], r: &Value) {
    assert_eq!(msg.type_name(), r["type"], "{r}");
    match msg {
        OdidMessage::BasicId(b) => {
            assert_eq!((b.id_type.code() as u64, b.ua_type.code() as u64), (u(r, "id_type"), u(r, "ua_type")), "{r}");
            // The reference copies serial numbers and registrations as text
            // and every other ID type byte for byte.
            let want = unhex(r["uas_id"].as_str().unwrap());
            if matches!(b.id_type, IdType::SerialNumber | IdType::CaaRegistration) {
                assert_eq!(c_string(&b.id_raw), want, "{r}");
            } else {
                assert_eq!(b.id_raw.to_vec(), want, "{r}");
            }
        }
        OdidMessage::Location(l) => {
            assert_eq!(l.status.code() as u64, u(r, "status"), "{r}");
            assert_eq!(l.height_ref.code() as u64, u(r, "height_type"), "{r}");
            let (dir, sh, sv) = (f(r, "direction"), f(r, "speed_h"), f(r, "speed_v"));
            same("track", l.track_deg.map(f64::from), dir, dir <= 360.0, 1e-3, r);
            same("speed", l.speed_mps.map(f64::from), sh, sh <= 254.25, 1e-3, r);
            same("vspeed", l.vspeed_mps.map(f64::from), sv, sv.abs() <= 62.0, 1e-3, r);
            let (lat, lon) = (f(r, "lat"), f(r, "lon"));
            let on_globe = !(lat == 0.0 && lon == 0.0) && lat.abs() <= 90.0 && lon.abs() <= 180.0;
            same("lat", l.lat, lat, on_globe, 1e-9, r);
            same("lon", l.lon, lon, on_globe, 1e-9, r);
            for (what, got, key) in
                [("alt_baro", l.alt_baro_m, "alt_baro"), ("alt_geo", l.alt_geo_m, "alt_geo"), ("height", l.height_m, "height")]
            {
                same(what, got.map(f64::from), f(r, key), f(r, key) != -1000.0, 1e-3, r);
            }
            assert_eq!(
                (l.h_acc as u64, l.v_acc as u64, l.baro_acc as u64, l.speed_acc as u64),
                (u(r, "h_acc"), u(r, "v_acc"), u(r, "baro_acc"), u(r, "speed_acc")),
                "{r}"
            );
            let ts_acc = u(r, "ts_acc") as f64 * 0.1;
            same("ts_acc", l.timestamp_acc_s.map(f64::from), ts_acc, ts_acc != 0.0, 1e-3, r);
            let ts = f(r, "timestamp");
            same("timestamp", l.timestamp_s.map(f64::from), ts, ts <= 3600.0, 0.051, r);
        }
        OdidMessage::Auth(a) => {
            // The reference refuses pages whose page-0 header is inconsistent;
            // xng-odid still exposes them, so only accepted pages compare.
            if r["ok"] == 1 {
                assert_eq!((a.auth_type.code() as u64, a.page as u64), (u(r, "auth_type"), u(r, "page")), "{r}");
                assert_eq!(a.data, unhex(r["data"].as_str().unwrap()), "{r}");
                if a.page == 0 {
                    assert_eq!(a.last_page.map(u64::from), Some(u(r, "last_page")), "{r}");
                    assert_eq!(a.length.map(u64::from), Some(u(r, "length")), "{r}");
                    assert_eq!(a.timestamp.map(u64::from), Some(u(r, "timestamp")), "{r}");
                }
            }
        }
        OdidMessage::SelfId(s) => {
            assert_eq!(s.desc_type.code() as u64, u(r, "desc_type"), "{r}");
            assert_eq!(c_string(&raw[2..25]), unhex(r["desc"].as_str().unwrap()), "{r}");
        }
        OdidMessage::System(y) => {
            assert_eq!(y.operator_location_type.code() as u64, u(r, "operator_location_type"), "{r}");
            assert_eq!(y.classification_type.code() as u64, u(r, "classification_type"), "{r}");
            let (lat, lon) = (f(r, "operator_lat"), f(r, "operator_lon"));
            let on_globe = !(lat == 0.0 && lon == 0.0) && lat.abs() <= 90.0 && lon.abs() <= 180.0;
            same("operator_lat", y.operator_lat, lat, on_globe, 1e-9, r);
            same("operator_lon", y.operator_lon, lon, on_globe, 1e-9, r);
            assert_eq!((y.area_count as u64, y.area_radius_m as u64), (u(r, "area_count"), u(r, "area_radius")), "{r}");
            for (what, got, key) in [
                ("area_ceiling", y.area_ceiling_m, "area_ceiling"),
                ("area_floor", y.area_floor_m, "area_floor"),
                ("operator_alt_geo", y.operator_alt_geo_m, "operator_alt_geo"),
            ] {
                same(what, got.map(f64::from), f(r, key), f(r, key) != -1000.0, 1e-3, r);
            }
            assert_eq!((y.category_eu.code() as u64, y.class_eu.code() as u64), (u(r, "category_eu"), u(r, "class_eu")), "{r}");
            assert_eq!(y.timestamp.unwrap_or(0) as u64, u(r, "timestamp"), "{r}");
        }
        OdidMessage::OperatorId(o) => {
            assert_eq!(o.id_type.code() as u64, u(r, "id_type"), "{r}");
            assert_eq!(c_string(&raw[2..22]), unhex(r["operator_id"].as_str().unwrap()), "{r}");
        }
    }
}

#[test]
fn matches_the_reference_decoder() {
    // The durable copy lives in xng-corpus (`XNG_CORPUS=/path/to/xng-corpus`);
    // a freshly generated file next to the generator is used otherwise.
    let local = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle/corpus.jsonl").to_string();
    let candidates: Vec<String> = std::env::var("XNG_CORPUS")
        .ok()
        .map(|root| format!("{root}/drone/odid/corpus.jsonl"))
        .into_iter()
        .chain([local])
        .collect();
    let Some(corpus) = candidates.iter().find_map(|p| std::fs::read_to_string(p).ok()) else {
        eprintln!("SKIPPED: no corpus at {candidates:?} (see tests/oracle/README.md); nothing was compared");
        return;
    };
    let (mut singles, mut packs) = (0, 0);
    for line in corpus.lines().filter(|l| !l.trim().is_empty()) {
        let r: Value = serde_json::from_str(line).expect("corpus line is JSON");
        let raw = unhex(r["hex"].as_str().unwrap());
        if r["type"] == "pack" {
            let members = r["members"].as_array().unwrap();
            let msgs = parse_messages(&raw).unwrap_or_else(|e| panic!("{e}: {r}"));
            assert_eq!(msgs.len(), members.len(), "{r}");
            for (i, (m, want)) in msgs.iter().zip(members).enumerate() {
                compare(m, &raw[3 + 25 * i..3 + 25 * (i + 1)], want);
            }
            packs += 1;
        } else {
            let msg = parse_message(&raw).unwrap_or_else(|e| panic!("{e}: {r}"));
            compare(&msg, &raw, &r);
            singles += 1;
        }
    }
    assert!(singles >= 600 && packs >= 20, "corpus too small: {singles} messages, {packs} packs");
}
