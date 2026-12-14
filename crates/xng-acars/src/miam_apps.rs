//! Bodies of MIAM applications that are not an ACARS label (`0TU`, `0PW`,
//! `2OO`, ...), once the MIAM envelope is open. A port of
//! acars-decoder-typescript `lib/utils/miam_apps.ts`; both are tested
//! against `tests/fixtures/miam-round2-fixtures.json`.

use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;

/// A non-ACARS MIAM application and what its body holds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MiamApplication {
    /// Application id as sent (`0TU`, `1FO`).
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<AppBody>,
    /// What was not read, as the decoder gives it: the body as received for
    /// cut, failed or encrypted bodies, unread fields otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<String>,
    /// True when every field of the body was read.
    pub full: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AppBody {
    /// An encrypted envelope: only the ciphertext size is known.
    Encrypted { bytes: usize },
    /// `0TU` weather observations.
    WeatherObservations {
        day: u32,
        departure: String,
        arrival: String,
        observations: Vec<Observation>,
    },
    /// `0PW` FMS wind uplinks.
    Winds {
        #[serde(skip_serializing_if = "Vec::is_empty")]
        cruise_winds: Vec<CruiseWind>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        climb_winds: Vec<LevelWind>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        descent_winds: Vec<LevelWind>,
    },
    /// `0AT`/`0AW`/`0SM`/`0TF` weather requests.
    WeatherRequest {
        kind: &'static str,
        stations: Vec<String>,
    },
    /// `2OO` out, off, on and in times (seconds after midnight UTC).
    OutOffOnIn {
        flight: String,
        departure_day: u32,
        departure: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        scheduled_departure: Option<u32>,
        out_time: u32,
        off_time: u32,
        on_time: u32,
        in_time: u32,
        /// Fuel at out and in; the message gives no unit.
        #[serde(skip_serializing_if = "Option::is_none")]
        out_fuel: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        in_fuel: Option<f64>,
    },
    /// EFB JSON with no dedicated reader, as sent.
    Json { data: serde_json::Value },
    /// Any other body that reads as text.
    Text { text: String },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Observation {
    pub latitude: f64,
    pub longitude: f64,
    pub day: u32,
    /// Seconds after midnight UTC.
    pub time: u32,
    /// Feet.
    pub altitude: i32,
    /// Degrees C.
    pub temperature: f64,
    pub wind_direction: u32,
    pub wind_speed: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CruiseWind {
    pub waypoint: String,
    pub flight_level: u32,
    pub wind_direction: u32,
    pub wind_speed: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature_level: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LevelWind {
    pub flight_level: u32,
    pub wind_direction: u32,
    pub wind_speed: u32,
}

impl MiamApplication {
    pub fn summary(&self) -> String {
        let what = match &self.body {
            Some(AppBody::Encrypted { bytes }) => format!(" encrypted {bytes} bytes"),
            Some(AppBody::WeatherObservations {
                departure,
                arrival,
                observations,
                ..
            }) => {
                format!(" {departure}-{arrival} {} weather obs", observations.len())
            }
            Some(AppBody::Winds {
                cruise_winds,
                descent_winds,
                ..
            }) => {
                format!(
                    " winds {} cruise {} descent",
                    cruise_winds.len(),
                    descent_winds.len()
                )
            }
            Some(AppBody::WeatherRequest { kind, stations }) => {
                format!(" {kind} request {}", stations.join(","))
            }
            Some(AppBody::OutOffOnIn {
                flight, departure, ..
            }) => {
                format!(" OOOI {flight} from {departure}")
            }
            Some(AppBody::Json { .. }) => " json".to_owned(),
            Some(AppBody::Text { text }) => {
                format!(" {}", text.chars().take(40).collect::<String>())
            }
            None => String::new(),
        };
        format!("app {}{what}", self.id)
    }
}

/// Routes the body of a non-ACARS MIAM application:
///
/// 1. an encrypted envelope: its size only, the payload left in `remaining`;
/// 2. an application with a reader: its fields;
/// 3. anything else that reads as text: the text, also in `remaining`.
///
/// Only whole bodies whose CRC matches are read; a cut or failed body is
/// left as received (`payload`).
pub fn dispatch(
    id: &str,
    complete: bool,
    crc_ok: bool,
    data: &[u8],
    payload: &str,
) -> MiamApplication {
    let mut app = MiamApplication {
        id: id.to_owned(),
        body: None,
        remaining: None,
        full: false,
    };
    let unknown = |rem: &mut Option<String>, v: &str| match rem {
        Some(r) if !r.is_empty() => {
            r.push('/');
            r.push_str(v);
        }
        _ => *rem = Some(v.to_owned()),
    };
    if data.is_empty() {
        if !payload.is_empty() && (!complete || !crc_ok) {
            app.remaining = Some(payload.to_owned());
        }
        if !complete {
            unknown(&mut app.remaining, "incomplete");
        } else if !crc_ok {
            unknown(&mut app.remaining, "crc failed");
        } else {
            app.full = true;
        }
        return app;
    }
    let text = String::from_utf8_lossy(data).into_owned();
    if !complete || !crc_ok {
        app.remaining = Some(if is_text(&text) {
            text
        } else {
            payload.to_owned()
        });
        unknown(
            &mut app.remaining,
            if complete { "crc failed" } else { "incomplete" },
        );
        return app;
    }
    if let Some(bytes) = encrypted_length(data) {
        app.body = Some(AppBody::Encrypted { bytes });
        app.remaining = Some(payload.to_owned());
        return app;
    }
    let read = match id {
        "0AT" => weather_request("ATIS", &text),
        "0AW" => weather_request("METAR", &text),
        "0SM" => weather_request("SIGMET", &text),
        "0TF" => weather_request("TAF", &text),
        "0PW" => fms_winds(&text),
        "0TU" => weather_observations(&text),
        "2OO" => out_off_on_in(&text),
        "2AC" | "2FI" | "2FR" | "2NM" | "2FS" | "2SG" | "2TD" => json_object(&text).map(|data| {
            (
                AppBody::Json {
                    data: serde_json::Value::Object(data),
                },
                None,
                false,
            )
        }),
        _ => None,
    };
    match read {
        Some((body, remaining, full)) => {
            app.body = Some(body);
            app.remaining = remaining;
            app.full = full;
        }
        None => {
            app.remaining = Some(text.clone());
            app.body = Some(AppBody::Text { text });
        }
    }
    app
}

type Read = Option<(AppBody, Option<String>, bool)>;

/// No control characters but tab and line breaks, no replacement characters.
fn is_text(s: &str) -> bool {
    !s.chars()
        .any(|c| (c < ' ' && !matches!(c, '\t' | '\n' | '\r')) || c == '\u{7f}' || c == '\u{fffd}')
}

/// Ciphertext size when the body is an encrypted envelope: a protobuf
/// message holding a 16-byte value, a small number and a short id, then a
/// ciphertext in whole 16-byte blocks, and optionally a short trailer.
pub fn encrypted_length(d: &[u8]) -> Option<usize> {
    let mut p = 0usize;
    let byte = |p: &mut usize| -> Option<u8> {
        let b = d.get(*p).copied();
        *p += 1;
        b
    };
    // A length never larger than the bytes left, so cursor moves cannot overflow.
    fn varint(d: &[u8], p: &mut usize) -> Option<usize> {
        let mut v = 0u64;
        for s in (0..=28).step_by(7) {
            let b = *d.get(*p)?;
            *p += 1;
            v |= u64::from(b & 0x7F) << s;
            if b & 0x80 == 0 {
                return usize::try_from(v).ok().filter(|&n| n <= d.len());
            }
        }
        None
    }
    if byte(&mut p)? != 0x0A {
        return None;
    }
    let inner_len = varint(d, &mut p)?;
    let inner_end = p.checked_add(inner_len)?;
    if byte(&mut p)? != 0x0A || varint(d, &mut p)? != 16 {
        return None;
    }
    p = p.checked_add(16)?;
    if byte(&mut p) != Some(0x10) {
        return None;
    }
    varint(d, &mut p)?;
    if byte(&mut p) != Some(0x1A) {
        return None;
    }
    let skip = varint(d, &mut p)?;
    p = p.checked_add(skip)?;
    if p != inner_end || byte(&mut p) != Some(0x12) {
        return None;
    }
    let length = varint(d, &mut p)?;
    if length == 0 || length % 16 != 0 {
        return None;
    }
    p = p.checked_add(length)?;
    if p < d.len() {
        if byte(&mut p) != Some(0x1A) {
            return None;
        }
        let skip = varint(d, &mut p)?;
        p = p.checked_add(skip)?;
    }
    (p == d.len()).then_some(length)
}

// ------------------------------------------------------------------ 0TU

static WX_HEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9][0-9]EP)([0-9][0-9])([A-Z0-9]{4})([A-Z0-9]{4})").unwrap());
static WX_OBS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^([NS])([0-9][0-9])([0-9][0-9][0-9])([EW])([0-9]{3})([0-9][0-9][0-9])([0-9][0-9])([0-9][0-9])([0-9]{4}|M[0-9]{3})([PM])([0-9]{3})([0-9]{3})([0-9]{3})([A-Z])(.{13})$",
    )
    .unwrap()
});

