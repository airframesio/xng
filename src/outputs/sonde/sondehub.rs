//! SondeHub uploads: decoded frames to `PUT /sondes/telemetry`, the station
//! to `PUT /listeners` (so it shows on the tracker map), and landing
//! predictions read back from `GET /predictions`. Built from SondeHub's
//! public v2 API description (api.v2.sondehub.org, swagger.yaml in
//! projecthorus/sondehub-infra). Off unless `[outputs.sonde.sondehub]` is
//! configured; SondeHub data is CC BY-SA and displays must credit it.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use xng_types::Message;

use super::frame::{sondehub_model, SondeFrame};
use super::predict::Prediction;
use super::SondeHubSettings;

pub const DEFAULT_URL: &str = "https://api.v2.sondehub.org";
/// Frames queued while SondeHub is unreachable (oldest dropped).
const QUEUE_MAX: usize = 10_000;
/// Frames per PUT.
const BATCH_MAX: usize = 1_000;
/// Frames whose sonde time is this far from the receive time are dropped
/// (a bad GPS week or a stale fix, which SondeHub would file in the wrong place).
const MAX_CLOCK_SKEW_S: i64 = 3_600;

fn software_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

fn user_agent() -> String {
    format!("xng-{}", software_version())
}

/// One telemetry object (`telemetry_format`), or `None` when SondeHub has
/// no name for the model, the sonde is encrypted, its id is xng's own, or
/// the time is off.
pub fn telemetry(f: &SondeFrame, s: &SondeHubSettings) -> Option<Value> {
    if f.encrypted || f.local_id {
        return None;
    }
    let (manufacturer, model) = sondehub_model(&f.kind, f.subtype.as_deref())?;
    if (f.time - f.received).num_seconds().abs() > MAX_CLOCK_SKEW_S {
        return None;
    }
    let (datetime, reference) = if model == "RS41" {
        let (native, reference) = f.rs41_clock?;
        (native, Some(reference))
    } else {
        (f.time, None)
    };
    let mut v = json!({
        "software_name": "xng",
        "software_version": software_version(),
        "uploader_callsign": s.callsign,
        "time_received": f.received.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string(),
        "manufacturer": manufacturer,
        "type": model,
        "serial": f.serial,
        // Frame counter; the GPS time stands in where a type has none.
        "frame": f.frame.unwrap_or(f.time.timestamp() as u64),
        "datetime": datetime.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string(),
        "lat": f.lat,
        "lon": f.lon,
        "alt": f.alt,
        "frequency": (f.freq_mhz * 1000.0).round() / 1000.0,
    });
    let o = v.as_object_mut().expect("object");
    if let Some(reference) = reference {
        o.insert("ref_datetime".into(), json!(reference));
    }
    let mut put = |k: &str, x: Option<f64>| {
        if let Some(x) = x {
            o.insert(k.into(), json!(x));
        }
    };
    put("vel_h", f.vel_h);
    put("vel_v", f.vel_v);
    put("heading", f.heading);
    put("batt", f.batt);
    put("temp", f.temp);
    put("humidity", f.humidity);
    put("pressure", f.pressure);
    put("snr", f.snr);
    put("rssi", f.rssi);
    if let Some(n) = f.sats {
        o.insert("sats".into(), json!(n));
    }
    if let Some(sub) = &f.subtype {
        o.insert("subtype".into(), json!(sub));
    }
    if let Some(x) = &f.xdata {
        o.insert("xdata".into(), json!(x));
    }
    if let (true, Some(p)) = (s.share_position, s.position) {
        o.insert("uploader_position".into(), json!(p));
    }
    if let Some(a) = &s.antenna {
        o.insert("uploader_antenna".into(), json!(a));
    }
    if s.dev {
        o.insert("dev".into(), json!("true"));
    }
    Some(v)
}

/// The station (`listener`) document.
pub fn listener(s: &SondeHubSettings) -> Value {
    let mut v = json!({
        "software_name": "xng",
        "software_version": software_version(),
        "uploader_callsign": s.callsign,
        "uploader_position": if s.share_position { json!(s.position) } else { Value::Null },
        "mobile": false,
    });
    if let Some(a) = &s.antenna {
        v["uploader_antenna"] = json!(a);
    }
    if let Some(r) = &s.radio {
        v["uploader_radio"] = json!(r);
    }
    if let Some(e) = &s.contact_email {
        v["uploader_contact_email"] = json!(e);
    }
    v
}

