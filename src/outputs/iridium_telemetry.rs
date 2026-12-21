//! Only decoded channel metadata goes on this stream. Never serialize the
//! whole Message: it can include raw frames, subscriber IDs and user content.
use serde_json::{json, Value};
use xng_types::{Message, MessageBody, Mode};

fn numbers(item: &Value, keys: &str) -> Value {
    let mut out = json!({});
    for key in keys.split_whitespace() {
        if let Some(n) = item.get(key).filter(|n| n.is_number()) {
            out[key] = n.clone();
        }
    }
    out
}

fn project(kind: &str, details: &Value) -> Option<Value> {
    let d = details.as_object()?;
    // The outer flag alone is insufficient: non-ACARS frames may have
    // independent integrity checks, especially IDA fragments.
    for key in ["crc_ok", "header_cs_ok", "cs_ok", "acars_ok"] {
        if d.get(key).is_some_and(|v| !v.is_null() && v != true) {
            return None;
        }
    }
    let keys = match kind {
        "ring-alert" => "sat beam x y z lat lon alt_km ra_interval timeslot epi bc_sub_band pages_complete bch_corrected satellite_dist_km",
        "broadcast" if !d.contains_key("block_trailer") => "bc_type sat beam slot sv_blocking acq_classes acq_sub_band acq_channels info_type max_uplink_pwr iri_time iri_time_unix tmsi_expiry tmsi_expiry_unix bch_corrected",
        "itl" if d.contains_key("version") => "version plane",
        "ida" if d.get("crc_ok") == Some(&Value::Bool(true)) => "cont ctr len crc_ok bch_corrected",
        "msg" => "block frame",
        "sbd" => "msg_count packets backlog time_unix",
        "voice" => "payload_bits rs_corrected",
        "ip-data" => "payload_bits ip_type_code header_cs_ok",
        "sync" => "payload_bits sync_errors sync_idle",
        "u3" => "frame_ft payload_bits cs_ok rs_corrected",
        "lcw" | "u6" => "frame_ft payload_bits",
        "gsm" | "mt-position" | "msg-complete" => "",
        _ => return None,
    };
    let mut out = json!({});
    for key in keys.split_whitespace() {
        if let Some(v) = d.get(key).filter(|v| v.is_number() || v.is_boolean()) {
            out[key] = v.clone();
        }
    }
    for (field, count) in [("pages", "page_count"), ("assignments", "assignment_count")] {
        if let Some(items) = d.get(field).and_then(Value::as_array) {
            out[count] = json!(items.len());
        }
    }
    if kind == "itl" {
        for key in ["msg", "msg_types"] {
            if let Some(a) = d.get(key).and_then(Value::as_array) {
                if a.len() == 4
                    && a.iter()
                        .all(|x| x.is_null() || x.as_u64().is_some_and(|n| n < 128))
                {
                    out[key] = json!(a);
                }
            }
        }
    }
    // Broadcast grants may contain terminal references or unknown bits.
    // Keep channel geometry, service and satellite coordinates only.
    if kind == "broadcast" {
        if let Some(items) = d.get("assignments").and_then(Value::as_array) {
            let grants: Vec<_> = items.iter().take(4).map(|item| {
                let mut grant = numbers(item, "type subtype timeslot uplink_sub_band downlink_sub_band channel dtoa dfoa dfoa_hz next_dtoa next_dfoa_hz x y z");
                if let Some(channels) = item.get("dbcch").and_then(Value::as_array) {
                    grant["dbcch"] = Value::Array(channels.iter().take(2).map(|ch| numbers(ch, "timeslot sub_band channel service")).collect());
                }
                grant
            }).collect();
            out["assignments"] = Value::Array(grants);
        }
    }
    let labels = match kind {
        "ring-alert" => "satellite",
        "voice" => "voice_type",
        "u3" => "u3_type",
        "gsm" => "protocol tmin",
        "msg" => "group",
        "sbd" => "type",
        "itl" => "sat msg_type",
        _ => "",
    };
    for key in labels.split_whitespace() {
        if let Some(s) = d.get(key).and_then(Value::as_str) {
            if !s.is_empty()
                && s.len() <= 48
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" -_./()[]".contains(&b))
            {
                out[key] = json!(s);
            }
        }
    }
    Some(out)
}

