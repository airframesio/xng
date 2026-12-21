//! One decoded radiosonde frame in a type-independent shape, read from
//! `MessageBody::Sonde` (the details keys every sonde type shares; see the
//! sonde message contract in the sonde crate). The tracker, SondeHub and APRS
//! uploaders all start from this.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use xng_types::{Message, MessageBody};

use crate::outputs::sonde_summary::{gps_clock, gps_to_utc};

/// A decoded sonde frame with a usable position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SondeFrame {
    pub serial: String,
    /// Decoder family (`rs41`, `dfm`, `m10`, ...).
    pub kind: String,
    /// Detailed model when the frame tells (`RS41-SGP`, `DFM17`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame: Option<u64>,
    /// The sonde's own (GPS) time, else when xng heard it.
    pub time: DateTime<Utc>,
    /// Native RS41 clock for SondeHub only. Never substitute receiver time.
    #[serde(skip)]
    pub rs41_clock: Option<(DateTime<Utc>, &'static str)>,
    /// When xng heard the frame.
    pub received: DateTime<Utc>,
    pub lat: f64,
    pub lon: f64,
    pub alt: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vel_h: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vel_v: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sats: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batt: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub humidity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pressure: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dewpoint: Option<f64>,
    pub freq_mhz: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snr: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rssi: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub encrypted: bool,
    /// The serial is xng's own (iMet-4 sends none), so it is not uploaded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_id: bool,
    /// Auxiliary instrument packets, auto_rx's text form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xdata: Option<String>,
}

/// SondeHub's manufacturer and model names for a decoder family. `None` for
/// families SondeHub has no name for (those frames are not uploaded).
pub fn sondehub_model(kind: &str, subtype: Option<&str>) -> Option<(&'static str, &'static str)> {
    let sub = subtype.unwrap_or("").to_ascii_uppercase();
    Some(match kind.to_ascii_lowercase().as_str() {
        "rs41" => ("Vaisala", "RS41"),
        "rs92" => ("Vaisala", "RS92"),
        "dfm" => ("Graw", "DFM"),
        "m10" => ("Meteomodem", "M10"),
        "m20" => ("Meteomodem", "M20"),
        "imet4" | "imet1" => ("Intermet Systems", "iMet-4"),
        "imet50" => ("Intermet Systems", "iMet-50"),
        "imet54" => ("Intermet Systems", "iMet-54"),
        "lms6" if sub.contains("1680") => ("Lockheed Martin", "LMS6-1680"),
        "lms6" | "lms6-400" => ("Lockheed Martin", "LMS6-400"),
        "lms6-1680" | "lms1680" => ("Lockheed Martin", "LMS6-1680"),
        "mrz" => ("Meteo-Radiy", "MRZ"),
        "mts01" => ("Meteosis", "MTS01"),
        "ims100" => ("Meisei", "iMS-100"),
        "rs11g" => ("Meisei", "RS-11G"),
        "wxr301d" if sub.contains("PN9") => ("Weathex", "WxR-301D-5k"),
        "wxr301d" => ("Weathex", "WxR-301D"),
        "srsc50" => ("Meteolabor", "SRS-C50"),
        // SondeHub's CF-06 and GTH6 are the 2400 bit/s sondes; the 600 bit/s
        // pilot sonde has no SondeHub name.
        "cf06ah" => ("Changfeng", "CF-06"),
        "ht03g" => ("Changwang", "GTH6"),
        _ => return None,
    })
}

/// Short display model (`RS41`, `DFM`, ...), the SondeHub name when there
/// is one, else the family upper-cased.
pub fn display_model(kind: &str, subtype: Option<&str>) -> String {
    match (subtype, sondehub_model(kind, subtype)) {
        (Some(s), _) if !s.is_empty() => s.to_string(),
        (_, Some((_, m))) => m.to_string(),
        _ => kind.to_ascii_uppercase(),
    }
}

