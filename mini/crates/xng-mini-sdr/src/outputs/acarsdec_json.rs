//! acarsdec-compatible flat JSON output (the format the Airframes VHF ACARS
//! ingest accepts on feed.airframes.io:5550/UDP), sent as one datagram per
//! message.

use xng_types::{Message, MessageBody};

/// Render a normalized message in acarsdec's flat JSON shape. Returns `None`
/// for non-ACARS bodies. Uses the message's own (canonical) station ident.
pub fn format_acarsdec(msg: &Message) -> Option<serde_json::Value> {
    format_acarsdec_with_station(msg, None)
}

/// As [`format_acarsdec`], but stamp `station_id_override` as the `station_id`
/// field when given (the Airframes per-mode/per-session feed id), leaving the
/// message's own provenance ident untouched.
pub fn format_acarsdec_with_station(
    msg: &Message,
    station_id_override: Option<&str>,
) -> Option<serde_json::Value> {
    let MessageBody::Acars(a) = &msg.body else {
        return None;
    };
    // Feed only verified frames (acarsdec likewise emits only frames whose
    // CRC checks out, possibly after correction).
    if !msg.decode.crc_ok {
        return None;
    }
    let station_id = station_id_override.unwrap_or(msg.source.station.ident.as_str());
    let ts = msg.timestamp.timestamp() as f64 + msg.timestamp.timestamp_subsec_micros() as f64 / 1e6;
    let mut v = serde_json::json!({
        "app": { "name": "xng-mini", "ver": env!("CARGO_PKG_VERSION") },
        "timestamp": ts,
        "station_id": station_id,
        "channel": msg.source.channel.map(|c| c.index).unwrap_or(0),
        "freq": (msg.frequency_hz as f64 / 1e6 * 1000.0).round() / 1000.0,
        "level": msg.signal.rssi_db.map(|l| (l as f64 * 10.0).round() / 10.0).unwrap_or(0.0),
        "error": msg.decode.fec_corrected.unwrap_or(0) + msg.decode.errors.unwrap_or(0),
        "mode": a.mode.to_string(),
        "label": a.label,
        // acarsdec emits `false` for NAK, the ack character otherwise.
        "ack": a.ack.map(|c| serde_json::json!(c.to_string())).unwrap_or(serde_json::json!(false)),
    });
    let obj = v.as_object_mut().unwrap();
    // acarsdec's `noise` floor (dBFS) — now that the MSK demod tracks it
    // (ACARS-4.1). Omitted when not measured.
    if let Some(n) = msg.signal.noise_db {
        obj.insert("noise".into(), ((n as f64 * 10.0).round() / 10.0).into());
    }
    if let Some(b) = a.block_id {
        obj.insert("block_id".into(), b.to_string().into());
    }
    if let Some(t) = &a.tail {
        obj.insert("tail".into(), t.clone().into());
    }
    if let Some(f) = &a.flight {
        obj.insert("flight".into(), f.clone().into());
    }
    if let Some(m) = &a.msg_num {
        obj.insert("msgno".into(), m.clone().into());
    }
    if !a.text.is_empty() {
        obj.insert("text".into(), a.text.clone().into());
    }
    if !a.more_to_come {
        obj.insert("end".into(), true.into());
    }
    // Reassembly status, as acarsdec emits it (omitted when the message never
    // passed the reassembler).
    if let Some(s) = &a.assstat {
        obj.insert("assstat".into(), s.clone().into());
    }
    // H1/H2 sublabel + MFI and the decoded application layer (ADS-C, CPDLC,
    // OOOI, position, met...), matching acarsdec's `sublabel`/`mfi` fields and
    // its nested libacars envelope so aggregators get the full decode.
    if let Some(sl) = &a.sublabel {
        obj.insert("sublabel".into(), sl.clone().into());
    }
    if let Some(m) = &a.mfi {
        obj.insert("mfi".into(), m.clone().into());
    }
    if let Some(app) = &a.app {
        obj.insert("libacars".into(), app.clone());
    }
    Some(v)
}
