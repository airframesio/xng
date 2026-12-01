//! Weather observations aircraft send on H1: position, time, pressure
//! altitude, static air temperature and (where sent) wind, phase and true
//! airspeed. A port of acars-decoder-typescript `Label_H1_AMDAR`,
//! `Label_H1_A3M_D3M` and `Label_H1_TRP`; all three are tested against
//! `tests/fixtures/weather-obs-fixtures.json`, so change them together.
//!
//! - Boeing ACMS (AMDAR style) `ABS…AA_/BA_`, `EB0…AA_/AB_` readable lines
//!   (`N3821.8,W07728.5,301535,08583,-00.8,287,022,DC,00000,0,`) and
//!   `ABS…DA_`, `SB0…BA_`, `EB0…AA_` compact lines (lat/lon in thousandths of
//!   a degree, HHMM, feet, temperature in tenths with `-` for a missing tenths
//!   digit, wind).
//! - `A3M` climb / `D3M` descent reports: 30 second observations, ddmmm /
//!   dddmmm positions, altitude in tens of feet, P/M temperature (tenths with
//!   IATA airports, whole degrees with ICAO airports), wind.
//! - `TRP` and `A38`/`A39` `C1TRP` weather track reports: position, flight
//!   level or feet, true airspeed and temperature.

use regex::Regex;
use serde::Serialize;
use std::sync::OnceLock;

/// One observation; fields the report does not carry are `None`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Observation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latitude: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub longitude: Option<f64>,
    /// Day of the month.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day: Option<u32>,
    /// Seconds since midnight UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<u32>,
    /// Pressure altitude, feet.
    pub altitude: i32,
    /// Static air temperature, degrees C.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wind_direction: Option<u16>,
    /// Knots.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wind_speed: Option<u16>,
    /// Knots.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub true_airspeed: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
}

/// A decoded weather report.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct WeatherReport {
    /// `amdar`, `climb`, `descent` or `track`.
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flight: Option<String>,
    /// ICAO code, or IATA on A3M/D3M reports that send IATA codes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub departure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arrival: Option<String>,
    pub observations: Vec<Observation>,
}

impl WeatherReport {
    pub fn summary(&self) -> String {
        let route = match (&self.departure, &self.arrival) {
            (Some(d), Some(a)) => format!(" {d}->{a}"),
            _ => String::new(),
        };
        format!(
            "WXOBS {}{} {} observations",
            self.kind,
            route,
            self.observations.len()
        )
    }
}