fn round5(v: f64) -> f64 {
    // JS Math.round: halves go up
    (v * 1e5 + 0.5).floor() / 1e5
}

/// Weather observations: format and day of the month, origin and
/// destination, then one line per observation (position in degrees,
/// minutes and tenths, HHMM, altitude in tens of feet, temperature in
/// tenths, wind, then 14 characters not yet known). Every line must fit.
fn weather_observations(text: &str) -> Read {
    let head = WX_HEAD.captures(text)?;
    let day: u32 = head[2].parse().ok()?;
    if !(1..=31).contains(&day) {
        return None;
    }
    let mut observations = Vec::new();
    let mut unread = vec![head[1].to_owned()];
    let rest = &text[head[0].len()..];
    for line in rest.split("\r\n").flat_map(|l| l.split(['\n', '\r'])) {
        let m = WX_OBS.captures(line)?;
        let n = |i: usize| m[i].parse::<f64>().unwrap();
        let lat_min = n(3) / 10.0;
        let lon_min = n(6) / 10.0;
        let lat = n(2) + lat_min / 60.0;
        let lon = n(5) + lon_min / 60.0;
        let (hh, mm) = (n(7) as u32, n(8) as u32);
        let temperature = if &m[10] == "M" { -1.0 } else { 1.0 } * (n(11) / 10.0);
        let wind_direction = n(12) as u32;
        if lat_min >= 60.0
            || lon_min >= 60.0
            || lat > 90.0
            || lon > 180.0
            || hh > 23
            || mm > 59
            || !(-90.0..=60.0).contains(&temperature)
            || wind_direction > 360
        {
            return None;
        }
        let alt = &m[9];
        let altitude = match alt.strip_prefix('M') {
            Some(v) => -v.parse::<i32>().ok()?,
            None => alt.parse::<i32>().ok()?,
        } * 10;
        observations.push(Observation {
            latitude: round5(if &m[1] == "S" { -lat } else { lat }),
            longitude: round5(if &m[4] == "W" { -lon } else { lon }),
            day,
            time: hh * 3600 + mm * 60,
            altitude,
            temperature,
            wind_direction,
            wind_speed: n(13) as u32,
        });
        let r: Vec<char> = m[15].chars().collect();
        let s = |a: usize, b: usize| r[a.min(r.len())..b.min(r.len())].iter().collect::<String>();
        unread.push(format!(
            "{} {} {} {} {}",
            &m[14],
            s(0, 4),
            s(4, 6),
            s(6, 8),
            s(8, r.len())
        ));
    }
    Some((
        AppBody::WeatherObservations {
            day,
            departure: head[3].to_owned(),
            arrival: head[4].to_owned(),
            observations,
        },
        Some(unread.join("/")),
        false,
    ))
}