fn http_date(t: DateTime<Utc>) -> String {
    t.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

fn gzip(body: &[u8]) -> std::io::Result<Vec<u8>> {
    use std::io::Write;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(body)?;
    gz.finish()
}

fn put_json(agent: &ureq::Agent, url: &str, body: &Value, gzipped: bool) -> Result<(), String> {
    let bytes = body.to_string().into_bytes();
    let mut req = agent
        .put(url)
        .set("User-Agent", &user_agent())
        .set("Date", &http_date(Utc::now()))
        .set("Content-Type", "application/json");
    let payload = if gzipped {
        req = req.set("Content-Encoding", "gzip");
        gzip(&bytes).map_err(|e| e.to_string())?
    } else {
        bytes
    };
    match req.send_bytes(&payload) {
        Ok(_) => Ok(()),
        Err(ureq::Error::Status(code, r)) => Err(format!("HTTP {code}: {}", r.into_string().unwrap_or_default().chars().take(200).collect::<String>())),
        Err(e) => Err(e.to_string()),
    }
}

/// Read a `GET /predictions` answer for one sonde.
pub fn parse_prediction(body: &Value, serial: &str) -> Option<Prediction> {
    let item = body.as_array()?.iter().find(|p| p["vehicle"].as_str() == Some(serial))?;
    if item["landed"].as_i64() == Some(1) || item["landed"].as_bool() == Some(true) {
        return None;
    }
    // `data` is the Tawhiri predictor's JSON, as a string.
    let data: Value = match &item["data"] {
        Value::String(s) => serde_json::from_str(s).ok()?,
        v @ (Value::Array(_) | Value::Object(_)) => v.clone(),
        _ => return None,
    };
    let mut path = Vec::new();
    let mut last_time = None;
    let mut burst: Option<(f64, f64, f64)> = None;
    let stages: Vec<&Value> = match &data {
        Value::Object(o) if o.contains_key("prediction") => o["prediction"].as_array()?.iter().collect(),
        Value::Array(a) => a.iter().collect(),
        _ => return None,
    };
    for stage in stages {
        let traj: Vec<&Value> = match stage.get("trajectory") {
            Some(Value::Array(t)) => t.iter().collect(),
            _ => vec![stage],
        };
        for p in traj {
            let (Some(lat), Some(mut lon), Some(alt)) = (
                p.get("latitude").or(p.get("lat")).and_then(Value::as_f64),
                p.get("longitude").or(p.get("lon")).and_then(Value::as_f64),
                p.get("altitude").or(p.get("alt")).and_then(Value::as_f64),
            ) else {
                continue;
            };
            // Tawhiri gives longitudes 0-360.
            if lon > 180.0 {
                lon -= 360.0;
            }
            if burst.is_none_or(|b| alt > b.2) {
                burst = Some((lat, lon, alt));
            }
            path.push([lat, lon, alt.round()]);
            if let Some(t) = p.get("datetime").or(p.get("time")).and_then(Value::as_str) {
                last_time = DateTime::parse_from_rfc3339(t).ok().map(|t| t.with_timezone(&Utc));
            } else if let Some(t) = p.get("datetime").or(p.get("time")).and_then(Value::as_f64) {
                last_time = DateTime::from_timestamp(t as i64, 0);
            }
        }
    }
    let last = *path.last()?;
    let burst_alt = item["burst_altitude"].as_f64().or(burst.map(|b| b.2));
    let descending = item["descending"].as_i64() == Some(1) || item["descending"].as_bool() == Some(true);
    Some(Prediction {
        source: "sondehub".into(),
        made_at: item["time"]
            .as_str()
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&Utc))
            .unwrap_or_else(Utc::now),
        landing_lat: last[0],
        landing_lon: last[1],
        landing_alt: last[2],
        landing_time: last_time,
        burst_alt: (!descending).then_some(burst_alt).flatten(),
        burst_lat: (!descending).then_some(burst.map(|b| b.0)).flatten(),
        burst_lon: (!descending).then_some(burst.map(|b| b.1)).flatten(),
        descent_rate: item["descent_rate"].as_f64(),
        path,
    })
}

