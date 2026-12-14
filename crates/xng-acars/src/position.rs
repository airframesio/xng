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
//! Also read, ported from acars-decoder-typescript `Label_15_FST`,
//! `Label_5Z_OS` and `Label_H1_SWA_Snapshot`: label 15 `FST01` (British
//! Airways; degrees then decimals, five or six latitude digits and seven
//! longitude digits), label 5Z `OS <station> /POS` (American; `N037385` =
//! 37° 38.5′) and the Southwest H1 `72740` snapshot (`N4128.0,W07416.0`).
//!
//! Also ported from acars-decoder-typescript: the Southwest `82740` and
//! `74302` snapshots (same second line as `72740`), Jetstar label 3L
//! (`S 33.984/E151.553 /UTC 0004`), Cathay label 32 `APR,V03`/`APR,V04`,
//! JetBlue label 36 `28,E,`, label 16 `POS02` and label 12 `ETR01`
//! (`Label_3L_POS`, `Label_32_APR`, `Label_36_JBU_POS`, `Label_16_POS02`,
//! `Label_12_ETR`).
//!
//! Round 4 (December 2026, module `round4`): label 16 TOD, the label 17
//! comma report, China Southern 18 `POX,`, Frontier 21, Finnair 38,
//! Aeroflot 27 `POS01`, Korean Air 41, China Eastern 11 `POS CAS`, Air
//! France 2F, KLM H1 `(POS-...)`, label 80 `POSRPT` `/POS` tags and the
//! SkyWest label 12 `P,E,` short form. Ports of acars-decoder-typescript
//! `Label_16_TOD`, `Label_17_POS`, `Label_18_POX`, `Label_21_POS`,
//! `Label_38_POS`, `Label_27_POS01`, `Label_41_POS`, `Label_11_POS`,
//! `Label_2F_POS`, `Label_H1_Paren`, `Label_80` and `Label_32_CSV_POS`; all
//! test `tests/fixtures/position-round4-fixtures.json`.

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
        "H1" if ["72740,", "82740,", "74302,"]
            .iter()
            .any(|p| text.starts_with(p)) =>
        {
            decode_swa_snapshot(text)
        }
        "H1" if text.starts_with("(POS-") => round4::icao_paren(text),
        "H1" => {
            let body = text.strip_prefix("POS")?;
            let first = body.split(',').next()?;
            decode_decimal_minutes(first)
        }
        // 4J: either the slash-IEI form (".../PSN39277W077359,..." or
        // ".../POS N5043.5E01121.8") or the legacy free text.
        "4J" => decode_4j(text),
        // Label 22: "N 394138W 752038,-------,140706,11549,...", 11 comma
        // fields, the first DDMMSS (degrees, minutes, seconds).
        "22" => {
            let fields: Vec<&str> = text.split(',').collect();
            if fields.len() != 11 {
                return None;
            }
            decode_dms(fields[0])
        }
        "15" => decode_fst01(text),
        "5Z" => decode_5z_os(text),
        "3L" => decode_3l(text),
        "10" => decode_10_slash(text),
        "32" => decode_apr(text).or_else(|| report(label, text).map(|r| r.position)),
        "36" => decode_jbu(text),
        "16" => decode_pos02(text)
            .or_else(|| round4::label_16_tod(text))
            .or_else(|| report(label, text).map(|r| r.position)),
        "12" => decode_etr(text).or_else(|| round4::skywest_csv(text)),
        "17" => round4::label_17(text).or_else(|| report(label, text).map(|r| r.position)),
        "18" => round4::pox(text),
        "21" => round4::frontier_21(text),
        "38" => round4::finnair_38(text),
        "27" => round4::aeroflot_pos01(text),
        "41" => round4::korean_41(text),
        "11" => round4::china_eastern_11(text),
        "2F" => round4::air_france_2f(text),
        "80" => round4::posrpt_80(text),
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

