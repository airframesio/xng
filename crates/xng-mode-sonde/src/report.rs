//! The message shape every sonde type emits (see the crate docs).
//!
//! `MessageBody::Sonde { kind, details }`: `kind` is the lowercase family
//! (`rs41`, `dfm`, `m10`, `m20`, `imet4`, `imet54`, `lms6`, `mrz`, `mts01`,
//! ...); `details` carries the keys below, leaving out anything the frame
//! does not give. RS41 has used the same names since it shipped, so readers
//! (payload summary, map, uploads) handle every type alike.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value};
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// GPS fix in the shared shape (`details.gps_pos`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct GpsFix {
    pub lat: f64,
    pub lon: f64,
    /// Altitude in meters as the sonde sends it (see `alt_ref`).
    pub alt_m: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub course_deg: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub climb_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub num_sv: Option<u32>,
    /// `ellipsoid` or `msl`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt_ref: Option<&'static str>,
}

/// One decoded sonde report in the shared shape.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SondeReport {
    /// Lowercase family, the message `kind`.
    #[serde(skip)]
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_num: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gps_pos: Option<GpsFix>,
    /// Frame time in UTC, serialized as ISO 8601 (`...T07:20:01.000Z`).
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "ser_time")]
    pub datetime: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_v: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp_c: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub humidity_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pressure_hpa: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted: Option<bool>,
    /// Auxiliary instrument packets (ozone sondes and the like).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub xdata: Vec<crate::xdata::XdataPacket>,
    /// Type-specific fields, emitted under `details.<kind>`.
    #[serde(skip)]
    pub extra: Option<Value>,
    /// All FEC / checksums passed.
    #[serde(skip)]
    pub crc_ok: bool,
    /// Bits or bytes the FEC corrected.
    #[serde(skip)]
    pub fec_corrected: u32,
    /// Frame bytes after FEC.
    #[serde(skip)]
    pub raw: Vec<u8>,
}

fn ser_time<S: serde::Serializer>(t: &Option<DateTime<Utc>>, s: S) -> Result<S::Ok, S::Error> {
    match t {
        Some(t) => s.serialize_str(&t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()),
        None => s.serialize_none(),
    }
}

impl SondeReport {
    /// `details` JSON: the shared keys plus `<kind>: {type-specific}`.
    pub fn details(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_else(|_| Value::Object(Map::new()));
        if let (Some(extra), Value::Object(m)) = (&self.extra, &mut v) {
            m.insert(self.kind.to_string(), extra.clone());
        }
        v
    }

    /// The normalized xng message.
    pub fn to_message(&self, frequency_hz: u64, level_dbfs: f32, source: Provenance) -> Message {
        Message {
            mode: Mode::Sonde,
            timestamp: Utc::now(),
            frequency_hz,
            signal: SignalQuality {
                rssi_db: Some(level_dbfs),
                ..Default::default()
            },
            decode: DecodeQuality {
                crc_ok: self.crc_ok,
                fec_corrected: Some(self.fec_corrected),
                errors: None,
            },
            body: MessageBody::Sonde {
                kind: self.kind.to_string(),
                details: self.details(),
            },
            raw: if self.raw.is_empty() {
                None
            } else {
                Some(self.raw.clone())
            },
            source,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;

    #[test]
    fn details_use_shared_keys_and_skip_unknowns() {
        let r = SondeReport {
            kind: "dfm",
            serial: Some("637797".into()),
            subtype: Some("DFM09".into()),
            frame_num: Some(12),
            gps_pos: Some(GpsFix {
                lat: 1.5,
                lon: 2.5,
                alt_m: 100.0,
                num_sv: Some(8),
                alt_ref: Some("ellipsoid"),
                ..Default::default()
            }),
            datetime: Utc.with_ymd_and_hms(2026, 12, 2, 7, 20, 1).single(),
            extra: Some(json!({"posmode": 2})),
            ..Default::default()
        };
        assert_eq!(
            r.details(),
            json!({
                "serial": "637797", "subtype": "DFM09", "frame_num": 12,
                "gps_pos": {"lat": 1.5, "lon": 2.5, "alt_m": 100.0, "num_sv": 8, "alt_ref": "ellipsoid"},
                "datetime": "2026-12-02T07:20:01.000Z",
                "dfm": {"posmode": 2}
            })
        );
    }
}