/// Decode an H1 weather report (text after any `#DFB` sublabel). `None` when
/// the text is not one or carries no observation.
pub fn parse(text: &str) -> Option<WeatherReport> {
    let text = text.strip_prefix("#DFB").unwrap_or(text);
    let r = if text.starts_with("ABS") || text.starts_with("SB0") || text.starts_with("EB0") {
        parse_amdar(text)
    } else if text.starts_with("A3M") || text.starts_with("D3M") {
        parse_a3m_d3m(text)
    } else if text.starts_with("TRP ") {
        parse_trp(text)
    } else if text.starts_with("A38/") || text.starts_with("A39/") {
        parse_c1trp(text)
    } else {
        None
    }?;
    (!r.observations.is_empty()).then_some(r)
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

fn lines(text: &str) -> Vec<&str> {
    text.split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

fn round5(v: f64) -> f64 {
    (v * 1e5).round() / 1e5
}

fn valid_pos(lat: f64, lon: f64) -> bool {
    lat.is_finite() && lon.is_finite() && lat.abs() <= 90.0 && lon.abs() <= 180.0
}

fn is_icao(s: &str) -> bool {
    s.len() == 4 && s.bytes().all(|b| b.is_ascii_uppercase())
}

fn phase_name(code: &str) -> String {
    match code {
        "TO" => "Takeoff",
        "IC" => "Initial Climb",
        "CL" => "Climb",
        "CR" => "Cruise",
        "ER" => "En Route",
        "DC" => "Descent",
        "AP" => "Approach",
        "RO" => "Rollout",
        other => other,
    }
    .to_string()
}

// ---------------------------------------------------------------- AMDAR

fn parse_amdar(text: &str) -> Option<WeatherReport> {
    static HEADER: OnceLock<Regex> = OnceLock::new();
    static COMPACT_HEADER: OnceLock<Regex> = OnceLock::new();
    let ls = lines(text);
    let h = re(&HEADER, r"^(ABS|SB0|EB0)(\d{3})([A-Z]{2})_(.*)$").captures(ls[0])?;
    let rest = h.get(4).unwrap().as_str();
    let mut r = WeatherReport {
        kind: "amdar",
        ..Default::default()
    };
    if rest.contains(',') {
        csv_header(&mut r, rest);
    } else if let Some(m) =
        re(&COMPACT_HEADER, r"^(.{8})([A-Z]{4})([A-Z]{4})\s*\d*\s*$").captures(rest)
    {
        let tail = m[1].trim();
        if !tail.is_empty() {
            r.tail = Some(tail.to_string());
        }
        r.departure = Some(m[2].to_string());
        r.arrival = Some(m[3].to_string());
    }
    for line in &ls[1..] {
        if line.trim().is_empty() || *line == ":" {
            continue;
        }
        if let Some(o) = csv_point(line).or_else(|| compact_point(line)) {
            r.observations.push(o);
        }
    }
    Some(r)
}

fn csv_header(r: &mut WeatherReport, rest: &str) {
    static TAIL: OnceLock<Regex> = OnceLock::new();
    static FLIGHT: OnceLock<Regex> = OnceLock::new();
    let tail_re = re(
        &TAIL,
        r"^(N[1-9][0-9A-Z]{1,4}|[A-Z0-9]{1,2}-[A-Z0-9]{3,5})$",
    );
    let flight_re = re(&FLIGHT, r"^(?:[A-Z]{2,3}|[A-Z]\d|\d[A-Z])\d[0-9A-Z]{0,4}$");
    let mut airports = 0;
    for f in rest.split(',').map(str::trim) {
        if f.is_empty() {
            continue;
        }
        if is_icao(f) && airports < 2 {
            if airports == 0 {
                r.departure = Some(f.to_string());
            } else {
                r.arrival = Some(f.to_string());
            }
            airports += 1;
        } else if r.tail.is_none() && tail_re.is_match(f) {
            r.tail = Some(f.to_string());
        } else if r.flight.is_none() && flight_re.is_match(f) {
            r.flight = Some(f.to_string());
        }
    }
}

fn csv_point(line: &str) -> Option<Observation> {
    static POINT: OnceLock<Regex> = OnceLock::new();
    let m = re(
        &POINT,
        r"^([NS])(\d{2})(\d{2})\.(\d),([EW])(\d{3})(\d{2})\.(\d),(\d{2})(\d{2})(\d{2}),\s?(-?\d+),\s?([-+]?\d+\.\d),(\d{3}),(\d{3}),([A-Z]{2}),(\d{5})?,([01])?,(?:0,)?$",
    )
    .captures(line)?;
    let n = |i: usize| m[i].parse::<u32>().unwrap();
    let (day, hh, mm) = (n(9), n(10), n(11));
    if !(1..=31).contains(&day) || hh > 23 || mm > 59 || n(14) > 360 || n(3) > 59 || n(7) > 59 {
        return None;
    }
    let mut lat = n(2) as f64 + (n(3) as f64 + n(4) as f64 / 10.0) / 60.0;
    let mut lon = n(6) as f64 + (n(7) as f64 + n(8) as f64 / 10.0) / 60.0;
    if &m[1] == "S" {
        lat = -lat;
    }
    if &m[5] == "W" {
        lon = -lon;
    }
    if !valid_pos(lat, lon) {
        return None;
    }
    let temp: f64 = m[13].parse().ok()?;
    Some(Observation {
        latitude: Some(round5(lat)),
        longitude: Some(round5(lon)),
        day: Some(day),
        time: Some(hh * 3600 + mm * 60),
        altitude: m[12].parse().ok()?,
        temperature: Some(if temp == 0.0 { 0.0 } else { temp }),
        wind_direction: Some(n(14) as u16),
        wind_speed: Some(n(15) as u16),
        phase: Some(phase_name(&m[16])),
        ..Default::default()
    })
}

fn compact_point(line: &str) -> Option<Observation> {
    static LAT: OnceLock<Regex> = OnceLock::new();
    static LON: OnceLock<Regex> = OnceLock::new();
    static ALT: OnceLock<Regex> = OnceLock::new();
    static TEMP: OnceLock<Regex> = OnceLock::new();
    if line.len() < 33 || !line.is_ascii() {
        return None;
    }
    let (lat, lon, time) = (&line[0..6], &line[6..13], &line[13..17]);
    let (alt, temp, dir, speed) = (&line[17..23], &line[23..27], &line[27..30], &line[30..33]);
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if !re(&LAT, r"^ *-?\d{1,5}$").is_match(lat)
        || !re(&LON, r"^ *-?\d{1,6}$").is_match(lon)
        || !digits(time)
        || !re(&ALT, r"^ *-?\d{1,6}$").is_match(alt)
        || !re(&TEMP, r"^[ +-]\d\d[\d-]$").is_match(temp)
        || !digits(dir)
        || !digits(speed)
    {
        return None;
    }
    let latitude = lat.trim().parse::<f64>().ok()? / 1000.0;
    let longitude = lon.trim().parse::<f64>().ok()? / 1000.0;
    let hh: u32 = time[0..2].parse().ok()?;
    let mm: u32 = time[2..4].parse().ok()?;
    let dir: u16 = dir.parse().ok()?;
    if !valid_pos(latitude, longitude) || hh > 23 || mm > 59 || dir > 360 {
        return None;
    }
    let t = temp.as_bytes();
    let sign = if t[0] == b'-' { -1.0 } else { 1.0 };
    let tenths = if t[3] == b'-' {
        0.0
    } else {
        (t[3] - b'0') as f64
    };
    let whole: f64 = temp[1..3].parse().ok()?;
    let temperature = sign * (whole + tenths / 10.0);
    Some(Observation {
        latitude: Some(latitude),
        longitude: Some(longitude),
        time: Some(hh * 3600 + mm * 60),
        altitude: alt.trim().parse().ok()?,
        temperature: Some(if temperature == 0.0 { 0.0 } else { temperature }),
        wind_direction: Some(dir),
        wind_speed: Some(speed.parse().ok()?),
        ..Default::default()
    })
}

// ------------------------------------------------------------- A3M/D3M

fn parse_a3m_d3m(text: &str) -> Option<WeatherReport> {
    static HEADER: OnceLock<Regex> = OnceLock::new();
    static GROUP: OnceLock<Regex> = OnceLock::new();
    let text: String = text.chars().filter(|&c| c != '\r' && c != '\n').collect();
    let h = re(
        &HEADER,
        r"^([AD])3M(\d)(\d{2})(\d{4})?([A-Z]{3} |[A-Z]{4})([A-Z]{3} |[A-Z]{4})",
    )
    .captures(&text)?;
    let icao = is_icao(&h[5]);
    let divisor = if icao { 1.0 } else { 10.0 };
    let mut r = WeatherReport {
        kind: if &h[1] == "D" { "descent" } else { "climb" },
        departure: Some(h[5].trim().to_string()),
        arrival: Some(h[6].trim().to_string()),
        ..Default::default()
    };
    let group = re(
        &GROUP,
        r"^(?:([NS])(\d{2})(\d{3})([EW])(\d{3})(\d{3}))?(\d{4})?(\d{4})([PM])(\d{3})(\d{3})(\d{3})[A-Z]\d{4}",
    );
    let mut pos = h.get(0).unwrap().end();
    while let Some(m) = group.captures(&text[pos..]) {
        pos += m.get(0).unwrap().end();
        let n = |i: usize| m[i].parse::<u32>().unwrap();
        let mut o = Observation {
            altitude: n(8) as i32 * 10,
            ..Default::default()
        };
        if m.get(1).is_some() && n(3) < 600 && n(6) < 600 {
            let lat = n(2) as f64 + n(3) as f64 / 600.0;
            let lon = n(5) as f64 + n(6) as f64 / 600.0;
            if lat <= 90.0 && lon <= 180.0 {
                o.latitude = Some(round5(if &m[1] == "S" { -lat } else { lat }));
                o.longitude = Some(round5(if &m[4] == "W" { -lon } else { lon }));
            }
        }
        if let Some(t) = m.get(7) {
            let (hh, mm): (u32, u32) = (
                t.as_str()[..2].parse().unwrap(),
                t.as_str()[2..].parse().unwrap(),
            );
            if hh <= 23 && mm <= 59 {
                o.time = Some(hh * 3600 + mm * 60);
            }
        }
        let temp = if &m[9] == "M" { -1.0 } else { 1.0 } * n(10) as f64 / divisor;
        o.temperature = Some(if temp == 0.0 { 0.0 } else { temp });
        if n(11) <= 360 {
            o.wind_direction = Some(n(11) as u16);
            o.wind_speed = Some(n(12) as u16);
        }
        r.observations.push(o);
    }
    Some(r)
}

// ------------------------------------------------------------------ TRP

fn hhmmss(s: &str) -> Option<u32> {
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m, sec): (u32, u32, u32) = (
        s[0..2].parse().ok()?,
        s[2..4].parse().ok()?,
        s[4..6].parse().ok()?,
    );
    (h <= 23 && m <= 59 && sec <= 59).then_some(h * 3600 + m * 60 + sec)
}

fn is_temp(s: &str) -> bool {
    let d = s.strip_prefix('-').unwrap_or(s);
    (1..=2).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit())
}

