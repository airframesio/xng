//! Free-text position-report extraction (ACARS labels `20`/POS, `22`, `4J`,
//! `H1` POS) → latitude / longitude.
//!
//! Clean-room port of the coordinate decoders in airframes' own
//! acars-decoder-typescript (`utils/coordinate_utils.ts`,
//! `utils/arinc_702_helper.ts`, `plugins/Label_20_POS.ts`); facts only,
//! reimplemented. Two packed coordinate conventions appear:
//!
//!   - label `20`/POS uses `decodeStringCoordinates`: the digit run is a
//!     plain scaled decimal degree (`38160` → 38.160°).
//!   - `H1` POS and `4J` `PS`/`POS` use
//!     `decodeStringCoordinatesDecimalMinutes`: the digit run is degrees
//!     followed by tenths of a minute (`43312` → 43° 31.2′ → 43.52°).
//!
//! The older `4J` free-text form (`N5043.5E01121.8`, a literal decimal
//! point separating degrees and decimal-minutes) is also handled.
//!
//! Label `16` (several airline layouts), the label `32`/`17` CSV report and
//! the H1 `*POS` report also carry altitude and, for some, winds and
//! temperature; [`report`] returns those beside the position (ports of
//! acars-decoder-typescript `Label_16_TOD`, `Label_16_Slash_POS`,
//! `Label_16_Waypoint_POS`, `Label_16_AUTPOS`, `Label_32_CSV_POS` and
//! `Label_H1_StarPOS`).

use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;

/// A decoded geographic position in signed decimal degrees.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Position {
    pub latitude: f64,
    pub longitude: f64,
}

fn dir_sign(c: u8) -> Option<f64> {
    match c {
        b'N' | b'E' => Some(1.0),
        b'S' | b'W' => Some(-1.0),
        _ => None,
    }
}

/// Split a `N<lat>` `<W/E><lon>` coordinate string into its direction
/// characters and digit runs. Handles both the contiguous
/// (`N12345W123456`) and space-separated (`N12345 W123456`) layouts, per
/// airframes' `CoordinateUtils`. Returns
/// `(lat_dir, lat_digits, lon_dir, lon_digits)`.
fn split_coord(s: &str) -> Option<(u8, &str, u8, &str)> {
    let b = s.as_bytes();
    if b.len() < 13 {
        return None;
    }
    let lat_dir = b[0];
    // The latitude digit run is the 5 chars after the direction.
    let lat_digits = &s[1..6];
    // The longitude direction is at index 6, unless that is a space, in
    // which case it shifts to index 7 (space-separated form).
    let (lon_dir, lon_digits) = if b[6] == b' ' {
        if b.len() < 14 {
            return None;
        }
        (b[7], &s[8..14])
    } else {
        (b[6], &s[7..13])
    };
    Some((lat_dir, lat_digits, lon_dir, lon_digits))
}

/// Decode a coordinate where the digit run is a plain scaled decimal degree
/// (`38160` → 38.160). Used by label `20`/POS.
pub fn decode_scaled(s: &str) -> Option<Position> {
    let (lat_dir, lat_digits, lon_dir, lon_digits) = split_coord(s)?;
    let lat_sign = dir_sign(lat_dir)?;
    let lon_sign = dir_sign(lon_dir)?;
    if !(lat_dir == b'N' || lat_dir == b'S') || !(lon_dir == b'W' || lon_dir == b'E') {
        return None;
    }
    let lat: f64 = lat_digits.parse().ok()?;
    let lon: f64 = lon_digits.parse().ok()?;
    Some(Position {
        latitude: (lat / 1000.0) * lat_sign,
        longitude: (lon / 1000.0) * lon_sign,
    })
}

/// Decode a coordinate where the digit run is degrees followed by tenths of
/// a minute (`43312` → 43° 31.2′ → 43.52°). Used by `H1` POS and `4J`
/// `PS`/`POS`.
pub fn decode_decimal_minutes(s: &str) -> Option<Position> {
    let (lat_dir, lat_digits, lon_dir, lon_digits) = split_coord(s)?;
    let lat_sign = dir_sign(lat_dir)?;
    let lon_sign = dir_sign(lon_dir)?;
    if !(lat_dir == b'N' || lat_dir == b'S') || !(lon_dir == b'W' || lon_dir == b'E') {
        return None;
    }
    let lat_raw: f64 = lat_digits.parse().ok()?;
    let lon_raw: f64 = lon_digits.parse().ok()?;
    let lat_deg = (lat_raw / 1000.0).trunc();
    let lat_min = (lat_raw % 1000.0) / 10.0;
    let lon_deg = (lon_raw / 1000.0).trunc();
    let lon_min = (lon_raw % 1000.0) / 10.0;
    Some(Position {
        latitude: (lat_deg + lat_min / 60.0) * lat_sign,
        longitude: (lon_deg + lon_min / 60.0) * lon_sign,
    })
}

