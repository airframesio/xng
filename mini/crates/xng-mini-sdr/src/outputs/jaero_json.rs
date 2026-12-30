//! JAERO JDUMP output: Inmarsat Aero ACARS in the nested JSON JAERO's
//! JDUMP feeder format, which the Airframes JAERO ingests take over UDP
//! (`feed.airframes.io:5571` for L-band, `:5561` for C-band).
//!
//! The AES/GES ids and the channel come from the transient `core.link` field
//! stashed by `xng_mode_aero::to_message`. P-channel bursts are sent by the
//! ground station (uplink); R- and T-channel bursts by the aircraft
//! (downlink). The ingest credits the feed by `station`, reads the receiver
//! time from `t` (Unix seconds plus microseconds) and the direction from
//! `isu.src.type`.

use serde_json::{json, Value};
use xng_types::{Message, MessageBody, Mode};

const AES: &str = "Aircraft Earth Station";
const GES: &str = "Ground Earth Station";

/// Render an Aero ACARS message as one JDUMP JSON object. `None` for other
/// bodies, other modes, failed CRCs and messages without the AES id.
pub fn format_jaero(msg: &Message, station: Option<&str>) -> Option<Value> {
    if !matches!(msg.mode, Mode::AeroL | Mode::AeroC) || !msg.decode.crc_ok {
        return None;
    }
    let MessageBody::Acars(core) = &msg.body else {
        return None;
    };
    let link = core.link.as_ref()?;
    let hex2 = |k: &str| {
        link.get(k)
            .and_then(Value::as_u64)
            .map(|v| format!("{v:02X}"))
    };
    let aes = json!({ "type": AES, "addr": link.get("aes_id")?.as_str()?.to_uppercase() });
    let ges = json!({ "type": GES, "addr": hex2("ges_id").unwrap_or_else(|| "00".into()) });
    let uplink = link.get("channel").and_then(Value::as_str) == Some("p-channel");
    let (src, dst) = if uplink { (ges, aes) } else { (aes, ges) };

    let mut acars = json!({
        "mode": core.mode.to_string(),
        "label": core.label,
        // JAERO prints the technical ack, or "!" for a NAK.
        "ack": core.ack.map(|c| c.to_string()).unwrap_or_else(|| "!".into()),
        "msg_text": core.text,
    });
    let a = acars.as_object_mut().unwrap();
    if let Some(t) = &core.tail {
        a.insert("reg".into(), json!(t));
    }
    if let Some(b) = core.block_id {
        a.insert("blk_id".into(), json!(b.to_string()));
    }
    if let Some(f) = &core.flight {
        a.insert("flight".into(), json!(f));
    }

    let mut isu = json!({ "src": src, "dst": dst, "acars": acars });
    for key in ["qno", "refno"] {
        if let Some(h) = hex2(key) {
            isu[key] = json!(h);
        }
    }
    let micros = msg.timestamp.timestamp_micros();
    let mut v = json!({
        "app": { "name": "xng", "ver": env!("CARGO_PKG_VERSION") },
        "t": { "sec": micros.div_euclid(1_000_000), "usec": micros.rem_euclid(1_000_000) },
        "isu": isu,
    });
    if let Some(st) = station {
        v["station"] = json!(st);
    }
    Some(v)
}