/// `HHMMSS lat lon FL weight TAS ...` and the next line, whose value at
/// `temp_index` is the temperature.
fn narrow_point(line: &str, next: Option<&str>, temp_index: usize) -> Option<Observation> {
    static NARROW: OnceLock<Regex> = OnceLock::new();
    let m = re(
        &NARROW,
        r"^(\d{6})\s+(-?\d{1,2}\.\d+)\s+(-?\d{1,3}\.\d+)\s+(\d{1,3})\s+(\d+\.\d)\s+(\d{3})",
    )
    .captures(line.trim())?;
    let time = hhmmss(&m[1])?;
    let lat: f64 = m[2].parse().ok()?;
    let lon: f64 = m[3].parse().ok()?;
    let temp = next?.split_whitespace().nth(temp_index)?;
    if !valid_pos(lat, lon) || !is_temp(temp) {
        return None;
    }
    Some(Observation {
        latitude: Some(lat),
        longitude: Some(lon),
        time: Some(time),
        altitude: m[4].parse::<i32>().ok()? * 100,
        temperature: Some(temp.parse().ok()?),
        true_airspeed: Some(m[6].parse().ok()?),
        ..Default::default()
    })
}

fn parse_trp(text: &str) -> Option<WeatherReport> {
    static SLASH: OnceLock<Regex> = OnceLock::new();
    static WIDE: OnceLock<Regex> = OnceLock::new();
    let ls: Vec<&str> = lines(text)
        .into_iter()
        .filter(|l| !l.trim().is_empty())
        .collect();
    let head: Vec<&str> = ls[0].split_whitespace().collect();
    let mut r = WeatherReport {
        kind: "track",
        ..Default::default()
    };
    if head
        .get(1)
        .is_some_and(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_digit()))
    {
        if let Some(o) = narrow_point(&ls[0][4..], ls.get(1).copied(), 6) {
            r.observations.push(o);
        }
        return Some(r);
    }
    if !head.get(1).is_some_and(|h| is_icao(h)) || !head.get(2).is_some_and(|h| is_icao(h)) {
        return None;
    }
    r.departure = Some(head[1].to_string());
    r.arrival = Some(head[2].to_string());
    let slash = re(&SLASH, r"^(/A\d+)?\s*(\d{6}\s.*)$");
    let wide = re(
        &WIDE,
        r"^\s*(-?\d{1,2}\.\d{4})\s*(-?\d{1,3}\.\d{4})(\d{5})(\d{5})(\d{4})(\d\.\d{3}\d\.\d{3}\s*-?\d+\.\d\d\s*-?\d+\.\d\d\s*\d+)(-?\d{1,3})(\s+\d+\w*)$",
    );
    let mut i = 1;
    while i < ls.len() {
        let line = ls[i];
        if let Some(m) = slash.captures(line) {
            let idx = if m.get(1).is_some() { 4 } else { 2 };
            if let Some(o) = narrow_point(&m[2], ls.get(i + 1).copied(), idx) {
                r.observations.push(o);
                i += 2;
                continue;
            }
        }
        if let Some(m) = wide.captures(line) {
            let lat: f64 = m[1].parse().unwrap();
            let lon: f64 = m[2].parse().unwrap();
            if valid_pos(lat, lon) {
                r.observations.push(Observation {
                    latitude: Some(lat),
                    longitude: Some(lon),
                    altitude: m[3].parse().unwrap(),
                    temperature: Some(m[7].parse().unwrap()),
                    true_airspeed: Some(m[5].parse().unwrap()),
                    ..Default::default()
                });
            }
        }
        i += 1;
    }
    Some(r)
}