/// Decode a packed degrees-minutes-seconds coordinate, `N 394138W 752038`
/// (39° 41′ 38″, 75° 20′ 38″). Latitude has 6 digits, longitude 6 or 7.
/// Used by label `22` (acars-decoder-typescript `decodeStringCoordinatesDMS`,
/// #572).
pub fn decode_dms(s: &str) -> Option<Position> {
    let s = s.trim();
    let lat_dir = *s.as_bytes().first()?;
    if lat_dir != b'N' && lat_dir != b'S' {
        return None;
    }
    let rest = s[1..].trim_start();
    let lon_at = rest.find(['E', 'W'])?;
    let lat_digits = rest[..lon_at].trim_end();
    let lon_dir = rest.as_bytes()[lon_at];
    let lon_digits = rest[lon_at + 1..].trim_start();
    let dms = |d: &str, lens: &[usize]| -> Option<f64> {
        if !lens.contains(&d.len()) || !d.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let v: u32 = d.parse().ok()?;
        let (deg, min, sec) = (v / 10000, (v / 100) % 100, v % 100);
        if min >= 60 || sec >= 60 {
            return None;
        }
        Some(f64::from(deg) + f64::from(min) / 60.0 + f64::from(sec) / 3600.0)
    };
    let lat = dms(lat_digits, &[6])?;
    let lon = dms(lon_digits, &[6, 7])?;
    if lat > 90.0 || lon > 180.0 {
        return None;
    }
    Some(Position {
        latitude: lat * dir_sign(lat_dir)?,
        longitude: lon * dir_sign(lon_dir)?,
    })
}

/// Decode the older `4J` literal-decimal-point form: `N5043.5E01121.8`
/// (50° 43.5′, 11° 21.8′). The minutes carry an explicit decimal point.
fn decode_literal_dot(s: &str) -> Option<Position> {
    let b = s.as_bytes();
    if b.is_empty() {
        return None;
    }
    let lat_sign = dir_sign(b[0])?;
    if b[0] != b'N' && b[0] != b'S' {
        return None;
    }
    // Latitude: 2-digit degrees + decimal-minutes up to the lon direction.
    let lon_pos = s[1..].find(['E', 'W'])? + 1;
    let lat_field = &s[1..lon_pos];
    let lon_sign = dir_sign(b[lon_pos])?;
    let lon_field = &s[lon_pos + 1..];

    let lat = parse_deg_min(lat_field, 2)?;
    let lon = parse_deg_min(lon_field, 3)?;
    Some(Position {
        latitude: lat * lat_sign,
        longitude: lon * lon_sign,
    })
}

/// Parse `DDMM.m` (degrees = first `deg_digits` chars, the rest are
/// decimal minutes).
fn parse_deg_min(field: &str, deg_digits: usize) -> Option<f64> {
    if field.len() <= deg_digits {
        return None;
    }
    let deg: f64 = field[..deg_digits].parse().ok()?;
    let min: f64 = field[deg_digits..].parse().ok()?;
    if min >= 60.0 {
        return None;
    }
    Some(deg + min / 60.0)
}