/// Upload frames and the station, and fetch predictions, until the bus closes.
pub async fn run(mut rx: broadcast::Receiver<Arc<Message>>, s: SondeHubSettings) {
    let base = s.url.trim_end_matches('/').to_string();
    tracing::info!(
        "sondehub: uploading as {} every {} s{}",
        s.callsign,
        s.upload_interval.as_secs(),
        if s.dev { " (dev: not stored)" } else { "" }
    );
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(20)).build();
    let mut queue: VecDeque<Value> = VecDeque::new();
    let mut last_frame: HashMap<String, u64> = HashMap::new();
    let mut dropped = 0u64;
    let mut uploaded = 0u64;
    let mut upload = tokio::time::interval(s.upload_interval);
    upload.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut station = tokio::time::interval(s.station_interval);
    station.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut predictions = tokio::time::interval(Duration::from_secs(60));
    predictions.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut closed = false;
    loop {
        tokio::select! {
            m = rx.recv(), if !closed => match m {
                Ok(m) => {
                    let Some(f) = SondeFrame::from_message(&m) else { continue };
                    // One copy of each frame (several channels can hear a sonde).
                    let frame = f.frame.unwrap_or(f.time.timestamp() as u64);
                    if last_frame.get(&f.serial) == Some(&frame) {
                        continue;
                    }
                    last_frame.insert(f.serial.clone(), frame);
                    if let Some(t) = telemetry(&f, &s) {
                        queue.push_back(t);
                        while queue.len() > QUEUE_MAX {
                            queue.pop_front();
                            dropped += 1;
                            if dropped.is_power_of_two() {
                                tracing::warn!("sondehub: {dropped} frame(s) dropped while unreachable");
                            }
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => tracing::warn!("sondehub: lagged, {n} message(s) skipped"),
                Err(broadcast::error::RecvError::Closed) => closed = true,
            },
            _ = upload.tick() => {
                while !queue.is_empty() {
                    let n = queue.len().min(BATCH_MAX);
                    let body = Value::Array(queue.iter().take(n).cloned().collect());
                    let (a, url) = (agent.clone(), format!("{base}/sondes/telemetry"));
                    match tokio::task::spawn_blocking(move || put_json(&a, &url, &body, true)).await {
                        Ok(Ok(())) => {
                            queue.drain(..n);
                            if uploaded == 0 {
                                tracing::info!("sondehub: first upload accepted ({n} frame(s))");
                            }
                            uploaded += n as u64;
                        }
                        Ok(Err(e)) => {
                            tracing::warn!("sondehub: telemetry upload failed ({} queued): {e}", queue.len());
                            break;
                        }
                        Err(e) => {
                            tracing::warn!("sondehub: upload task failed: {e}");
                            break;
                        }
                    }
                }
                if closed {
                    break;
                }
            }
            _ = station.tick(), if !closed => {
                let (a, url, body) = (agent.clone(), format!("{base}/listeners"), listener(&s));
                match tokio::task::spawn_blocking(move || put_json(&a, &url, &body, false)).await {
                    Ok(Ok(())) => tracing::debug!("sondehub: station position sent"),
                    Ok(Err(e)) => tracing::warn!("sondehub: station upload failed: {e}"),
                    Err(e) => tracing::warn!("sondehub: station task failed: {e}"),
                }
            }
            _ = predictions.tick(), if s.predictions && !closed => {
                let serials = super::tracker_lock().airborne_serials(Utc::now(), 300);
                for serial in serials {
                    let (a, url) = (agent.clone(), format!("{base}/predictions"));
                    let ser = serial.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        a.get(&url).set("User-Agent", &user_agent()).query("vehicles", &ser).call()
                            .map_err(|e| e.to_string())
                            .and_then(|r| r.into_string().map_err(|e| e.to_string()))
                            .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()))
                    }).await;
                    match res {
                        Ok(Ok(body)) => super::tracker_lock().set_sondehub_prediction(&serial, parse_prediction(&body, &serial)),
                        Ok(Err(e)) => tracing::debug!("sondehub: prediction for {serial}: {e}"),
                        Err(_) => {}
                    }
                }
            }
        }
    }
    if !queue.is_empty() {
        tracing::warn!("sondehub: {} frame(s) not uploaded at shutdown", queue.len());
    }
}

#[cfg(test)]
mod tests {
    use super::super::frame::tests::msg;
    use super::*;

    fn settings() -> SondeHubSettings {
        SondeHubSettings {
            callsign: "N0TEST".into(),
            position: Some([47.0, 8.0, 420.0]),
            share_position: true,
            antenna: Some("1/4 wave".into()),
            radio: None,
            contact_email: None,
            upload_interval: Duration::from_secs(15),
            station_interval: Duration::from_secs(3600),
            predictions: true,
            dev: false,
            url: DEFAULT_URL.into(),
        }
    }