/// The serial as SondeHub keys it: decoders send the plain value (`803-2-10732`,
/// `8097164`, `5667-39155`), but a family prefix (`M10-`, `LMS6-`, `MRZ-`,
/// `DFM-`) some tools add is removed.
fn plain_serial<'a>(kind: &str, serial: &'a str) -> &'a str {
    let prefix = match kind {
        "dfm" => "DFM-",
        "m10" => "M10-",
        "m20" => "M20-",
        "lms6" => "LMS6-",
        "mrz" => "MRZ-",
        "imet54" => "IMET54-",
        "mts01" => "MTS01-",
        _ => return serial,
    };
    match serial.get(..prefix.len()) {
        Some(p) if p.eq_ignore_ascii_case(prefix) => &serial[prefix.len()..],
        _ => serial,
    }
}

fn num(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64).filter(|x| x.is_finite())
}

impl SondeFrame {
    /// Read a sonde message. `None` without a serial or a valid GPS fix.
    pub fn from_message(msg: &Message) -> Option<Self> {
        let MessageBody::Sonde { kind, details } = &msg.body else {
            return None;
        };
        let kind_lc = kind.to_ascii_lowercase();
        let sent = details.get("serial").and_then(Value::as_str).map(str::trim).unwrap_or("");
        // iMet-4 sends no serial: name it by its frequency (one sonde per
        // channel), like a receiver would on the air.
        let local_id = sent.is_empty() && matches!(kind_lc.as_str(), "imet4" | "imet1");
        let serial = if local_id {
            format!("IMET-{:.0}", msg.frequency_hz as f64 / 1e3)
        } else if sent.is_empty() {
            return None;
        } else {
            plain_serial(&kind_lc, sent).to_string()
        };
        let pos = details.get("gps_pos")?;
        let lat = num(pos, "lat")?;
        let lon = num(pos, "lon")?;
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) || (lat == 0.0 && lon == 0.0) {
            return None;
        }
        if pos.get("num_sv").and_then(Value::as_u64) == Some(0) {
            return None;
        }
        let alt = num(pos, "alt_m")?;
        // The sonde's own time: an ISO datetime, else GPS week + TOW.
        let utc = details.get("datetime").and_then(Value::as_str)
            .and_then(|s| s.parse::<DateTime<Utc>>().ok());
        let gps = details.get("gps_time").and_then(|t| {
            Some((t.get("week")?.as_u64()?, t.get("tow_ms")?.as_u64()?))
        });
        let time = utc.or_else(|| gps.and_then(|(w, t)| gps_to_utc(w, t))).unwrap_or(msg.timestamp);
        let rs41_clock = if kind_lc == "rs41" {
            utc.map(|t| (t, "UTC")).or_else(|| {
                let (week, tow) = gps?;
                Some((gps_clock(week, tow)?, "GPS"))
            })
        } else {
            None
        };
        let temp = num(details, "temp_c");
        let humidity = num(details, "humidity_pct");
        let dewpoint = num(details, "dewpoint_c").or_else(|| Some(dewpoint_c(temp?, humidity?)));
        Some(Self {
            serial,
            kind: kind_lc,
            subtype: details.get("subtype").and_then(Value::as_str).map(str::to_string),
            frame: details.get("frame_num").and_then(Value::as_u64),
            time,
            rs41_clock,
            received: msg.timestamp,
            lat,
            lon,
            alt,
            vel_h: num(pos, "speed_ms"),
            vel_v: num(pos, "climb_ms"),
            heading: num(pos, "course_deg"),
            sats: pos.get("num_sv").and_then(Value::as_u64),
            batt: num(details, "battery_v"),
            temp,
            humidity,
            // Only a measured pressure: SondeHub's field is the sensor's, and
            // the Skew-T works out its own from the altitude otherwise.
            pressure: num(details, "pressure_hpa")
                .filter(|_| details.get("pressure_source").and_then(Value::as_str) != Some("computed")),
            dewpoint,
            freq_mhz: msg.frequency_hz as f64 / 1e6,
            snr: msg.signal.snr_db.map(f64::from),
            rssi: msg.signal.rssi_db.map(f64::from),
            encrypted: details.get("encrypted").and_then(Value::as_bool).unwrap_or(false),
            local_id,
            xdata: crate::outputs::sonde_summary::xdata_text(details),
        })
    }

    pub fn model(&self) -> String {
        display_model(&self.kind, self.subtype.as_deref())
    }
}