/// Extract a position from a free-text position report for `label`. Returns
/// `None` when the label is not a recognized free-text position report or no
/// coordinate is present.
pub fn decode(label: &str, text: &str) -> Option<Position> {
    match label {
        // Label 20/POS: "POS" preamble, comma-separated, field 0 is the
        // scaled-decimal coordinate.
        "20" => {
            let body = text.strip_prefix("POS")?;
            let first = body.split(',').next()?;
            decode_scaled(first)
        }
        "H1" if text.starts_with("*POS") => report(label, text).map(|r| r.position),
        // H1 POS: "POS" preamble, comma-separated, field 0 decimal-minutes.
        "H1" => {
            let body = text.strip_prefix("POS")?;
            let first = body.split(',').next()?;
            decode_decimal_minutes(first)
        }
        // 4J: either the slash-IEI form (".../PSN39277W077359,..." or
        // ".../POS N5043.5E01121.8") or the legacy free text.
        "4J" => decode_4j(text),
        // Label 16 layouts, the 32/17 CSV report and H1 `*POS`.
        "16" | "17" | "32" => report(label, text).map(|r| r.position),
        // Label 22: "N 394138W 752038,-------,140706,11549,...", 11 comma
        // fields, the first DDMMSS (degrees, minutes, seconds).
        "22" => {
            let fields: Vec<&str> = text.split(',').collect();
            if fields.len() != 11 {
                return None;
            }
            decode_dms(fields[0])
        }
        _ => None,
    }
}

/// A position report with the flight data sent beside the position.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    pub position: Position,
    pub altitude_ft: Option<u32>,
    pub wind_dir_deg: Option<u16>,
    pub wind_speed_kt: Option<u16>,
    pub temperature_c: Option<i16>,
    pub true_airspeed_kt: Option<u16>,
}

impl Default for Position {
    fn default() -> Self {
        Position {
            latitude: 0.0,
            longitude: 0.0,
        }
    }
}

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
    };
}

re!(
    STAR_POS,
    r"^\*POS(?:\r\n|\n|\r)?\d{8}(?:([NS])(\d{2})(\d{2})([EW])(\d{3})(\d{2})|([NS])(\d{2})(\d{3})([EW])(\d{3})(\d{3}))(\d{5})\S{15}\s*$"
);
re!(
    L16_DMS,
    r"^\d{4},(\d{1,5}),\d+,([NS])([ \d]{6,7}),([EW])([ \d]{6,8})$"
);
re!(
    L16_SLASH,
    r"^\s*/([NS+-])\s*(\d{1,3}\.\d+)/([EW+-])\s*(\d{1,3}\.\d+)/(\d{1,5})/\d{4}/\d{4}/\d*/\d{4}/\s*$"
);
re!(
    L16_WAYPOINT,
    r"^[A-Z0-9][A-Z0-9-]{1,9}\s*,([NS])\s*(\d{1,3}\.\d+),([EW])\s*(\d{1,3}\.\d+),\s*(\d{1,5}),\s*\d{1,4},\d{4},\s*\d{1,3}\\TS\d{6},\d{6}\s*$"
);
re!(
    L16_AUTPOS,
    r"^\d{6}/AUTPOS/LLD ([NS])(\d{6}) ([EW])(\d{7})\s*\r?\n/ALT (\d+)\s*/SAT ([*\-\d]{4})\r?\n/WND ([*\d]{3})([*\d]{3})/TAT [*\-\d]{4}/TAS ([*\d]{3,4})"
);
re!(
    L16_TOD_LEAD,
    r"^[A-Z0-9]{2,8}/\d{2}[A-Z]{3}\d{2} (\d{2}):(\d{2}):(\d{2})$"
);
re!(
    CSV_POS,
    r"^([NS])\s*(\d{1,2}\.\d+)\s+([EW])\s*(\d{1,3}\.\d+)$"
);
re!(CSV_LAT, r"^\s*([NS])\s*(\d{1,2}\.\d+)\s*$");
re!(CSV_LON, r"^\s*([EW])\s*(\d{1,3}\.\d+)\s*$");
re!(
    CSV_TIME,
    r"^(?:\d{4}-\d{2}-\d{2}|\d{2}[A-Z]{3}\d{2}) \d{2}:\d{2}:\d{2}$"
);

fn sign(c: &str) -> f64 {
    if matches!(c, "S" | "W" | "-") {
        -1.0
    } else {
        1.0
    }
}

/// `DDMMSS` / `DDDMMSS` digits (leading zeros may be spaces) as degrees.
fn dms_digits(d: &str, deg_len: usize) -> Option<f64> {
    let d = format!("{:0>width$}", d.trim(), width = deg_len + 4);
    if d.len() != deg_len + 4 || !d.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let deg: f64 = d[..deg_len].parse().ok()?;
    let min: f64 = d[deg_len..deg_len + 2].parse().ok()?;
    let sec: f64 = d[deg_len + 2..].parse().ok()?;
    if min >= 60.0 || sec >= 60.0 {
        return None;
    }
    Some(deg + min / 60.0 + sec / 3600.0)
}