// ------------------------------------------------------------------ 0PW

const WD_POINT: &str = r"[A-Z0-9]{1,7},[0-9]{6}(?:,[0-9]{3}[PM][0-9]{1,2})?";
static WD_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"^WD[0-9]{{3}},{WD_POINT}(?:\.{WD_POINT})*\.?$")).unwrap()
});
static LEVEL_FIELD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:CB|DD)[0-9]{9}(?:\.[0-9]{9})*\.?$").unwrap());

/// FMS wind uplinks: `/WD` winds at a cruise level by waypoint, `/CB`
/// climb and `/DD` descent winds, as in ARINC 702 PWI uplinks. Every field
/// must fit.
fn fms_winds(text: &str) -> Read {
    let fields: Vec<&str> = text.strip_prefix('/')?.split('/').collect();
    if !fields
        .iter()
        .all(|f| WD_FIELD.is_match(f) || LEVEL_FIELD.is_match(f))
    {
        return None;
    }
    let (mut cruise, mut climb, mut descent) = (Vec::new(), Vec::new(), Vec::new());
    let mut remaining: Option<String> = None;
    for f in fields {
        if let Some(v) = f.strip_prefix("WD") {
            let fl: u32 = v[..3].parse().ok()?;
            for g in v[4..].split('.').filter(|g| g.len() >= 4) {
                let p: Vec<&str> = g.split(',').collect();
                let (temperature_level, temperature) = match p.get(2) {
                    Some(t) => {
                        let sign = if t.as_bytes()[3] == b'M' { -1 } else { 1 };
                        (
                            t[..3].parse().ok(),
                            t[4..].parse::<i32>().ok().map(|v| v * sign),
                        )
                    }
                    None => (None, None),
                };
                cruise.push(CruiseWind {
                    waypoint: p[0].to_owned(),
                    flight_level: fl,
                    wind_direction: p[1][..3].parse().ok()?,
                    wind_speed: p[1][3..].parse().ok()?,
                    temperature_level,
                    temperature,
                });
            }
            continue;
        }
        let groups = f[2..].trim_end_matches('.');
        let winds: Option<Vec<LevelWind>> = groups
            .split('.')
            .map(|g| {
                let w = LevelWind {
                    flight_level: g[..3].parse().ok()?,
                    wind_direction: g[3..6].parse().ok()?,
                    wind_speed: g[6..].parse().ok()?,
                };
                (w.flight_level <= 600 && w.wind_direction <= 360 && w.wind_speed <= 400)
                    .then_some(w)
            })
            .collect();
        match winds {
            Some(w) if f.starts_with("CB") => climb = w,
            Some(w) => descent = w,
            None => match &mut remaining {
                Some(r) => {
                    r.push('/');
                    r.push_str(f.trim_end_matches('.'));
                }
                None => remaining = Some(f.trim_end_matches('.').to_owned()),
            },
        }
    }
    let full = remaining.is_none();
    Some((
        AppBody::Winds {
            cruise_winds: cruise,
            climb_winds: climb,
            descent_winds: descent,
        },
        remaining,
        full,
    ))
}