fn parse_c1trp(text: &str) -> Option<WeatherReport> {
    static START: OnceLock<Regex> = OnceLock::new();
    if !re(&START, r"^A3\d/A3\d{4},\d,\d/C1TRP,").is_match(text) {
        return None;
    }
    let groups: Vec<&str> = text.split('/').collect();
    let c1: Vec<&str> = groups[2].split(',').collect();
    let report_time = hhmmss(c1.get(1)?)?;
    let mut r = WeatherReport {
        kind: "track",
        ..Default::default()
    };
    let six = |s: &str| s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit());
    let lon7 = |s: &str| {
        let d = s.strip_prefix('-').unwrap_or(s);
        d.len() == 7 && d.bytes().all(|b| b.is_ascii_digit())
    };
    let fl3 = |s: &str| s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit());
    if !(c1.get(2).is_some_and(|s| is_icao(s)) && c1.get(3).is_some_and(|s| is_icao(s))) {
        // United: C1TRP,HHMMSS,lat,lon,FL,... and C3 with the temperature fifth
        let (lat, lon, fl) = (c1.get(2)?, c1.get(3)?, c1.get(4)?);
        if !six(lat) || !lon7(lon) || !fl3(fl) {
            return Some(r);
        }
        let (lat, lon) = (
            lat.parse::<f64>().ok()? / 1e4,
            lon.parse::<f64>().ok()? / 1e4,
        );
        let c3 = groups.iter().find(|g| g.starts_with("C3"))?;
        let temp = c3[2..].split(',').nth(4)?;
        if valid_pos(lat, lon) && is_temp(temp) {
            r.observations.push(Observation {
                latitude: Some(lat),
                longitude: Some(lon),
                time: Some(report_time),
                altitude: fl.parse::<i32>().ok()? * 100,
                temperature: Some(temp.parse().ok()?),
                ..Default::default()
            });
        }
        return Some(r);
    }
    if c1[2] != "XXXX" {
        r.departure = Some(c1[2].to_string());
    }
    if c1[3] != "XXXX" {
        r.arrival = Some(c1[3].to_string());
    }
    let mut positions: Vec<Observation> = Vec::new();
    let mut temps: Vec<f64> = Vec::new();
    for g in &groups[3..] {
        if g.len() < 2 || !g.is_ascii() {
            continue;
        }
        let body: Vec<&str> = g[2..].split(',').collect();
        if body.len() == 7 && temps.is_empty() && six(body[0]) && lon7(body[1]) && fl3(body[2]) {
            let (lat, lon) = (
                body[0].parse::<f64>().unwrap() / 1e4,
                body[1].parse::<f64>().unwrap() / 1e4,
            );
            if valid_pos(lat, lon) {
                positions.push(Observation {
                    latitude: Some(lat),
                    longitude: Some(lon),
                    altitude: body[2].parse::<i32>().unwrap() * 100,
                    true_airspeed: body[4].parse().ok(),
                    ..Default::default()
                });
                continue;
            }
        }
        if body.len() == 6 {
            let t = body[5];
            let d = t.strip_prefix('-').unwrap_or(t);
            if (1..=3).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()) {
                temps.push(t.parse().unwrap());
            }
        }
    }
    for (i, mut o) in positions.into_iter().enumerate() {
        o.temperature = temps.get(i).copied();
        r.observations.push(o);
    }
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_line() {
        let r = parse("ABS011DA_N975AK  KSANKEWR4\r\n 38932 -991121916035000-563248050XI8:FX0290470000--\r\n 38969 -989431917034999-55-239049XI820;0270470000--").unwrap();
        assert_eq!(r.tail.as_deref(), Some("N975AK"));
        assert_eq!(r.observations[0].temperature, Some(-56.3));
        assert_eq!(r.observations[1].temperature, Some(-55.0));
        assert_eq!(r.observations[0].wind_direction, Some(248));
    }

    #[test]
    fn a3m_icao_whole_degrees() {
        let r = parse("D3M701KLAXKPAEN39459W11951700483400M054237080G0009\r\nN39497W1195263400M055237081G0009\r\n-0004").unwrap();
        assert_eq!(r.kind, "descent");
        assert_eq!(r.observations[0].temperature, Some(-54.0));
        assert_eq!(r.observations[0].time, Some(2880));
        assert_eq!(r.observations[0].altitude, 34000);
    }

    #[test]
    fn not_weather() {
        assert!(
            parse("SB0061EA_B777-300ER 33C-FITW  ACA860  CYVREGLL011226 104955 130DC\r\n")
                .is_none()
        );
        assert!(parse("ABSOLUTELY").is_none());
    }
}