fn valid(p: Position) -> Option<Position> {
    (p.latitude.abs() <= 90.0 && p.longitude.abs() <= 180.0).then_some(p)
}

/// Position report with altitude and met fields for labels `16`, `17`,
/// `32` and H1 `*POS`. `None` when the text is not one of those layouts.
pub fn report(label: &str, text: &str) -> Option<Report> {
    match label {
        "16" => report_16(text),
        "17" | "32" => report_csv(text),
        "H1" => report_star_pos(text),
        _ => None,
    }
}

/// H1 `*POS` + MMDDHHMM, degrees and minutes (`N3954W07759`) or with
/// tenths of a minute (`N38066W086248`), five-digit altitude, 15 characters
/// not decoded.
fn report_star_pos(text: &str) -> Option<Report> {
    let c = STAR_POS.captures(text)?;
    let num = |i: usize| c.get(i).map(|m| m.as_str().parse::<f64>().unwrap_or(0.0));
    // Minutes 0-59, tenths of a minute 0-599.
    let minutes_ok = if c.get(1).is_some() {
        num(3)? < 60.0 && num(6)? < 60.0
    } else {
        num(9)? < 600.0 && num(12)? < 600.0
    };
    if !minutes_ok {
        return None;
    }
    let position = if let Some(lat_dir) = c.get(1) {
        Position {
            latitude: sign(lat_dir.as_str()) * (num(2)? + num(3)? / 60.0),
            longitude: sign(&c[4]) * (num(5)? + num(6)? / 60.0),
        }
    } else {
        Position {
            latitude: sign(&c[7]) * (num(8)? + num(9)? / 600.0),
            longitude: sign(&c[10]) * (num(11)? + num(12)? / 600.0),
        }
    };
    Some(Report {
        position: valid(position)?,
        altitude_ft: c[13].parse().ok(),
        ..Default::default()
    })
}

