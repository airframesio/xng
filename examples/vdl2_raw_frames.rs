//! Decode AVLC frames given as hex lines (addresses through FCS, the octets
//! dumpvdl2 keeps in `--raw-frames-file`) and print each one as the
//! dumpvdl2-shaped JSON xng feeds to Airframes, one object per line (`null`
//! when xng would not feed the frame). Used to compare xng with dumpvdl2:
//!
//! ```text
//! cargo run --example vdl2_raw_frames < frames.hex > xng.jsonl
//! ```

use std::io::BufRead;

use xng::outputs::dumpvdl2_json::format_dumpvdl2;
use xng_mode_vdl2::AvlcDecoder;

fn main() {
    let source = xng_types::Provenance {
        station: xng_types::StationIdentity::new("XX-TEST"),
        app: xng_types::AppInfo::xng(),
        sdr: None,
        channel: None,
    };
    let mut dec = AvlcDecoder::new();
    let stdin = std::io::stdin();
    for (i, line) in stdin.lock().lines().enumerate() {
        let line = line.expect("read stdin");
        let hex = line.split_whitespace().last().unwrap_or("");
        let octets: Vec<u8> = (0..hex.len() / 2)
            .filter_map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).ok())
            .collect();
        let out = dec.decode_octets(&octets, i as f64).and_then(|f| {
            if std::env::var_os("XNG_DEBUG").is_some() {
                eprintln!("{}", f.atn.clone().unwrap_or_default());
            }
            let msg = xng_mode_vdl2::to_message(&f, 136_975_000, -20.0, source.clone());
            format_dumpvdl2(&msg, Some("XX-TEST"))
        });
        println!("{}", out.unwrap_or(serde_json::Value::Null));
    }
}
