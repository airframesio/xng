//! Radiosonde frames as Horus UDP "payload summary" JSON, the packet
//! radiosonde_auto_rx sends per decoded frame (`autorx/ozimux.py`), which the
//! Airframes sonde intake (`feed.airframes.io:5573`, UDP) takes from auto_rx
//! and xng alike. Field meanings follow auto_rx: `speed` km/h, `vel_h` /
//! `vel_v` m/s, `datetime` ISO 8601 UTC, `callsign` the sonde serial.

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{json, Value};
use xng_types::{Message, MessageBody};

/// GPS time runs ahead of UTC by the leap seconds since 1980 (18 since 2017).
const GPS_UTC_LEAP_SECONDS: i64 = 18;

/// UTC time of a GPS week + time of week (ms).
pub fn gps_to_utc(week: u64, tow_ms: u64) -> Option<DateTime<Utc>> {
    gps_clock(week, tow_ms)?.checked_sub_signed(Duration::seconds(GPS_UTC_LEAP_SECONDS))
}

/// Calendar representation of the GPS clock, without leap-second correction.
pub(super) fn gps_clock(week: u64, tow_ms: u64) -> Option<DateTime<Utc>> {
    if week == 0 || tow_ms >= 604_800_000 {
        return None;
    }
    let epoch = Utc.with_ymd_and_hms(1980, 1, 6, 0, 0, 0).single()?;
    let ms = i64::try_from(week.checked_mul(604_800_000)?.checked_add(tow_ms)?).ok()?;
    epoch.checked_add_signed(Duration::try_milliseconds(ms)?)
}

/// A radiosonde's GPS fix, read from a SONDE message's `details`.
///
/// Decoders nest it under `gps_pos` (RS41: `{"gps_pos": {"lat", "lon",
/// "alt_m", "speed_ms", "course_deg", "climb_ms", "num_sv"}}`); flat
/// `lat`/`lon` at the top level (or `latitude`/`longitude`) are read too, so a
/// decoder that sends them that way still reaches the map, the console and the
/// feed. A fix with no satellites (an all-zero ECEF block decodes to lat 180),
/// out of range, or at 0,0 is no fix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SondeFix {
    pub lat: f64,
    pub lon: f64,
    pub alt_m: Option<f64>,
    pub speed_ms: Option<f64>,
    pub course_deg: Option<f64>,
    pub climb_ms: Option<f64>,
    pub num_sv: Option<u64>,
}

pub fn sonde_fix(details: &Value) -> Option<SondeFix> {
    let pos = details
        .get("gps_pos")
        .filter(|p| p.is_object())
        .unwrap_or(details);
    let f = |keys: &[&str]| keys.iter().find_map(|k| pos.get(*k).and_then(Value::as_f64));
    let lat = f(&["lat", "latitude"])?;
    let lon = f(&["lon", "longitude"])?;
    if !lat.is_finite()
        || !lon.is_finite()
        || !(-90.0..=90.0).contains(&lat)
        || !(-180.0..=180.0).contains(&lon)
        || (lat == 0.0 && lon == 0.0)
    {
        return None;
    }
    let num_sv = pos.get("num_sv").or_else(|| pos.get("sats")).and_then(Value::as_u64);
    if num_sv == Some(0) {
        return None;
    }
    Some(SondeFix {
        lat,
        lon,
        alt_m: f(&["alt_m", "altitude", "alt"]),
        speed_ms: f(&["speed_ms"]),
        course_deg: f(&["course_deg", "heading"]),
        climb_ms: f(&["climb_ms", "vel_v"]),
        num_sv,
    })
}

/// XDATA packets in auto_rx's form: each as sent (type, chain, fields), '#'
/// between. SondeHub decodes the instruments from this. An RS92's
/// auxiliary (ozone interface) words go as auto_rx sends them: four hex
/// words.
pub fn xdata_text(details: &Value) -> Option<String> {
    if let Some(aux) = details.pointer("/rs92/aux").and_then(Value::as_str) {
        return Some(aux.to_string());
    }
    let text: Vec<String> = details
        .get("xdata")?
        .as_array()?
        .iter()
        .filter_map(|p| {
            Some(format!(
                "{:02X}{:02X}{}",
                p.get("instrument_id")?.as_u64()?,
                p.get("chain")?.as_u64()?,
                p.get("raw")?.as_str()?
            ))
        })
        .collect();
    (!text.is_empty()).then(|| text.join("#"))
}