/// `FST01EGLLDNAAN481099E0005807370...`: two ICAO codes, then the
/// hemisphere, latitude digits (whole degrees then decimals, 5 or 6 digits),
/// hemisphere and seven longitude digits (four decimals).
fn decode_fst01(text: &str) -> Option<Position> {
    let b = text.as_bytes();
    if !text.starts_with("FST01") || b.len() < 13 + 1 + 5 + 1 + 7 {
        return None;
    }
    if !b[5..13].iter().all(u8::is_ascii_uppercase) {
        return None;
    }
    let lat_sign = match b[13] {
        b'N' => 1.0,
        b'S' => -1.0,
        _ => return None,
    };
    let lat_len = b[14..].iter().take_while(|c| c.is_ascii_digit()).count();
    if !(5..=6).contains(&lat_len) {
        return None;
    }
    let lon_at = 14 + lat_len;
    let lon_sign = match b.get(lon_at)? {
        b'E' => 1.0,
        b'W' => -1.0,
        _ => return None,
    };
    let lon_digits = text.get(lon_at + 1..lon_at + 8)?;
    if !lon_digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let lat: f64 = text[14..lon_at].parse().ok()?;
    let lon: f64 = lon_digits.parse().ok()?;
    valid(Position {
        latitude: lat_sign * lat / 10f64.powi(lat_len as i32 - 2),
        longitude: lon_sign * lon / 10_000.0,
    })
}

/// `N037385` / `W157425`: hemisphere, three degree digits, minutes and
/// tenths of a minute.
fn ddd_mm_m(field: &str, lat: bool) -> Option<f64> {
    let b = field.as_bytes();
    if b.len() != 7 || !b[1..].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let sign = match (b[0], lat) {
        (b'N', true) | (b'E', false) => 1.0,
        (b'S', true) | (b'W', false) => -1.0,
        _ => return None,
    };
    let deg: f64 = field[1..4].parse().ok()?;
    let min: f64 = field[4..7].parse::<f64>().ok()? / 10.0;
    (min < 60.0).then_some(sign * (deg + min / 60.0))
}

/// `OS KBDL /POS043329,N037385,W077219, 36985,...`: American label 5Z
/// position report sent to an operations station.
fn decode_5z_os(text: &str) -> Option<Position> {
    let rest = text.strip_prefix("OS ")?;
    let (_, body) = rest.split_once(" /POS")?;
    let mut fields = body.split(',');
    let time = fields.next()?;
    if time.len() != 6 || !time.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    valid(Position {
        latitude: ddd_mm_m(fields.next()?.trim(), true)?,
        longitude: ddd_mm_m(fields.next()?.trim(), false)?,
    })
}

/// `N4128.0` / `W07416.0`: degrees and decimal minutes.
fn deg_decimal_minutes(field: &str, lat: bool) -> Option<f64> {
    let (sign, rest) = match (field.as_bytes().first()?, lat) {
        (b'N', true) | (b'E', false) => (1.0, &field[1..]),
        (b'S', true) | (b'W', false) => (-1.0, &field[1..]),
        _ => return None,
    };
    let deg_digits = if lat { 2 } else { 3 };
    if rest.len() != deg_digits + 4 || rest.as_bytes()[deg_digits + 2] != b'.' {
        return None;
    }
    Some(sign * parse_deg_min(rest, deg_digits)?)
}

/// Southwest H1 `72740` snapshot: the second line is
/// `hh.mm.ss,phase,?,alt,CAS,Mach,SAT,TAT,N4128.0,W07416.0,gross weight`.
fn decode_swa_snapshot(text: &str) -> Option<Position> {
    // Lines end in CRLF, LF or a bare CR.
    let line = text.split(['\r', '\n']).filter(|l| !l.is_empty()).nth(1)?;
    let f: Vec<&str> = line.split(',').collect();
    if f.len() != 11 {
        return None;
    }
    valid(Position {
        latitude: deg_decimal_minutes(f[8], true)?,
        longitude: deg_decimal_minutes(f[9], false)?,
    })
}

/// `N47442W122183`: hemisphere, degrees, minutes and tenths of a minute,
/// exactly 13 characters (label 16 `POS02`, label 12 `ETR01`).
fn packed_dmm(s: &str) -> Option<Position> {
    let b = s.as_bytes();
    if b.len() != 13
        || !b[1..6].iter().all(u8::is_ascii_digit)
        || !b[7..].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let part = |d: &str, deg_digits: usize| -> Option<f64> {
        let deg: f64 = d[..deg_digits].parse().ok()?;
        let min: f64 = d[deg_digits..].parse::<f64>().ok()? / 10.0;
        (min < 60.0).then_some(deg + min / 60.0)
    };
    let lat_sign = match b[0] {
        b'N' => 1.0,
        b'S' => -1.0,
        _ => return None,
    };
    let lon_sign = match b[6] {
        b'E' => 1.0,
        b'W' => -1.0,
        _ => return None,
    };
    valid(Position {
        latitude: lat_sign * part(&s[1..6], 2)?,
        longitude: lon_sign * part(&s[7..13], 3)?,
    })
}

