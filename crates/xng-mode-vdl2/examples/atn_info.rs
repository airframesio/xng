//! Decode ATN I-frame information fields given as hex, one per line (the
//! form vdlm2dec prints), and print xng's decode as JSON. Each packet is
//! tried as a downlink and as an uplink; the direction whose application
//! decodes wins.
//!
//! ```text
//! cargo run -p xng-mode-vdl2 --example atn_info < packets.hex
//! ```

use std::io::BufRead;

use serde_json::{json, Value};
use xng_mode_vdl2::AvlcDecoder;

fn find_app(v: &Value) -> Option<&Value> {
    match v {
        Value::Object(m) => m.get("app").or_else(|| m.values().find_map(find_app)),
        _ => None,
    }
}

fn main() {
    for (i, line) in std::io::stdin().lock().lines().enumerate() {
        let line = line.expect("read stdin");
        let hex = line.split_whitespace().last().unwrap_or("");
        let info: Vec<u8> = (0..hex.len() / 2)
            .filter_map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).ok())
            .collect();
        let mut best = Value::Null;
        for air in [true, false] {
            let mut dec = AvlcDecoder::new();
            let Some(v) = dec.decode_atn_info(&info, Some(air), "A", "G", i as f64) else {
                continue;
            };
            let decoded = find_app(&v).is_some();
            if best.is_null() || decoded {
                best = json!({ "direction": if air { "downlink" } else { "uplink" }, "atn": v });
            }
            if decoded {
                break;
            }
        }
        println!("{best}");
    }
}