fn report_16(text: &str) -> Option<Report> {
    // `0127,36018,10880,N 452934,W 760531`: HHMM, altitude, a field not
    // decoded, degrees-minutes-seconds with leading zeros as spaces.
    if let Some(c) = L16_DMS.captures(text.trim()) {
        let position = Position {
            latitude: sign(&c[2]) * dms_digits(&c[3], 2)?,
            longitude: sign(&c[4]) * dms_digits(&c[5], 3)?,
        };
        return Some(Report {
            position: valid(position)?,
            altitude_ft: c[1].parse().ok(),
            ..Default::default()
        });
    }
    // `/N 51.278/E 10.220/35999/3011/1531/08580/1707/` (or `+`/`-` signs).
    if let Some(c) = L16_SLASH.captures(text) {
        let position = Position {
            latitude: sign(&c[1]) * c[2].parse::<f64>().ok()?,
            longitude: sign(&c[3]) * c[4].parse::<f64>().ok()?,
        };
        return Some(Report {
            position: valid(position)?,
            altitude_ft: c[5].parse().ok(),
            ..Default::default()
        });
    }
    // `MIROT  ,N 25.123,E 54.666,34013,0464,0049, 10\TS000454,011226`.
    if let Some(c) = L16_WAYPOINT.captures(text) {
        let position = Position {
            latitude: sign(&c[1]) * c[2].parse::<f64>().ok()?,
            longitude: sign(&c[3]) * c[4].parse::<f64>().ok()?,
        };
        return Some(Report {
            position: valid(position)?,
            altitude_ft: c[5].parse().ok(),
            ..Default::default()
        });
    }
    // `283806/AUTPOS/LLD N395538 W0753341 \r\n/ALT 35000/SAT -057\r\n/WND
    // 239065/TAT -027/TAS 476/...` (`*` where a value is not available).
    if let Some(c) = L16_AUTPOS.captures(text) {
        let position = Position {
            latitude: sign(&c[1]) * dms_digits(&c[2], 2)?,
            longitude: sign(&c[3]) * dms_digits(&c[4], 3)?,
        };
        return Some(Report {
            position: valid(position)?,
            altitude_ft: c[5].parse().ok(),
            temperature_c: c[6].parse().ok(),
            wind_dir_deg: c[7].parse().ok().filter(|&d| d <= 360),
            wind_speed_kt: c[8].parse().ok(),
            true_airspeed_kt: c[9].parse().ok(),
        });
    }
    // `005236,36787,0135,  97,N 38.364 W 75.226[/flight]`: HHMMSS,
    // altitude, two fields, position in decimal degrees (`N 38.364 W
    // 75.226`) or degrees and decimal minutes (`N3835.95 W07858.88`). Some
    // senders put a comma between latitude and longitude, others lead with
    // `<flight>/30NOV26 15:32:30`.
    let mut fields: Vec<String> = text.split(',').map(str::to_owned).collect();
    // The comma form is decimal degrees (`N 28.363,W 82.087`, also without
    // the spaces); join it as four tokens so it is never read as degrees
    // and decimal minutes.
    if fields.len() == 6 {
        if let (Some(lat), Some(lon)) = (CSV_LAT.captures(&fields[4]), CSV_LON.captures(&fields[5])) {
            let joined = format!("{} {} {} {}", &lat[1], &lat[2], &lon[1], &lon[2]);
            fields.truncate(4);
            fields.push(joined);
        }
    }
    if let Some(c) = L16_TOD_LEAD.captures(&fields[0]) {
        fields[0] = format!("{}{}{}", &c[1], &c[2], &c[3]);
    }
    if fields.len() != 5 || fields[0].len() != 6 || !fields[0].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let pos_text = fields[4].split('/').next()?.trim();
    let parts: Vec<&str> = pos_text.split_whitespace().collect();
    let position = match parts.as_slice() {
        [lat_dir, lat, lon_dir, lon] => Position {
            latitude: sign(lat_dir) * lat.parse::<f64>().ok()?,
            longitude: sign(lon_dir) * lon.parse::<f64>().ok()?,
        },
        [lat, lon] => {
            let dm = |s: &str| -> Option<f64> {
                let v: f64 = s.get(1..)?.parse().ok()?;
                let deg = (v / 100.0).trunc();
                let min = v - deg * 100.0;
                (min < 60.0).then_some(deg + min / 60.0)
            };
            Position {
                latitude: sign(lat.get(..1)?) * dm(lat)?,
                longitude: sign(lon.get(..1)?) * dm(lon)?,
            }
        }
        _ => return None,
    };
    if !matches!(parts.first().and_then(|p| p.get(..1)), Some("N" | "S")) {
        return None;
    }
    Some(Report {
        position: valid(position)?,
        altitude_ft: fields[1].trim().parse().ok(),
        ..Default::default()
    })
}

/// Labels `32`/`17`: `P,<family>,<UTC date time>,<fuel lb>,<gross weight
/// lb>,N 39.295 W 120.526,<alt ft>,<wind dir>,<wind kt>,<SAT>,<GS>,<TAS>,
/// <Mach x 1000>,<ETA HHMM>,`. One aircraft family sends other values where
/// GS/TAS sit (more than three digits); TAS is left out then.
fn report_csv(text: &str) -> Option<Report> {
    let f: Vec<&str> = text.trim().split(',').collect();
    if f.len() < 14 || f[0] != "P" || !CSV_TIME.is_match(f[2]) {
        return None;
    }
    let c = CSV_POS.captures(f[5])?;
    let position = Position {
        latitude: sign(&c[1]) * c[2].parse::<f64>().ok()?,
        longitude: sign(&c[3]) * c[4].parse::<f64>().ok()?,
    };
    let num = |s: &str| s.trim().parse::<u32>().ok();
    let speed_ok =
        |s: &str| (1..=3).contains(&s.trim().len()) && s.trim().bytes().all(|b| b.is_ascii_digit());
    Some(Report {
        position: valid(position)?,
        altitude_ft: num(f[6]),
        wind_dir_deg: num(f[7])
            .and_then(|d| u16::try_from(d).ok())
            .filter(|&d| d <= 360),
        wind_speed_kt: num(f[8]).and_then(|d| u16::try_from(d).ok()),
        temperature_c: f[9].replace(' ', "").parse().ok(),
        true_airspeed_kt: (speed_ok(f[10]) && speed_ok(f[11]))
            .then(|| num(f[11]).and_then(|d| u16::try_from(d).ok()))
            .flatten(),
    })
}

