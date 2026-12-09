//! Every vector of the amsa-code/fgb-decoder compliance kit (Apache-2.0,
//! vendored in `testdata/amsa-compliance-kit`, `<HEX>.json` = the reference
//! decoder's output for that hex): the beacon ID, country, protocol, message
//! type, serial number and position must match.
use std::fs;

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

#[test]
fn every_compliance_kit_vector_matches() {
    let dir = format!("{}/tests/testdata/amsa-compliance-kit", env!("CARGO_MANIFEST_DIR"));
    let (mut total, mut ok) = (0, 0);
    let mut fields = std::collections::BTreeMap::<&str, (u32, u32)>::new();
    let mut entries: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
    entries.sort_by_key(|e| e.path());
    for e in entries {
        let p = e.path();
        let Some(hex) = p.file_stem().and_then(|s| s.to_str()) else { continue };
        let Ok(text) = fs::read_to_string(&p) else { continue };
        let Ok(want) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        total += 1;
        let got = match xng_mode_sarsat::decode_hex(hex) {
            Ok(b) => b,
            Err(_) => {
                println!("{hex}: decode error");
                continue;
            }
        };
        let mut all = true;
        let mut check = |name: &'static str, good: bool| {
            let f = fields.entry(name).or_default();
            f.0 += 1;
            if good {
                f.1 += 1;
            } else {
                all = false;
            }
        };
        if let Some(v) = want.get("hexId").and_then(|v| v.as_str()) {
            check("hex_id", got.hex_id == v);
        }
        if let Some(v) = want.get("countryCode").and_then(|v| v.as_u64()) {
            check("country_code", got.country_code as u64 == v);
        }
        if let Some(v) = want.get("protocolType").and_then(|v| v.as_str()) {
            check("protocol_type", got.protocol_type == v);
        }
        if let Some(v) = want.get("messageType").and_then(|v| v.as_str()) {
            check("message_type", got.message_type == v);
        }
        if let Some(v) = want.get("beaconSerialNumber").and_then(|v| v.as_u64()) {
            check("serial", got.beacon_serial_number.map(|s| s as u64) == Some(v));
        }
        if let (Some(la), Some(lo)) = (want.get("latitude").and_then(|v| v.as_f64()), want.get("longitude").and_then(|v| v.as_f64())) {
            let p = got.position.or(got.coarse_position);
            check("position", p.is_some_and(|p| close(p.latitude, la) && close(p.longitude, lo)));
        }
        if all {
            ok += 1;
        } else {
            println!("{hex}: mismatch ({} / {} / {})", got.message_type, got.protocol_type, got.hex_id);
        }
    }
    println!("vectors fully matching: {ok}/{total}");
    for (k, (n, g)) in &fields {
        println!("  {k}: {g}/{n}");
    }
    assert_eq!(total, 114, "the kit has 114 vectors");
    assert_eq!(ok, total, "every vector must match the reference decoder");
}