/// `N 36.589` / `S33.984`: hemisphere, optional space, decimal degrees with
/// three decimals.
fn signed_decimal(field: &str, lat: bool) -> Option<f64> {
    let b = field.as_bytes();
    let sign = match (*b.first()?, lat) {
        (b'N', true) | (b'E', false) => 1.0,
        (b'S', true) | (b'W', false) => -1.0,
        _ => return None,
    };
    let num = field[1..].strip_prefix(' ').unwrap_or(&field[1..]);
    let (deg, dec) = num.split_once('.')?;
    let max_deg = if lat { 2 } else { 3 };
    if deg.is_empty()
        || deg.len() > max_deg
        || dec.len() != 3
        || !deg.bytes().chain(dec.bytes()).all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some(sign * num.parse::<f64>().ok()?)
}

/// Jetstar label 3L: `S 33.984/E151.553 /UTC 0004`, also with spaces
/// around the slashes (`S 21.940 / E 147.806  / UTC 2146`).
fn decode_3l(text: &str) -> Option<Position> {
    static RE3L: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^([NS])\s*(\d{1,2}\.\d{3})\s*/\s*([EW])\s*(\d{1,3}\.\d{3})\s*/\s*UTC\s+(?:[01]\d|2[0-3])[0-5]\d\s*$",
        )
        .unwrap()
    });
    let c = RE3L.captures(text)?;
    let lat: f64 = c[2].parse().ok()?;
    let lon: f64 = c[4].parse().ok()?;
    valid(Position {
        latitude: if &c[1] == "S" { -lat } else { lat },
        longitude: if &c[3] == "W" { -lon } else { lon },
    })
}

/// Label 10 slash report: `/N39.182/W077.217/10/0.42/180/055/KIAD/0004/...`
/// (17 or more `/` fields), the position in degrees and decimal minutes
/// (`N39.182` is 39 deg 18.2 min). Minutes of 60 or more give no position.
fn decode_10_slash(text: &str) -> Option<Position> {
    let parts: Vec<&str> = text.split('/').collect();
    if !text.starts_with('/') || parts.len() < 17 {
        return None;
    }
    let dm = |field: &str, hemis: [u8; 2], deg_digits: usize| -> Option<f64> {
        let b = field.as_bytes();
        let sign = match *b.first()? {
            c if c == hemis[0] => 1.0,
            c if c == hemis[1] => -1.0,
            _ => return None,
        };
        let rest = &field[1..];
        let (deg, min) = rest.split_once('.')?;
        if deg.len() != deg_digits
            || min.len() != 3
            || !deg.bytes().chain(min.bytes()).all(|c| c.is_ascii_digit())
        {
            return None;
        }
        let min: f64 = min.parse::<f64>().ok()? / 10.0;
        if min >= 60.0 {
            return None;
        }
        Some(sign * (deg.parse::<f64>().ok()? + min / 60.0))
    };
    valid(Position {
        latitude: dm(parts[1], *b"NS", 2)?,
        longitude: dm(parts[2], *b"EW", 3)?,
    })
}