/// 4J carries the position in a `/PS` or `/POS ` IEI field.
fn decode_4j(text: &str) -> Option<Position> {
    for part in text.split('/') {
        if let Some(rest) = part.strip_prefix("PS") {
            // Newer packed decimal-minutes form: "PSN39277W077359,142800,..".
            let coord = rest.split(',').next()?.trim();
            if let Some(p) = decode_decimal_minutes(coord) {
                return Some(p);
            }
        }
        if let Some(rest) = part.strip_prefix("POS") {
            let coord = rest.split(',').next().unwrap_or(rest).trim();
            // Legacy literal-dot form first, then packed.
            if let Some(p) = decode_literal_dot(coord) {
                return Some(p);
            }
            if let Some(p) = decode_decimal_minutes(coord) {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-3
    }

    // Fixtures shared with acars-decoder-typescript (Label_16_*.test.ts,
    // Label_32_CSV_POS.test.ts, Label_H1_StarPOS.test.ts).
    #[test]
    fn label_16_layouts() {
        let cases: &[(&str, f64, f64, Option<u32>)] = &[
            (
                "005236,36787,0135,  97,N 38.364 W 75.226",
                38.364,
                -75.226,
                Some(36787),
            ),
            (
                "110112,36000,1206, 51,N 45.140 E 16.341/SXS7SL",
                45.140,
                16.341,
                Some(36000),
            ),
            (
                "001415,20274,0047, 3740,N3835.95 W07858.88",
                38.599,
                -78.981,
                Some(20274),
            ),
            (
                "152936,37988,1738, 157,N 28.363,W 82.087",
                28.363,
                -82.087,
                Some(37988),
            ),
            (
                "PC25ZE/30NOV26 15:32:30,35033,1809, 216,N 50.691 E  7.582",
                50.691,
                7.582,
                Some(35033),
            ),
            (
                "000448,15990,0017,  74,N 52.926 W  2.447",
                52.926,
                -2.447,
                Some(15990),
            ),
            (
                "1655,34983,6880,N 492754,W  15508",
                49.465,
                -1.919,
                Some(34983),
            ),
            (
                "/N 51.278/E 10.220/35999/3011/1531/08580/1707/",
                51.278,
                10.22,
                Some(35999),
            ),
            (
                "/+40.886/-74.028/18039/3011/1627/12100/1635/",
                40.886,
                -74.028,
                Some(18039),
            ),
            (
                " /N 52.315/E 12.605/33998/3011/1547/57/1623/",
                52.315,
                12.605,
                Some(33998),
            ),
            (
                "/N037.41/W122.27/8270/0112/0008/6568/0012/",
                37.41,
                -122.27,
                Some(8270),
            ),
            (
                "MIROT  ,N 25.123,E 54.666,34013,0464,0049, 10\\TS000454,011226",
                25.123,
                54.666,
                Some(34013),
            ),
            (
                "VAR-16 ,N 50.197,E  12.598,36004,0475,1645,034\\TS154853,301126",
                50.197,
                12.598,
                Some(36004),
            ),
        ];
        for &(text, lat, lon, alt) in cases {
            let r = report("16", text).unwrap_or_else(|| panic!("{text}"));
            assert!(
                close(r.position.latitude, lat) && close(r.position.longitude, lon),
                "{text}: {:?}",
                r.position
            );
            assert_eq!(r.altitude_ft, alt, "{text}");
            assert_eq!(decode("16", text), Some(r.position));
        }
        assert!(report("16", "110122,,1206, 92,N . MMMM.MMM").is_none());
        // The comma form without spaces is decimal degrees too.
        let r = report("16", "152936,37988,1738, 157,N28.363,W82.087").unwrap();
        assert_eq!(r.position, Position { latitude: 28.363, longitude: -82.087 });
        // Out of range minutes, seconds or degrees are not published.
        assert!(report("16", "1655,34983,6880,N 456000,W 1810000").is_none());
        assert!(report("16", "N Bogus message").is_none());
        assert!(report("16", "/N bogus/").is_none());
        assert!(report("16", "MIROT ,bogus").is_none());
    }

    #[test]
    fn label_16_autpos() {
        let r = report(
            "16",
            "289142/AUTPOS/LLD N395538 W0753341 \r\n/ALT 35000/SAT -057\r\n/WND 239065/TAT -027/TAS 476/CRZ 836\r\n/FOB 107600\r\n/DAT 260228/TIM 132714",
        )
        .unwrap();
        assert!(close(r.position.latitude, 39.927) && close(r.position.longitude, -75.561));
        assert_eq!(r.altitude_ft, Some(35000));
        assert_eq!(r.temperature_c, Some(-57));
        assert_eq!((r.wind_dir_deg, r.wind_speed_kt), (Some(239), Some(65)));
        assert_eq!(r.true_airspeed_kt, Some(476));
        let r = report(
            "16",
            "283806/AUTPOS/LLD N400547 W0774954\r\n/ALT 12932/SAT ****\r\n/WND ******/TAT ****/TAS ****/CRZ ***\r\n/FOB 065120\r\n/DAT 260228/TIM 150742",
        )
        .unwrap();
        assert!(close(r.position.latitude, 40.096) && close(r.position.longitude, -77.832));
        assert_eq!(
            (r.temperature_c, r.wind_dir_deg, r.true_airspeed_kt),
            (None, None, None)
        );
    }

    #[test]
    fn label_32_csv() {
        let r = report("32", "P,E,2026-11-30 16:07:42,9650,74815,N 39.295 W 120.526,33998,268,140,-52,363,424,731,1722,").unwrap();
        assert_eq!(
            r.position,
            Position {
                latitude: 39.295,
                longitude: -120.526
            }
        );
        assert_eq!(r.altitude_ft, Some(33998));
        assert_eq!((r.wind_dir_deg, r.wind_speed_kt), (Some(268), Some(140)));
        assert_eq!(
            (r.temperature_c, r.true_airspeed_kt),
            (Some(-52), Some(424))
        );
        let r = report(
            "17",
            "P,R,2026-11-30 15:27:10,5108,62600,N43.541 W079.446,3125,317,35,-01,134,164,255,,",
        )
        .unwrap();
        assert_eq!(
            r.position,
            Position {
                latitude: 43.541,
                longitude: -79.446
            }
        );
        assert_eq!((r.altitude_ft, r.temperature_c), (Some(3125), Some(-1)));
        // This family sends other values where GS/TAS sit: no TAS.
        let r = report("32", "P,H,01DEC26 00:37:31,5064,  48760,N 37.710 W122.274,4402,245,  8,  15,272875,248.8,405,0106,").unwrap();
        assert_eq!(
            r.position,
            Position {
                latitude: 37.71,
                longitude: -122.274
            }
        );
        assert_eq!(
            (r.wind_speed_kt, r.temperature_c, r.true_airspeed_kt),
            (Some(8), Some(15), None)
        );
        assert!(report("32", "P,E,2026-12-01 00:00:02,6740,METAR,KPSC,").is_none());
        assert!(report("32", "P,E,bogus,1,2").is_none());
    }

    #[test]
    fn h1_star_pos() {
        let p = decode("H1", "*POS10300950N3954W07759363312045802M5230175").unwrap();
        assert!(close(p.latitude, 39.9) && close(p.longitude, -77.98333));
        let r = report("H1", "*POS\r\n12010614N6046W15225182183026596M3170419").unwrap();
        assert!(close(r.position.latitude, 60.767) && close(r.position.longitude, -152.417));
        assert_eq!(r.altitude_ft, Some(18218));
        let p = decode("H1", "*POS\r\n12010855N38066W086248183249036647M1520770").unwrap();
        assert!(close(p.latitude, 38.11) && close(p.longitude, -86.41333));
        assert!(decode("H1", "*POS Bogus message").is_none());
        // 60.0 minutes would roll into the next degree.
        assert!(decode("H1", "*POS\r\n12010855N38600W086600183249036647M1520770").is_none());
        // CR-only break.
        assert!(decode("H1", "*POS\r12010855N38066W086248183249036647M1520770").is_some());
    }

    // Reference strings + expected lat/lon are the real documented examples
    // from airframes' acars-decoder-typescript test suite and
    // acars-message-documentation (research/20/POS.md, H1/POS.md, 4J.md).

    #[test]
    fn label_20_pos_scaled() {
        // Label_20_POS.test.ts: 38.160 / -77.075.
        let p = decode("20", "POSN38160W077075,,211733,360,OTT,212041,,N42,19689,40,544")
            .unwrap();
        assert!(close(p.latitude, 38.160), "lat {}", p.latitude);
        assert!(close(p.longitude, -77.075), "lon {}", p.longitude);
    }

    #[test]
    fn label_20_pos_east_longitude() {
        // research/20/POS.md Example 2: N32249E045047 → 32.249 / 45.047.
        let p = decode("20", "POSN32249E045047,,082806,380,DEBNI").unwrap();
        assert!(close(p.latitude, 32.249));
        assert!(close(p.longitude, 45.047));
    }

    #[test]
    fn h1_pos_decimal_minutes() {
        // Label_H1_POS.test.ts variant 1: 43.52 / -123.29.
        let p = decode(
            "H1",
            "POSN43312W123174,EASON,215754,370,EBINY,220601,ELENN,M48,02216,185/TS215754,0921227A40",
        )
        .unwrap();
        assert!(close(p.latitude, 43.52), "lat {}", p.latitude);
        assert!(close(p.longitude, -123.29), "lon {}", p.longitude);
    }

    #[test]
    fn h1_pos_variant_2() {
        // Label_H1_POS.test.ts variant 2: 45.348 / -122.917.
        let p = decode(
            "H1",
            "POSN45209W122550,PEGTY,220309,134,MINNE,220424,HISKU,M6,060013,269,366,355K,292K,730A5B",
        )
        .unwrap();
        assert!(close(p.latitude, 45.348), "lat {}", p.latitude);
        assert!(close(p.longitude, -122.917), "lon {}", p.longitude);
    }

    #[test]
    fn label_4j_packed_ps() {
        // Label_4J_POS.test.ts: PSN39277W077359 → 39.462 / -77.598.
        let p = decode(
            "4J",
            "POS/ID91459S,BANKR31,/DC03032024,142813/MR64,0/ET31539/PSN39277W077359,142800,240,N39300W077110,031430,N38560W077150,M28,27619,MT370/CG311,160,350/FB732/VR329071",
        )
        .unwrap();
        assert!(close(p.latitude, 39.462), "lat {}", p.latitude);
        assert!(close(p.longitude, -77.598), "lon {}", p.longitude);
    }

    #[test]
    fn label_4j_legacy_literal_dot() {
        // research/4J.md: "/POS N5043.5E01121.8" → 50°43.5' / 11°21.8'.
        let p = decode(
            "4J",
            "4J01 POSWX 0318/20 ETAD/ETAD .00318S\n/POS N5043.5E01121.8/OVR 0817",
        )
        .unwrap();
        assert!(close(p.latitude, 50.0 + 43.5 / 60.0), "lat {}", p.latitude);
        assert!(close(p.longitude, 11.0 + 21.8 / 60.0), "lon {}", p.longitude);
    }

    #[test]
    fn label_22_dms() {
        // Same aircraft and second as the label 21 fix 39.694 / -75.344.
        let p = decode("22", "N 394138W 752038,-------,140706,11549, ,      , ,M  1,31175  14,  79,").unwrap();
        assert!(close(p.latitude, 39.6939), "{}", p.latitude);
        assert!(close(p.longitude, -75.3439), "{}", p.longitude);
        let p = decode("22", "S 335612E1511038,-------,140706,11549, ,      , ,M  1,31175  14,  79,").unwrap();
        assert!(close(p.latitude, -33.9367) && close(p.longitude, 151.1772));
        // Minutes or seconds of 60 and above, and other field counts.
        assert!(decode("22", "N 396038W 752038,-------,140706,11549, ,      , ,M  1,31175  14,  79,").is_none());
        assert!(decode("22", "N 394138W 752038,-------,140706").is_none());
        assert!(decode("22", "OFF01YX5763/21212240KDCAKLGA224047  77").is_none());
    }

    #[test]
    fn rejects_non_position() {
        assert!(decode("20", "RST something").is_none());
        assert!(decode("H1", "#DFB engine data").is_none());
        assert!(decode("Q0", "").is_none());
        assert!(decode("4J", "no position here").is_none());
    }

    #[test]
    fn scaled_vs_decimal_minutes_differ() {
        // The same digits decode differently per convention; this guards
        // against using the wrong one.
        let scaled = decode_scaled("N43312W123174").unwrap();
        let dm = decode_decimal_minutes("N43312W123174").unwrap();
        assert!(close(scaled.latitude, 43.312));
        assert!(close(dm.latitude, 43.52));
    }
}