// ------------------------------------------------------------------ weather requests

static STATION_LIST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z0-9]{3,4}(?:,(?:[A-Z0-9]{3,4})?)*$").unwrap());

fn weather_request(kind: &'static str, text: &str) -> Read {
    STATION_LIST.is_match(text).then(|| {
        let stations = text
            .split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        (AppBody::WeatherRequest { kind, stations }, None, true)
    })
}

// ------------------------------------------------------------------ EFB JSON

fn json_object(text: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    if !text.starts_with('{') {
        return None;
    }
    match serde_json::from_str(text).ok()? {
        serde_json::Value::Object(m) => Some(m),
        _ => None,
    }
}

static ISO_TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9]{4}-[0-9][0-9]-[0-9][0-9]T([0-9][0-9]):([0-9][0-9]):([0-9][0-9])Z$").unwrap()
});
static ISO_DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{4}-[0-9][0-9]-([0-9][0-9])Z$").unwrap());

fn iso_time(v: Option<&serde_json::Value>) -> Option<u32> {
    let m = ISO_TIME.captures(v?.as_str()?)?;
    let n = |i: usize| m[i].parse::<u32>().ok();
    let (h, mi, se) = (n(1)?, n(2)?, n(3)?);
    (h < 24 && mi < 60 && se < 60).then_some(h * 3600 + mi * 60 + se)
}