/// Cathay label 32 `APR,V03,CX 327320261130 1,KMIA,PANC,N050.028,W113.507,
/// 34001, 545` and `APR,V04,CX 105 20261201 1,0-37.841,+144.784,038,009500`.
fn decode_apr(text: &str) -> Option<Position> {
    let f: Vec<&str> = text.trim().split(',').collect();
    if f.first() != Some(&"APR") {
        return None;
    }
    let head = f.get(2)?.as_bytes();
    // seven characters of flight, YYYYMMDD, space, digit
    if head.len() != 17
        || !head[7..15].iter().all(u8::is_ascii_digit)
        || head[15] != b' '
        || !head[16].is_ascii_digit()
    {
        return None;
    }
    let sign_dec = |v: &str, max_deg: usize| -> Option<f64> {
        let (sign, num) = match v.as_bytes().first()? {
            b'+' => (1.0, &v[1..]),
            b'-' => (-1.0, &v[1..]),
            _ => return None,
        };
        let (deg, dec) = num.split_once('.')?;
        if deg.is_empty() || deg.len() > max_deg || dec.len() != 3 {
            return None;
        }
        Some(sign * num.parse::<f64>().ok()?)
    };
    match (f[1], f.len()) {
        ("V03", 9) => {
            // DDD.MMm: degrees, then minutes and tenths of a minute
            // (`N044.523` is 44 deg 52.3 min), not decimal degrees.
            let fixed = |v: &str, lat: bool| -> Option<f64> {
                let b = v.as_bytes();
                let sign = match (*b.first()?, lat) {
                    (b'N', true) | (b'E', false) => 1.0,
                    (b'S', true) | (b'W', false) => -1.0,
                    _ => return None,
                };
                if b.len() != 8 || b[4] != b'.' || !v[1..4].bytes().chain(v[5..].bytes()).all(|c| c.is_ascii_digit()) {
                    return None;
                }
                let deg: f64 = v[1..4].parse().ok()?;
                let min: f64 = format!("{}.{}", &v[5..7], &v[7..]).parse().ok()?;
                if min >= 60.0 {
                    return None;
                }
                Some(sign * (deg + min / 60.0))
            };
            valid(Position {
                latitude: fixed(f[5], true)?,
                longitude: fixed(f[6], false)?,
            })
        }
        ("V04", 7) => {
            let lat = f[3];
            if !lat.as_bytes().first()?.is_ascii_digit() {
                return None;
            }
            valid(Position {
                latitude: sign_dec(&lat[1..], 2)?,
                longitude: sign_dec(f[4], 3)?,
            })
        }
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

/// JetBlue label 36 `28,E,01DEC26,010824,N 36.589,W 78.066,36030,...` (also
/// `N3826.2,W07632.5`, degrees and decimal minutes).
fn decode_jbu(text: &str) -> Option<Position> {
    let f: Vec<&str> = text.trim().split(',').collect();
    if f.len() < 10 || f[0] != "28" || f[1] != "E" {
        return None;
    }
    let lat = signed_decimal(f[4], true).or_else(|| deg_decimal_minutes(f[4], true))?;
    let lon = signed_decimal(f[5], false).or_else(|| deg_decimal_minutes(f[5], false))?;
    valid(Position {
        latitude: lat,
        longitude: lon,
    })
}

/// `<flight>/30DDhhmm<orig><dest>`: returns what follows the destination.
fn packed_header(text: &str) -> Option<&str> {
    let (flight, rest) = text.split_once('/')?;
    let b = rest.as_bytes();
    if !(3..=8).contains(&flight.len())
        || b.len() < 16
        || !b[..8].iter().all(u8::is_ascii_digit)
        || !b[8..16].iter().all(u8::is_ascii_uppercase)
    {
        return None;
    }
    Some(&rest[16..])
}

/// Label 16 `POS02    ASA101/30010013EGLLKSEA` then
/// `N47442W122183,5372,001300,...`.
fn decode_pos02(text: &str) -> Option<Position> {
    let mut lines = text.trim().split(['\r', '\n']).filter(|l| !l.is_empty());
    let head = lines.next()?.strip_prefix("POS02")?.trim_start();
    if !packed_header(head)?.is_empty() {
        return None;
    }
    let body = lines.next()?;
    if body.split(',').count() != 13 {
        return None;
    }
    packed_dmm(body.split(',').next()?)
}

/// GoJet label 12 `ETR01G74403/30010000KCAEKORD0043N39561W085244714`: ETA
/// (hhmm), then the position.
fn decode_etr(text: &str) -> Option<Position> {
    let rest = packed_header(text.trim().strip_prefix("ETR01")?)?;
    if rest.len() < 17 || !rest.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
        return None;
    }
    packed_dmm(rest.get(4..17)?)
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

mod round4 {
    use super::{valid, Position};
    use regex::Regex;
    use std::sync::LazyLock;

    fn re(p: &str) -> Regex {
        Regex::new(p).expect("valid regex")
    }

    fn signed(hemi: &str, v: &str) -> Option<f64> {
        let n: f64 = v.trim().parse().ok()?;
        Some(if hemi == "S" || hemi == "W" { -n } else { n })
    }

    fn pos(lat: f64, lon: f64) -> Option<Position> {
        valid(Position {
            latitude: lat,
            longitude: lon,
        })
    }

    fn clock(s: &str) -> bool {
        let b = s.as_bytes();
        (b.len() == 4 || b.len() == 6)
            && b.iter().all(u8::is_ascii_digit)
            && (s[0..2].parse::<u32>().unwrap_or(99) < 24)
            && (s[2..4].parse::<u32>().unwrap_or(99) < 60)
            && (b.len() == 4 || s[4..6].parse::<u32>().unwrap_or(99) < 60)
    }

    static DEC: LazyLock<Regex> =
        LazyLock::new(|| re(r"^\s*([NS])\s*(\d{1,2}\.\d+)\s+([EW])\s*(\d{1,3}\.\d+)\s*$"));
    static TOD_LEAD: LazyLock<Regex> =
        LazyLock::new(|| re(r"^[A-Z0-9]{2,8}/\d{2}[A-Z]{3}\d{2} (\d{2}):(\d{2}):(\d{2})$"));
    static LAT: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*([NS])\s*(\d{1,2}\.\d+)\s*$"));
    static LON: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*([EW])\s*(\d{1,3}\.\d+)\s*$"));

    /// `055918,21170,0655, 158,N 28.896 E 76.382` (also `N 28.363,W 82.087`,
    /// `N3835.95 W07858.88`, a leading `PC0747/08DEC26 05:59:24`, a `/flight`
    /// after the position and Volotea's value after the position).
    pub fn label_16_tod(text: &str) -> Option<Position> {
        let mut f: Vec<String> = text.split(',').map(str::to_string).collect();
        if f.len() == 6 {
            if let (Some(a), Some(b)) = (LAT.captures(&f[4]), LON.captures(&f[5])) {
                let joined = format!("{} {} {} {}", &a[1], &a[2], &b[1], &b[2]);
                f.truncate(4);
                f.push(joined);
            } else if DEC.is_match(&f[4]) {
                f.pop();
            }
        }
        if f.len() != 5 {
            return None;
        }
        let time = match TOD_LEAD.captures(&f[0]) {
            Some(c) => format!("{}{}{}", &c[1], &c[2], &c[3]),
            None => f[0].clone(),
        };
        if !clock(&time) {
            return None;
        }
        let body = f[4].split('/').next()?.trim();
        if let Some(c) = DEC.captures(body) {
            return pos(signed(&c[1], &c[2])?, signed(&c[3], &c[4])?);
        }
        // Degrees and decimal minutes: `N3835.95 W07858.88`.
        let parts: Vec<&str> = body.split_whitespace().collect();
        if parts.len() != 2 {
            return None;
        }
        let dm = |p: &str, hemis: &[u8]| -> Option<f64> {
            let (h, v) = p.split_at(1);
            if !hemis.contains(&h.as_bytes()[0]) {
                return None;
            }
            let n: f64 = v.parse().ok()?;
            let deg = (n / 100.0).trunc();
            let min = n - deg * 100.0;
            (min < 60.0).then(|| signed(h, &(deg + min / 60.0).to_string()))?
        };
        pos(dm(parts[0], b"NS")?, dm(parts[1], b"EW")?)
    }

    static L17: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"^(\d{6}),(-?\d{1,5}),(\d{4}),\s*\d{0,6},([NS])\s*(\d{1,2}\.\d+),([EW])\s*(\d{1,3}\.\d+),\d{2}[A-Z]{3}\d{2},\s*\d{1,5},\s*\d{1,3},\s*[-+]?\s*\d{1,2}\s*$",
        )
    });

    /// `055900,39007,0729, 12320,N 49.037,E 9.659,08DEC26,34310, 54,- 66`.
    pub fn label_17(text: &str) -> Option<Position> {
        let c = L17.captures(text.trim())?;
        if !clock(&c[1]) {
            return None;
        }
        pos(signed(&c[4], &c[5])?, signed(&c[6], &c[7])?)
    }

    static POX_COORD: LazyLock<Regex> = LazyLock::new(|| re(r"^([NSEW])(\d{1,4}\.\d+)$"));

    /// `POX,CSN3097 ,08DEC26,055609,ZGGG,RCTP,N023.63,E0119.88,290,...`.
    pub fn pox(text: &str) -> Option<Position> {
        let mut f: Vec<&str> = text.trim().split(',').collect();
        if f.len() == 18 && f[17].trim().is_empty() {
            f.pop();
        }
        if f.len() != 17 || f[0] != "POX" || !clock(f[3]) || f[3].len() != 6 {
            return None;
        }
        let a = POX_COORD.captures(f[6])?;
        let b = POX_COORD.captures(f[7])?;
        if !matches!(&a[1], "N" | "S") || !matches!(&b[1], "E" | "W") {
            return None;
        }
        pos(signed(&a[1], &a[2])?, signed(&b[1], &b[2])?)
    }

    static F21: LazyLock<Regex> =
        LazyLock::new(|| re(r"^POS([NS])\s*(\d{1,2}\.\d+)([EW])\s*(\d{1,3}\.\d+),"));

    /// Frontier `POSN 33.498W115.566, 124,055924,36998,26032, 57,-51,063742,KPHX`.
    pub fn frontier_21(text: &str) -> Option<Position> {
        if text.split(',').count() != 9 {
            return None;
        }
        let c = F21.captures(text)?;
        pos(signed(&c[1], &c[2])?, signed(&c[3], &c[4])?)
    }

    static AY38: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"^/[A-Z0-9]{2}\d{1,4}[A-Z]?/\d{6}/([EW])\s*(\d{1,3}\.\d+)/([NS])\s*(\d{1,2}\.\d+)/-?\d{1,5}/(?:[^/]*/){6}\s*$",
        )
    });

    /// Finnair `/AY1671/081226/E 15.310/N 54.118/36025/-------/ /- 61/33077/ 96 /100/`.
    pub fn finnair_38(text: &str) -> Option<Position> {
        let c = AY38.captures(text.trim())?;
        pos(signed(&c[3], &c[4])?, signed(&c[1], &c[2])?)
    }

    static AFL27: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"^POS01[A-Z0-9]{3,8}\s*/\d{4}(\d{4})[A-Z]{8} FUEL\s*\d{1,6} TEMP\s*[-+]?\s*\d{1,2} WDIR\s*\d{1,5} WSPD\s*\d{1,3} LAT([NS])\s*(\d{1,2}\.\d+) LON([EW])\s*(\d{1,3}\.\d+) ETA\d{4}(?: [A-Z]{1,5})? ALT\s*-?\d{1,5}\s*$",
        )
    });

    /// Aeroflot `POS01AFL1000 /07080544UUEEUMKK FUEL 81 ... LATN 57.473 LONE 20.414 ETA0619 TUR ALT 33994`.
    pub fn aeroflot_pos01(text: &str) -> Option<Position> {
        let c = AFL27.captures(text.trim())?;
        if !clock(&c[1]) {
            return None;
        }
        pos(signed(&c[2], &c[3])?, signed(&c[4], &c[5])?)
    }

    static KAL41: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"^[A-Z]{4}/[A-Z]{4}/\d{2}[A-Z]{3}\d{2}/(?:[^/]*/){4}(\d{4})/\d{4}/([NS])\s*(\d{1,2}\.\d+)/([EW])\s*(\d{1,3}\.\d+)/-?\d{1,5}/[^/]*/\s*$",
        )
    });

    /// Korean Air `RKSI/VVDN/08DEC26/----/27053/ 44/- 49/0558/0753/N 21.580/E119.282/38002/45400/`.
    pub fn korean_41(text: &str) -> Option<Position> {
        let c = KAL41.captures(text.trim())?;
        if !clock(&c[1]) {
            return None;
        }
        pos(signed(&c[2], &c[3])?, signed(&c[4], &c[5])?)
    }

    static CES11: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"^POS CAS \d{1,3},LAT ([NS])\s*(\d{1,2}\.\d+),LON ([EW])\s*(\d{1,3}\.\d+),.*\bUTC (\d{6})\b",
        )
    });

    /// China Eastern `POS CAS 274,LAT N 26.893,LON E121.157,ALT 32148,...,UTC 055809,...`.
    pub fn china_eastern_11(text: &str) -> Option<Position> {
        let c = CES11.captures(text.trim())?;
        if !clock(&c[5]) {
            return None;
        }
        pos(signed(&c[1], &c[2])?, signed(&c[3], &c[4])?)
    }

    static AFR2F: LazyLock<Regex> =
        LazyLock::new(|| re(r"^(\d{4})([+-]\d{1,4})([+-]\d{1,5})/-?\d{1,5}(?:\s|$)"));

    /// Air France `0557+3976-7211/41348` (hundredths of a degree).
    pub fn air_france_2f(text: &str) -> Option<Position> {
        let c = AFR2F.captures(text.trim())?;
        if !clock(&c[1]) {
            return None;
        }
        let lat: f64 = c[2].parse().ok()?;
        let lon: f64 = c[3].parse().ok()?;
        pos(lat / 100.0, lon / 100.0)
    }

    static PAREN: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"^\(POS-\w+\s+-?(\d{2})(\d{2}\d?)([NS])(\d{3})(\d{2})([EW])/(\d{6})\s+F\d{3}\s+RMK/FUEL\s+\d{1,3}\.\d\s+M\d\.\d{2}\)\s*$",
        )
    });

    /// KLM `(POS-KLM569 -5020N00303E/055331 F370 RMK/FUEL 6.4 M0.81)`; the
    /// latitude minutes may carry tenths (`39117N` = 39 deg 11.7 min).
    pub fn icao_paren(text: &str) -> Option<Position> {
        let c = PAREN.captures(text)?;
        let n = |i: usize| c[i].parse::<f64>().ok();
        let lat_min = if c[2].len() == 3 { n(2)? / 10.0 } else { n(2)? };
        if lat_min >= 60.0 || n(5)? >= 60.0 || !clock(&c[7]) {
            return None;
        }
        let lat = n(1)? + lat_min / 60.0;
        let lon = n(4)? + n(5)? / 60.0;
        pos(
            signed(&c[3], &lat.to_string())?,
            signed(&c[6], &lon.to_string())?,
        )
    }

    static POSRPT: LazyLock<Regex> = LazyLock::new(|| re(r"^\d[0-9A-Z]\d{2} POSRPT "));
    static POS_DM: LazyLock<Regex> =
        LazyLock::new(|| re(r"^([NS])(\d{2})(\d{2}\.\d)([EW])(\d{3})(\d{2}\.\d)$"));
    static POS_THOU: LazyLock<Regex> = LazyLock::new(|| re(r"^([NS])(\d{4,5})([EW])(\d{5,6})$"));

    /// Label 80 `3N01 POSRPT ...` with a `/POS N3239.4W11539.7` (degrees and
    /// decimal minutes) or `/POS N33148W117264` (thousandths) tag.
    pub fn posrpt_80(text: &str) -> Option<Position> {
        if !POSRPT.is_match(text.trim_start()) {
            return None;
        }
        let tag = text
            .split('/')
            .map(str::trim)
            .find_map(|p| p.strip_prefix("POS "))?
            .trim();
        if let Some(c) = POS_DM.captures(tag) {
            let m1: f64 = c[3].parse().ok()?;
            let m2: f64 = c[6].parse().ok()?;
            if m1 >= 60.0 || m2 >= 60.0 {
                return None;
            }
            let lat = c[2].parse::<f64>().ok()? + m1 / 60.0;
            let lon = c[5].parse::<f64>().ok()? + m2 / 60.0;
            return pos(
                signed(&c[1], &lat.to_string())?,
                signed(&c[4], &lon.to_string())?,
            );
        }
        let c = POS_THOU.captures(tag)?;
        let lat = c[2].parse::<f64>().ok()? / 1000.0;
        let lon = c[4].parse::<f64>().ok()? / 1000.0;
        pos(
            signed(&c[1], &lat.to_string())?,
            signed(&c[3], &lon.to_string())?,
        )
    }

    static SKW: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"^P,[A-Z],\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2},\d*,[A-Z],([NS])\s*(\d{1,2}\.\d+)\s+([EW])\s*(\d{1,3}\.\d+),\s*$",
        )
    });

    /// SkyWest label 12 `P,E,2026-12-08 05:59:05,4650,R,N 38.798 W 104.699,`.
    pub fn skywest_csv(text: &str) -> Option<Position> {
        let c = SKW.captures(text.trim())?;
        pos(signed(&c[1], &c[2])?, signed(&c[3], &c[4])?)
    }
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
    fn fst01_short_and_long_haul() {
        let p = decode(
            "15",
            "FST01LSGGEGLLN51156E0002939129  22  22     25245      312  15541535",
        )
        .unwrap();
        assert!(close(p.latitude, 51.156) && close(p.longitude, 0.2939));
        let p = decode(
            "15",
            "FST01EGLLKDFWN360723W0941883380 126 637 M54C072066194187450  00560011",
        )
        .unwrap();
        assert!(close(p.latitude, 36.0723) && close(p.longitude, -94.1883));
        assert!(decode("15", "FST01EGLLKJFKN951560W0002939129").is_none());
        assert!(decode("15", "REQPOS").is_none());
    }

    #[test]
    fn label_5z_os_position() {
        let p = decode(
            "5Z",
            "OS PHNL /POS053128,N021026,W157425, 10041,452,309, 11 ,168120,127,013,0114",
        )
        .unwrap();
        assert!(close(p.latitude, 21.0433) && close(p.longitude, -157.7083));
        assert!(decode("5Z", "OS KDFW /IR KDFW0653").is_none());
        assert!(decode("5Z", "OS KBDL /POS043329,N037785,W077219, 36985").is_none());
    }

    #[test]
    fn swa_snapshot_position() {
        let t = "72740,0944,B737-700,261130,WN4801,KPIT,KDAL,2919,SW2501\r\n15.33.46,CR,1498,35983,263.2,.794,-53.5,-25.8,N4014.7,W08215.7,139760\r\n   0.67,FHP,AIR";
        let p = decode("H1", t).unwrap();
        assert!(close(p.latitude, 40.245) && close(p.longitude, -82.2617));
        let bare_cr = t.replace("\r\n", "\r");
        let p = decode("H1", &bare_cr).unwrap();
        assert!(close(p.latitude, 40.245) && close(p.longitude, -82.2617));
    }

    #[test]
    fn swa_82740_and_74302_snapshots() {
        let t = "82740,8906,B737-8MAX,261201,WN3138,KMSY,KAUS,1870,SM2502\r\n00.13.32,AP,2570,00626,151.0,.230,+014.8,0018.0,N3012.7,W09739.8,142880\r\n  90.35,FHP,AIR";
        let p = decode("H1", t).unwrap();
        assert!(close(p.latitude, 30.2117) && close(p.longitude, -97.6633));
        let t = "74302,0948,B737-700,261201,WN0320,KDAL,KMCO,1406,SW2501\r\n00.01.01,TO,0500,02240,190.7,.299,009.3,014.3,N3248.9,W09649.2,126040\r\n1959,021.6";
        let p = decode("H1", t).unwrap();
        assert!(close(p.latitude, 32.815) && close(p.longitude, -96.82));
    }

    #[test]
    fn jetstar_3l() {
        let p = decode("3L", "S 33.984/E151.553 /UTC 0004").unwrap();
        assert!(close(p.latitude, -33.984) && close(p.longitude, 151.553));
        assert!(decode("3L", "S 93.984/E151.553 /UTC 0004").is_none());
    }

    #[test]
    fn cathay_apr() {
        let p = decode("32", "APR,V04,CX 105 20261201 1,0-37.841,+144.784,038,009500").unwrap();
        assert!(close(p.latitude, -37.841) && close(p.longitude, 144.784));
        let p = decode("32", "APR,V03,CX 327320261130 1,KMIA,PANC,N050.028,W113.507,34001, 545").unwrap();
        assert!(close(p.latitude, 50.046_667) && close(p.longitude, -113.845)); // DDD.MMm
        assert!(decode("32", "APR,V09,CX 105 20261201 1,0-37.841,+144.784").is_none());
    }

    #[test]
    fn jetblue_36() {
        let p = decode("36", "28,E,01DEC26,010824,N 36.589,W 78.066,36030, 12320,KMCO,KLGA,KLGA,31/,/").unwrap();
        assert!(close(p.latitude, 36.589) && close(p.longitude, -78.066));
        let p = decode("36", "28,E,01DEC26,003330,N3826.2,W07632.5,36997,8000,KTPA,KBOS,KBOS,27/,/").unwrap();
        assert!(close(p.latitude, 38.437) && close(p.longitude, -76.5417));
    }

    #[test]
    fn pos02_and_etr01() {
        let p = decode("16", "POS02    ASA101/30010013EGLLKSEA\r\nN47442W122183,5372,001300,+176,-145,36,195,0019,-536,207,0.348,+3,24.0").unwrap();
        assert!(close(p.latitude, 47.7367) && close(p.longitude, -122.305));
        let p = decode("12", "ETR01G74403/30010000KCAEKORD0043N39561W085244714").unwrap();
        assert!(close(p.latitude, 39.935) && close(p.longitude, -85.4067));
        assert!(decode("12", "ETR01G74403/30010000KCAEKORD0043N39961W085244714").is_none());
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