/// Dew point (deg C) from temperature and relative humidity (Magnus form,
/// Alduchov and Eskridge 1996 constants).
pub fn dewpoint_c(temp_c: f64, rh_pct: f64) -> f64 {
    const B: f64 = 17.625;
    const C: f64 = 243.04;
    let rh = rh_pct.clamp(0.1, 100.0) / 100.0;
    let g = rh.ln() + B * temp_c / (C + temp_c);
    C * g / (B - g)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub fn msg(serial: &str, t: DateTime<Utc>, lat: f64, lon: f64, alt: f64, climb: f64) -> Message {
        Message {
            mode: xng_types::Mode::Sonde,
            timestamp: t,
            frequency_hz: 403_000_000,
            signal: Default::default(),
            decode: Default::default(),
            body: MessageBody::Sonde {
                kind: "rs41".into(),
                details: json!({
                    "serial": serial,
                    "frame_num": 100,
                    "datetime": t.to_rfc3339(),
                    "gps_pos": {"lat": lat, "lon": lon, "alt_m": alt, "climb_ms": climb, "speed_ms": 5.0, "course_deg": 90.0, "num_sv": 9},
                    "temp_c": 15.0 - alt * 0.0065,
                    "humidity_pct": 60.0,
                }),
            },
            raw: None,
            source: xng_types::Provenance {
                station: xng_types::StationIdentity::new("XX-TEST"),
                app: xng_types::AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        }
    }

    #[test]
    fn reads_the_shared_details_keys() {
        let t = Utc::now();
        let f = SondeFrame::from_message(&msg("S1234567", t, 47.1, 8.5, 1200.0, 5.2)).unwrap();
        assert_eq!(f.serial, "S1234567");
        assert_eq!(f.kind, "rs41");
        assert_eq!(f.frame, Some(100));
        assert_eq!(f.vel_v, Some(5.2));
        assert!((f.freq_mhz - 403.0).abs() < 1e-9);
        assert!(f.dewpoint.unwrap() < f.temp.unwrap());
        assert_eq!(f.model(), "RS41");
    }

    #[test]
    fn serials_without_family_prefix() {
        assert_eq!(plain_serial("m10", "M10-803-2-10732"), "803-2-10732");
        assert_eq!(plain_serial("lms6", "8097164"), "8097164");
        assert_eq!(plain_serial("rs41", "S1234567"), "S1234567");
    }

    #[test]
    fn imet4_without_serial_gets_a_local_id() {
        let t = Utc::now();
        let mut m = msg("x", t, 47.1, 8.5, 1200.0, 5.2);
        if let MessageBody::Sonde { kind, details } = &mut m.body {
            *kind = "imet4".into();
            details.as_object_mut().unwrap().remove("serial");
        }
        let f = SondeFrame::from_message(&m).unwrap();
        assert_eq!(f.serial, "IMET-403000");
        assert!(f.local_id);
    }

    #[test]
    fn dewpoint_matches_reference_values() {
        // 20 C at 50 % RH is about 9.3 C; saturated air's dew point is its temperature.
        assert!((dewpoint_c(20.0, 50.0) - 9.3).abs() < 0.1);
        assert!((dewpoint_c(-10.0, 100.0) + 10.0).abs() < 0.01);
    }

    #[test]
    fn sondehub_names() {
        assert_eq!(sondehub_model("dfm", Some("DFM17")), Some(("Graw", "DFM")));
        assert_eq!(sondehub_model("lms6", Some("LMS6-1680")), Some(("Lockheed Martin", "LMS6-1680")));
        assert_eq!(sondehub_model("wxr301d", Some("WxR-301D-PN9")), Some(("Weathex", "WxR-301D-5k")));
        assert_eq!(sondehub_model("cf06ah", Some("CF-06AH")), Some(("Changfeng", "CF-06")));
        assert_eq!(sondehub_model("cf06", None), None);
        assert_eq!(sondehub_model("unknown", None), None);
    }
}
