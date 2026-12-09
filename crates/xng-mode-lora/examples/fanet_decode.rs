//! Decode a FANET frame log to JSON lines, for corpus comparison with other
//! decoders.
//!
//! Reads stdin: one frame per line, either hex bytes (the LoRa payload as
//! received) or a `#FNF` report from a FANET serial module / ground station
//! (Skytraxx module, GXAirCom). Lines starting with `{` are corpus entries
//! (`{"hex": ...}`). Everything else is skipped and counted.
//!
//! ```sh
//! cargo run -p xng-mode-lora --example fanet_decode < station.log > xng.jsonl
//! ```

use std::io::{BufRead, Write};
use xng_mode_lora::fanet;

fn main() {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    let (mut ok, mut skipped) = (0u64, 0u64);
    for line in stdin.lock().lines().map_while(Result::ok) {
        let line = line.trim().to_string();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let frame = if line.starts_with('{') {
            serde_json::from_str::<serde_json::Value>(&line)
                .ok()
                .and_then(|v| v.get("hex").and_then(|h| h.as_str()).and_then(fanet::frame_from_line))
        } else {
            fanet::frame_from_line(&line)
        };
        match frame.as_deref().and_then(fanet::decode) {
            Some(d) => {
                ok += 1;
                let hex: String = frame.unwrap().iter().map(|b| format!("{b:02x}")).collect();
                let _ = writeln!(out, "{}", serde_json::json!({ "hex": hex, "kind": d.kind, "details": d.details }));
            }
            None => skipped += 1,
        }
    }
    eprintln!("fanet_decode: {ok} frames decoded, {skipped} lines skipped");
}