/// `2OO`: the flight (`fnr`: airline, number, date), departure airport,
/// scheduled departure, the four times, and the fuel at out and in.
fn out_off_on_in(text: &str) -> Read {
    use serde_json::{Map, Value};
    let mut rest = json_object(text)?;
    let fnr = rest.get("fnr")?.as_object()?.clone();
    let airline = fnr.get("a")?.as_str()?.to_owned();
    let number = fnr.get("n").filter(|v| v.is_number())?.clone();
    let day: u32 = ISO_DATE.captures(fnr.get("d")?.as_str()?)?[1]
        .parse()
        .ok()?;
    let departure = rest.get("dep")?.as_str()?.to_owned();
    let event = |k: &str| rest.get(k).and_then(Value::as_object).cloned();
    let events = [event("out"), event("off"), event("on"), event("in")];
    let times: Vec<u32> = events
        .iter()
        .map(|e| iso_time(e.as_ref().and_then(|e| e.get("t"))))
        .collect::<Option<_>>()?;
    let fuel = |e: &Option<Map<String, Value>>| {
        e.as_ref().and_then(|e| e.get("f")).and_then(Value::as_f64)
    };
    let scheduled_departure = iso_time(rest.get("std"));
    let body = AppBody::OutOffOnIn {
        flight: format!("{airline}{number}"),
        departure_day: day,
        departure,
        scheduled_departure,
        out_time: times[0],
        off_time: times[1],
        on_time: times[2],
        in_time: times[3],
        out_fuel: fuel(&events[0]),
        in_fuel: fuel(&events[3]),
    };

    // Anything else (a flight number suffix `fnr.s`, new keys, a fuel that
    // is not a number) is not read.
    for k in ["fnr", "dep", "out", "off", "on", "in"] {
        rest.remove(k);
    }
    if scheduled_departure.is_some() {
        rest.remove("std");
    }
    let mut fnr_rest = fnr;
    for k in ["a", "n", "d"] {
        fnr_rest.remove(k);
    }
    // in the order the decoder writes them
    let mut unread = Map::new();
    for (k, v) in rest {
        unread.insert(k, v);
    }
    if !fnr_rest.is_empty() {
        unread.insert("fnr".into(), Value::Object(fnr_rest));
    }
    for (name, e, has_fuel) in [
        ("out", &events[0], true),
        ("off", &events[1], false),
        ("on", &events[2], false),
        ("in", &events[3], true),
    ] {
        let mut e = e.clone().unwrap_or_default();
        e.remove("t");
        if has_fuel && e.get("f").is_some_and(Value::is_number) {
            e.remove("f");
        }
        if !e.is_empty() {
            unread.insert(name.into(), Value::Object(e));
        }
    }
    if unread.is_empty() {
        Some((body, None, true))
    } else {
        Some((body, Some(Value::Object(unread).to_string()), false))
    }
}