    #[test]
    fn rs41_upload_preserves_native_clock_across_midnight() {
        let received = "2025-11-22T23:59:42.370Z".parse::<DateTime<Utc>>().unwrap();
        let mut m = msg("S1234567", received, 47.1, 8.2, 5000.0, 5.0);
        let upload = |m: &Message| {
            let f = SondeFrame::from_message(m).unwrap();
            assert_eq!(f.time, received);
            telemetry(&f, &settings())
        };
        let utc = upload(&m).unwrap();
        assert_eq!(utc["ref_datetime"], "UTC");
        assert_eq!(utc["datetime"], "2025-11-22T23:59:42.370000Z");
        let xng_types::MessageBody::Sonde { details, .. } = &mut m.body else { unreachable!() };
        details["datetime"] = Value::Null;
        assert!(upload(&m).is_none());
        for tow in [604_800_000, 370] {
            let xng_types::MessageBody::Sonde { details, .. } = &mut m.body else { unreachable!() };
            details["gps_time"] = json!({"week":2394,"tow_ms":tow});
            if tow == 604_800_000 {
                assert!(upload(&m).is_none());
            }
        }
        let gps = upload(&m).unwrap();
        assert_eq!(gps["ref_datetime"], "GPS");
        assert_eq!(gps["datetime"], "2025-11-23T00:00:00.370000Z");
        assert_eq!(gps["time_received"], utc["time_received"]);
    }

    #[test]
    fn telemetry_has_the_required_fields() {
        let f = SondeFrame::from_message(&msg("S1234567", Utc::now(), 47.1, 8.2, 5000.0, 5.0)).unwrap();
        let t = telemetry(&f, &settings()).unwrap();
        for k in ["software_name", "software_version", "uploader_callsign", "time_received", "manufacturer", "type", "serial", "frame", "datetime", "lat", "lon", "alt"] {
            assert!(t.get(k).is_some(), "missing {k}");
        }
        assert_eq!(t["manufacturer"], "Vaisala");
        assert_eq!(t["type"], "RS41");
        assert_eq!(t["uploader_position"], json!([47.0, 8.0, 420.0]));
        assert_eq!(t["frequency"], 403.0);
        assert!(t["temp"].as_f64().is_some());
        assert!(t.get("dev").is_none());
        // ISO time with microseconds and Z.
        assert!(t["datetime"].as_str().unwrap().ends_with('Z'));
    }

    #[test]
    fn hidden_position_and_skipped_frames() {
        let mut s = settings();
        s.share_position = false;
        s.dev = true;
        let f = SondeFrame::from_message(&msg("S1", Utc::now(), 47.1, 8.2, 5000.0, 5.0)).unwrap();
        let t = telemetry(&f, &s).unwrap();
        assert!(t.get("uploader_position").is_none());
        assert_eq!(t["dev"], "true");
        assert!(listener(&s)["uploader_position"].is_null());
        let mut enc = f.clone();
        enc.encrypted = true;
        assert!(telemetry(&enc, &s).is_none());
        let mut skew = f.clone();
        skew.time -= chrono::Duration::hours(3);
        assert!(telemetry(&skew, &s).is_none());
        let mut unknown = f;
        unknown.kind = "mystery".into();
        assert!(telemetry(&unknown, &s).is_none());
    }

    #[test]
    fn prediction_from_tawhiri_data() {
        let data = json!({"prediction": [
            {"stage": "ascent", "trajectory": [
                {"altitude": 5000.0, "datetime": "2026-12-02T07:30:00Z", "latitude": 47.0, "longitude": 8.0},
                {"altitude": 31000.0, "datetime": "2026-12-02T08:50:00Z", "latitude": 47.1, "longitude": 8.6}]},
            {"stage": "descent", "trajectory": [
                {"altitude": 31000.0, "datetime": "2026-12-02T08:50:00Z", "latitude": 47.1, "longitude": 8.6},
                {"altitude": 450.0, "datetime": "2026-12-02T09:25:00Z", "latitude": 47.2, "longitude": 351.5}]}
        ]});
        let body = json!([{"vehicle": "S1", "time": "2026-12-02T07:29:00Z", "latitude": 47.0, "longitude": 8.0,
            "altitude": 5000.0, "ascent_rate": 5.0, "descent_rate": 6.0, "burst_altitude": 31000.0,
            "descending": 0, "landed": 0, "data": data.to_string()}]);
        let p = parse_prediction(&body, "S1").unwrap();
        assert_eq!(p.source, "sondehub");
        assert_eq!(p.landing_lat, 47.2);
        assert!((p.landing_lon + 8.5).abs() < 1e-9);
        assert_eq!(p.burst_alt, Some(31000.0));
        assert_eq!(p.landing_time.unwrap().to_rfc3339(), "2026-12-02T09:25:00+00:00");
        assert_eq!(p.path.len(), 4);
        assert!(parse_prediction(&body, "S2").is_none());
        let landed = json!([{"vehicle": "S1", "landed": 1, "data": "[]"}]);
        assert!(parse_prediction(&landed, "S1").is_none());
    }
}