pub(super) fn payload(msg: &Message, station: &str, uuid: Option<&str>) -> Option<Vec<u8>> {
    if msg.mode != Mode::Iridium || !msg.decode.crc_ok {
        return None;
    }
    let MessageBody::Iridium { kind, details } = &msg.body else {
        return None;
    };
    let fields = project(kind, details)?;
    serde_json::to_vec(&json!({
        "v":1,"station_id":station,"station_uuid":uuid,"message":{
            "mode":"iridium","timestamp":msg.timestamp,"frequency_hz":msg.frequency_hz,
            "signal":{"rssi_db":msg.signal.rssi_db,"snr_db":msg.signal.snr_db},
            "decode":{"crc_ok":true},"source":{"app":msg.source.app},
            "body":{"type":"iridium","kind":kind,"details":fields}
        }
    }))
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn channel_records_never_serialize_local_payloads() {
        let mut m: Message = serde_json::from_value(json!({
            "mode":"iridium","timestamp":"2026-12-02T07:50:00Z","frequency_hz":1626270000,
            "signal":{"rssi_db":-41.0},"decode":{"crc_ok":true},"raw":"deadbeef",
            "body":{"type":"iridium","kind":"ring-alert","details":{}},
            "source":{"app":{"name":"xng","version":"test"},"station":{"ident":"LOCAL","id":"00000000-0000-0000-0000-000000000000"}}
        })).unwrap();
        for kind in [
            "ring-alert",
            "broadcast",
            "itl",
            "ida",
            "msg",
            "msg-complete",
            "sbd",
            "voice",
            "ip-data",
            "gsm",
            "sync",
            "lcw",
            "u3",
            "u6",
            "mt-position",
        ] {
            m.body = MessageBody::Iridium {
                kind: kind.into(),
                details: json!({"version":1,"crc_ok":true,"sat":13,"payload_text":"private","imei":"private","data_hex":"private"}),
            };
            let bytes =
                payload(&m, "XX-TEST", Some("0f8fad5b-d9cb-469f-a165-70867728950e")).unwrap();
            let v: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(v["station_id"], "XX-TEST");
            assert_eq!(v["station_uuid"], "0f8fad5b-d9cb-469f-a165-70867728950e");
            assert_eq!(v["message"]["body"]["kind"], kind);
            assert!(!v.to_string().contains("private"));
            assert!(v["message"].get("raw").is_none());
        }
        m.decode.crc_ok = false;
        assert!(payload(&m, "XX-TEST", None).is_none());
    }

    #[test]
    fn broadcast_preserves_coordinates_without_raw_bits() {
        let input = json!({"assignments":[{"type":7,"subtype":4,"x":12,"y":1,"z":-4,"raw":"abcd","random_id":33}]});
        assert_eq!(
            project("broadcast", &input),
            Some(
                json!({"assignment_count":1,"assignments":[{"type":7,"subtype":4,"x":12,"y":1,"z":-4}]})
            )
        );
    }
    #[test]
    fn filters_bad_frames_and_private_data() {
        assert!(project("ida", &json!({"crc_ok":false})).is_none());
        assert!(project("ida", &json!({})).is_none());
        assert!(project("broadcast", &json!({"block_trailer":"SHORT"})).is_none());
        assert!(project("itl", &json!({"payload_bits":32})).is_none());
        assert!(project("future", &json!({})).is_none());
        assert_eq!(
            project(
                "ring-alert",
                &json!({"sat":12,"pages":[{"tmsi":42}],"text":"private"})
            ),
            Some(json!({"sat":12,"page_count":1}))
        );
        assert_eq!(
            project("mt-position", &json!({"lat":22,"lon":33,"imei":"private"})),
            Some(json!({}))
        );
        assert_eq!(
            project("ida", &json!({"crc_ok":true,"len":9,"data_hex":"private"})),
            Some(json!({"crc_ok":true,"len":9}))
        );
    }
}
