//! The normalized xng message for a Remote ID frame.

use crate::fields::*;
use crate::{DroneState, Frame, OdidMessage};
use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// `protocol` of the [`MessageBody::Drone`] this crate produces.
pub const PROTOCOL: &str = "open_drone_id";

fn put<T: serde::Serialize>(o: &mut Map<String, Value>, key: &str, v: Option<T>) {
    if let Some(v) = v {
        o.insert(key.into(), json!(v));
    }
}

/// Build the normalized message for one received frame.
///
/// `state` is the transmitter's aggregate from [`crate::Tracker::update`].
/// The details follow the common drone schema (`xng_types::drone`):
/// identity and operator come from the aggregate, so a frame that carried
/// only a position still names its aircraft, while position and motion are
/// taken from this frame alone and never repeated from an older one. The
/// `odid` object holds exactly the messages this frame carried.
///
/// `mode` is the transport's mode, `raw` the frame bytes it wants preserved.
#[allow(clippy::too_many_arguments)]
pub fn to_message(
    mode: Mode,
    frame: &Frame,
    state: &DroneState,
    timestamp: DateTime<Utc>,
    frequency_hz: u64,
    rssi_db: Option<f32>,
    raw: Option<Vec<u8>>,
    source: Provenance,
) -> Message {
    let mut d = Map::new();
    let sender = frame.sender_str();
    let id = state.uas_id().map(str::to_string).or_else(|| sender.clone()).unwrap_or_else(|| "unknown".into());
    d.insert("id".into(), json!(id));
    d.insert("transport".into(), json!(frame.transport.as_str()));
    put(&mut d, "sender", sender);
    put(&mut d, "counter", frame.counter);
    put(&mut d, "serial", state.serial());
    put(&mut d, "manufacturer_code", state.basic_ids.iter().find_map(|b| b.manufacturer_code.as_deref()));
    put(&mut d, "ua_type", state.ua_type());
    put(&mut d, "description", state.self_id.as_ref().map(|s| s.text.as_str()).filter(|t| !t.is_empty()));

    // Position and motion: this frame only.
    let location = frame.messages.iter().rev().find_map(|m| match m {
        OdidMessage::Location(l) => Some(l),
        _ => None,
    });
    if let Some(l) = location {
        d.insert("status".into(), json!(l.status));
        put(&mut d, "lat", l.lat);
        put(&mut d, "lon", l.lon);
        put(&mut d, "alt_geo_m", l.alt_geo_m);
        put(&mut d, "alt_baro_m", l.alt_baro_m);
        put(&mut d, "height_m", l.height_m);
        d.insert("height_ref".into(), json!(l.height_ref));
        put(&mut d, "speed_mps", l.speed_mps);
        put(&mut d, "vspeed_mps", l.vspeed_mps);
        put(&mut d, "track_deg", l.track_deg);
        put(&mut d, "h_acc_m", l.h_acc_m);
        put(&mut d, "fix_time", l.fix_time(timestamp).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)));
    }

    let mut op = Map::new();
    put(&mut op, "id", state.operator_id.as_ref().map(|o| o.id.as_str()).filter(|t| !t.is_empty()));
    if let Some(s) = &state.system {
        put(&mut op, "lat", s.operator_lat);
        put(&mut op, "lon", s.operator_lon);
        put(&mut op, "alt_geo_m", s.operator_alt_geo_m);
        if s.operator_lat.is_some() {
            op.insert("location_type".into(), json!(s.operator_location_type));
        }
        if s.classification_type == ClassificationType::Eu {
            d.insert("category_eu".into(), json!(s.category_eu));
            d.insert("class_eu".into(), json!(s.class_eu));
        }
        if s.area_count > 1 {
            d.insert("area_count".into(), json!(s.area_count));
            d.insert("area_radius_m".into(), json!(s.area_radius_m));
        }
    }
    if !op.is_empty() {
        d.insert("operator".into(), Value::Object(op));
    }

    // Emergency is a state of the aircraft, so it comes from the aggregate
    // and is stated either way once there is something to judge it by: a
    // consumer merging messages must see it end as well as begin.
    if state.location.is_some() || state.self_id.is_some() {
        let emergency = state.location.as_ref().is_some_and(|l| l.status == Status::Emergency)
            || state.self_id.as_ref().is_some_and(|s| s.desc_type == DescType::Emergency);
        d.insert("emergency".into(), json!(emergency));
    }
    if !state.anomalies.is_empty() {
        d.insert("anomalies".into(), json!(state.anomalies));
    }
    if let Some(a) = state.auth() {
        d.insert("auth".into(), json!(a));
    }

    // Exactly what this frame carried, grouped by message type.
    let mut odid = Map::new();
    for m in &frame.messages {
        let name = m.type_name();
        let mut v = json!(m);
        if let Some(o) = v.as_object_mut() {
            o.remove("type");
        }
        match m {
            // Several Basic IDs and several auth pages fit one pack.
            OdidMessage::BasicId(_) | OdidMessage::Auth(_) => {
                let list = odid.entry(name).or_insert_with(|| json!([]));
                list.as_array_mut().expect("array").push(v);
            }
            _ => {
                odid.insert(name.into(), v);
            }
        }
    }
    d.insert("odid".into(), Value::Object(odid));

    let kind = match frame.messages.as_slice() {
        [one] => one.type_name(),
        _ => "pack",
    };
    Message {
        mode,
        timestamp,
        frequency_hz,
        signal: SignalQuality { rssi_db, ..Default::default() },
        // The transports only hand over frames whose link CRC passed.
        decode: DecodeQuality { crc_ok: true, ..Default::default() },
        body: MessageBody::Drone { protocol: PROTOCOL.into(), kind: kind.into(), details: Value::Object(d) },
        raw,
        source,
    }
}
