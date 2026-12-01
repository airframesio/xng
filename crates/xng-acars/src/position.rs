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
//! Also read, ported from acars-decoder-typescript `Label_15_FST`,
//! `Label_5Z_OS` and `Label_H1_SWA_Snapshot`: label 15 `FST01` (British
//! Airways; degrees then decimals, five or six latitude digits and seven
//! longitude digits), label 5Z `OS <station> /POS` (American; `N037385` =
//! 37° 38.5′) and the Southwest H1 `72740` snapshot (`N4128.0,W07416.0`).

use serde::Serialize;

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
        // H1 POS: "POS" preamble, comma-separated, field 0 decimal-minutes.
        "H1" if text.starts_with("72740,") => decode_swa_snapshot(text),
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
        _ => None,
    }
}

fn valid(p: Position) -> Option<Position> {
    (p.latitude.abs() <= 90.0 && p.longitude.abs() <= 180.0).then_some(p)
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