/// One payload summary for a sonde message with a GPS fix, else `None`.
pub fn format_payload_summary(msg: &Message, station_id: &str) -> Option<Value> {
    let MessageBody::Sonde { kind, details } = &msg.body else {
        return None;
    };
    let serial = details.get("serial")?.as_str()?.trim();
    if serial.is_empty() {
        return None;
    }
    let fix = sonde_fix(details)?;
    let (lat, lon) = (fix.lat, fix.lon);
    let alt = fix.alt_m;
    let speed = fix.speed_ms;
    // The frame's own GPS time when it decoded; otherwise when xng heard it.
    let when = details
        .get("gps_time")
        .and_then(|t| Some((t.get("week")?.as_u64()?, t.get("tow_ms")?.as_u64()?)))
        .filter(|(week, _)| *week > 0)
        .and_then(|(week, tow)| gps_to_utc(week, tow))
        .or_else(|| {
            if !kind.eq_ignore_ascii_case("rs41") { return None; }
            details.get("datetime")?.as_str()?.parse::<DateTime<Utc>>().ok()
        })
        .unwrap_or(msg.timestamp);
    let model = kind.to_ascii_uppercase();
    let mhz = msg.frequency_hz as f64 / 1e6;
    let mut v = json!({
        "type": "PAYLOAD_SUMMARY",
        "station": station_id,
        "callsign": serial,
        "latitude": lat,
        "longitude": lon,
        "altitude": alt,
        "speed": speed.map(|s| s * 3.6).unwrap_or(-1.0),
        "heading": fix.course_deg.unwrap_or(-1.0),
        "time": when.format("%H:%M:%S").to_string(),
        "datetime": when.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        "comment": "Radiosonde",
        "model": model,
        "freq": format!("{mhz:.3} MHz"),
        "f_centre": msg.frequency_hz as f64,
        "frame": details.get("frame_num").and_then(Value::as_u64),
        "vel_h": speed,
        "vel_v": fix.climb_ms,
        "sats": fix.num_sv,
        "batt": details.get("battery_v").and_then(Value::as_f64),
        // Calibrated once the sonde's calibration table is in (about 51
        // frames after first hearing it); until then auto_rx's "unknown"
        // values. Pressure only when measured, not the RS41's value
        // computed from GPS altitude.
        "temp": details.get("temp_c").and_then(Value::as_f64).unwrap_or(-273.0),
        "humidity": details.get("humidity_pct").and_then(Value::as_f64).unwrap_or(-1.0),
        "pressure": details
            .get("pressure_hpa")
            .filter(|_| details.get("pressure_source").and_then(Value::as_str) != Some("computed"))
            .and_then(Value::as_f64)
            .unwrap_or(-1.0),
        "software_name": "xng",
        "software_version": env!("CARGO_PKG_VERSION"),
    });
    if let Some(sub) = details.get("subtype").and_then(Value::as_str) {
        v["subtype"] = json!(sub);
    }
    if let Some(bt) = details.get("burst_timer_s").and_then(Value::as_u64) {
        v["bt"] = json!(bt);
    }
    if let Some(d) = details.get("dewpoint_c").and_then(Value::as_f64) {
        v["dewpoint"] = json!(d);
    }
    // Extras auto_rx does not send; Airframes keeps them with the frame.
    for (from, to) in [
        ("firmware", "firmware"),
        ("mainboard", "mainboard"),
        ("pressure_source", "pressure_source"),
        ("frostpoint_c", "frostpoint"),
        ("humidity_sensor_temp_c", "humidity_sensor_temp"),
        ("ascent_rate_ms", "ascent_rate"),
        ("flight_phase", "flight_phase"),
    ] {
        if let Some(value) = details.get(from).filter(|x| !x.is_null()) {
            v[to] = value.clone();
        }
    }
    if details.get("burst").and_then(Value::as_bool) == Some(true) {
        v["burst"] = json!(true);
    }
    if let Some(text) = xdata_text(details) {
        v["xdata"] = json!(text);
    }
    if let Some(packets) = details.get("xdata").and_then(Value::as_array) {
        if let Some(ppbv) = packets.iter().find_map(|p| {
            p.get("ozone")?
                .get("mixing_ratio_ppbv")
                .and_then(Value::as_f64)
        }) {
            v["ozone_ppbv"] = json!(ppbv);
        }
    }
    if let Some(snr) = msg.signal.snr_db {
        v["snr"] = json!(snr);
    }
    if let Some(rssi) = msg.signal.rssi_db {
        v["rssi"] = json!(rssi);
    }
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_fix_or_out_of_range_positions_are_skipped() {
        let msg = |lat: f64, num_sv: u8| Message {
            mode: xng_types::Mode::Sonde,
            timestamp: Utc::now(),
            frequency_hz: 403_000_000,
            signal: Default::default(),
            decode: Default::default(),
            body: MessageBody::Sonde {
                kind: "rs41".into(),
                details: json!({"serial": "S1", "gps_pos": {"lat": lat, "lon": 0.5, "alt_m": 100.0, "num_sv": num_sv}}),
            },
            raw: None,
            source: xng_types::Provenance {
                station: xng_types::StationIdentity::new("XX-TEST"),
                app: xng_types::AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        };
        assert!(format_payload_summary(&msg(47.0, 8), "X").is_some());
        assert!(format_payload_summary(&msg(47.0, 0), "X").is_none());
        assert!(format_payload_summary(&msg(180.0, 8), "X").is_none());
    }

    #[test]
    fn calibrated_weather_is_sent() {
        let mut msg = Message {
            mode: xng_types::Mode::Sonde,
            timestamp: Utc::now(),
            frequency_hz: 403_000_000,
            signal: Default::default(),
            decode: Default::default(),
            body: MessageBody::Sonde {
                kind: "rs41".into(),
                details: json!({"serial": "S1", "gps_pos": {"lat": 47.0, "lon": 0.5, "alt_m": 9000.0, "num_sv": 8},
                    "temp_c": -31.5, "humidity_pct": 42.0, "pressure_hpa": 300.2, "pressure_source": "computed",
                    "subtype": "RS41-SG", "burst_timer_s": 7200, "firmware": "2.02.13", "burst": true,
                    "flight_phase": "descent", "ascent_rate_ms": -14.2, "frostpoint_c": -38.0,
                    "xdata": [{"instrument_id": 5, "chain": 1, "raw": "R20234850000006EI",
                               "ozone": {"mixing_ratio_ppbv": 61.5}}]}),
            },
            raw: None,
            source: xng_types::Provenance {
                station: xng_types::StationIdentity::new("XX-TEST"),
                app: xng_types::AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        };
        let v = format_payload_summary(&msg, "X").unwrap();
        assert_eq!(v["temp"], json!(-31.5));
        assert_eq!(v["humidity"], json!(42.0));
        assert_eq!(v["pressure"], json!(-1.0), "computed pressure is not sent");
        assert_eq!(v["subtype"], json!("RS41-SG"));
        assert_eq!(v["bt"], json!(7200));
        assert_eq!(v["firmware"], json!("2.02.13"));
        assert_eq!(v["burst"], json!(true));
        assert_eq!(v["flight_phase"], json!("descent"));
        assert_eq!(v["ascent_rate"], json!(-14.2));
        assert_eq!(v["frostpoint"], json!(-38.0));
        assert_eq!(v["pressure_source"], json!("computed"));
        assert_eq!(v["xdata"], json!("0501R20234850000006EI"));
        assert_eq!(v["ozone_ppbv"], json!(61.5));
        let rs92 = json!({"rs92": {"aux": "04d2fffe7fff0007", "ozone": true}});
        assert_eq!(xdata_text(&rs92).as_deref(), Some("04d2fffe7fff0007"));
        if let MessageBody::Sonde { details, .. } = &mut msg.body {
            details["pressure_source"] = json!("sensor");
        }
        assert_eq!(
            format_payload_summary(&msg, "X").unwrap()["pressure"],
            json!(300.2)
        );
        // Other types (M20, RS92, iMet-4) send a measured pressure with no source.
        if let MessageBody::Sonde { details, .. } = &mut msg.body {
            details.as_object_mut().unwrap().remove("pressure_source");
        }
        assert_eq!(
            format_payload_summary(&msg, "X").unwrap()["pressure"],
            json!(300.2)
        );
    }

    #[test]
    fn gps_week_to_utc() {
        // GPS week 2394, TOW 0 = Sunday 2025-11-23 00:00:00 GPS = 23:59:42 UTC the day before.
        let t = gps_to_utc(2394, 0).unwrap();
        assert_eq!(t.to_rfc3339(), "2025-11-22T23:59:42+00:00");
    }
}
