//! Decode the NAN frames of a pcap capture.
//!
//! ```text
//! cargo run -p xng-mode-rid-nan --example nan_pcap -- capture.pcap
//! cargo run -p xng-mode-rid-nan --example nan_pcap -- --tsv capture.pcap
//! ```
//!
//! The default output is one JSON object per NAN frame. `--tsv` prints the
//! tab-separated columns that `bench/rid-nan/tshark-ref.sh` produces from
//! tshark for the same capture, so the two can be compared with `diff`:
//!
//! ```text
//! number subtype sa da bssid service_ids instance_ids sc service_info sdea_ctr update_indicator master_preference
//! ```
//!
//! Two more modes serve `bench/rid-nan/compare.sh`: `--frames` prints
//! every frame of the capture as `number hex-mpdu` (the input of the
//! reference receiver harness), and `--rid` prints `number 1 sender` for
//! each frame whose Remote ID payload xng hands on.

#[path = "../tests/support/mod.rs"]
mod support;

use xng_mode_rid_nan::{link_json, mac_string, pack, parse_mpdu, CounterTracker, RxInfo};

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn main() {
    let (mut tsv, mut dump, mut rid_only) = (false, false, false);
    let mut path = None;
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "--tsv" => tsv = true,
            "--frames" => dump = true,
            "--rid" => rid_only = true,
            _ => path = Some(a),
        }
    }
    let Some(path) = path else {
        eprintln!("usage: nan_pcap [--tsv | --frames | --rid] capture.pcap");
        std::process::exit(2);
    };
    let data = std::fs::read(&path).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(1);
    });
    let frames = support::read_pcap(&data).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(1);
    });
    let mut counters = CounterTracker::new();
    for f in &frames {
        if dump {
            println!("{} {}", f.number, hex(&f.mpdu));
            continue;
        }
        let Ok((hdr, nan)) = parse_mpdu(&f.mpdu) else { continue };
        if rid_only {
            if nan.remote_id().is_some() {
                println!("{}\t1\t{}", f.number, mac_string(&hdr.addr2));
            }
            continue;
        }
        let rx = RxInfo { frequency_hz: f.frequency_hz, rate_kbps: f.rate_kbps };
        if tsv {
            println!("{}", support::tsv_line(f.number, &hdr, &nan));
            continue;
        }
        let mut o = serde_json::json!({
            "number": f.number,
            "time": f.ts_sec as f64 + f.ts_frac as f64 / 1e6,
            "sender": mac_string(&hdr.addr2),
            "link": link_json(&hdr, &nan, &rx),
        });
        if let Some(s) = f.signal_dbm {
            o["rssi_dbm"] = s.into();
        }
        if let Some(rid) = nan.remote_id() {
            o["counter"] = rid.message_counter.into();
            o["counter_event"] =
                format!("{:?}", counters.observe(hdr.addr2, rid.message_counter)).into();
            o["odid"] = hex(rid.odid).into();
            if let Ok(s) = pack::summarize(rid.odid) {
                o["pack"] = serde_json::json!({
                    "version": s.version,
                    "messages": s.types.iter().map(|t| pack::type_name(*t)).collect::<Vec<_>>(),
                });
            }
        }
        println!("{o}");
    }
}
