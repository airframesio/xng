//! Meteo-Radiy MRZ-H1 (MP3-H1) radiosondes.
//!
//! Air interface: 2-FSK, Manchester at 2399 half-bit symbols a second
//! (bit 1 = high then low), bytes MSB first. A frame is `AA BF 35`, 45
//! protected bytes, a CRC-16 and `AA AA`, and is sent several times a
//! second. The CRC is CRC-16/MODBUS (reflected polynomial 0xA001, initial
//! value 0xFFFF) over bytes 3..48, sent little-endian.
//!
//! | offset | field |
//! |---|---|
//! | 3 | low nibble: configuration slot (0..15) |
//! | 4 | UTC hour, minute, second |
//! | 8 / 12 / 16 | ECEF X / Y / Z, i32 centimeters |
//! | 20 / 22 / 24 | ECEF velocity X / Y / Z, i16 cm/s |
//! | 26 | satellites |
//! | 29 / 31 | temperature / humidity, i16 x 100 |
//! | 44 | configuration value for the slot, u32 |
//!
//! Integers are little-endian. Slots 12 and 13 carry the sonde and sensor
//! serial numbers, slot 15 the date (`ddmmyy`). A variant sends latitude,
//! longitude (i32 x 10^6), altitude above mean sea level (i32 cm), speed
//! and course at 7..23 instead of ECEF and is three bytes shorter; it is
//! marked by `FF FF` at 30.

use crate::frame::ecef_to_geodetic;
use crate::fsk::{bits_from_str, hamming_to_pattern};
use crate::imet::nearest_day;
use crate::report::{GpsFix, SondeReport};
use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};
use serde_json::json;

/// Manchester half-bit symbols per second.
pub const BAUD: f64 = 2399.0;
/// Preamble end and frame start (`... 1010 1111`), one half-bit per
/// character.
pub const RAW_HEADER: &str = "10011001100110011001100110011001100110101010";
const HEADER_TOL: u32 = 5;
/// Header half-bits that are already frame byte 0 (`AA`) and byte 1.
const FRAME_START: usize = 16;
pub const FRAME_LEN: usize = 51;
const CRC_LEN_ECEF: usize = 45;
const CRC_LEN_LATLON: usize = 42;
/// Copies of a frame (one every 2 s, 6 copies) summed at most this far
/// apart, in frames.
const COMBINE_SPAN: u64 = 6;

/// Hard decisions on soft bits, packed MSB first.
fn pack(soft: &[f32]) -> Vec<u8> {
    soft.chunks_exact(8)
        .map(|c| c.iter().fold(0u8, |v, &b| (v << 1) | (b >= 0.0) as u8))
        .collect()
}

/// CRC-16/MODBUS.
pub fn crc16(bytes: &[u8]) -> u16 {
    let mut r = 0xFFFFu16;
    for &b in bytes {
        r ^= b as u16;
        for _ in 0..8 {
            r = if r & 1 != 0 {
                (r >> 1) ^ 0xA001
            } else {
                r >> 1
            };
        }
    }
    r
}

/// Protected length (45, or 42 for the lat/lon variant) when the frame's
/// CRC holds.
pub fn crc_len(f: &[u8]) -> Option<usize> {
    if f.len() < FRAME_LEN || f[..3] != [0xAA, 0xBF, 0x35] {
        return None;
    }
    let n = if f[30] == 0xFF && f[31] == 0xFF {
        CRC_LEN_LATLON
    } else {
        CRC_LEN_ECEF
    };
    (crc16(&f[3..3 + n]) == u16::from_le_bytes([f[3 + n], f[4 + n]])).then_some(n)
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn le16(b: &[u8]) -> i16 {
    i16::from_le_bytes([b[0], b[1]])
}

fn round(v: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (v * p).round() / p
}

/// ECEF velocity to (speed, course, climb) at a position.
fn enu(v: [f64; 3], lat: f64, lon: f64) -> (f64, f64, f64) {
    let (sp, cp) = lat.to_radians().sin_cos();
    let (sl, cl) = lon.to_radians().sin_cos();
    let n = -v[0] * sp * cl - v[1] * sp * sl + v[2] * cp;
    let e = -v[0] * sl + v[1] * cl;
    let u = v[0] * cp * cl + v[1] * cp * sl + v[2] * sp;
    let mut course = e.atan2(n).to_degrees();
    if course < 0.0 {
        course += 360.0;
    }
    (e.hypot(n), course, u)
}

/// Streaming MRZ decoder on soft Manchester half-bit symbols.
pub struct MrzDecoder {
    header: Vec<u8>,
    window: Vec<f32>,
    captures: Vec<(Vec<f32>, bool)>,
    seen: u64,
    hold_until: u64,
    /// Configuration values by slot.
    cfg: [Option<u32>; 16],
    last_time: Option<[u8; 3]>,
    /// Sums of recent copies that failed the CRC (soft bits, symbol index of
    /// the last copy added, copies summed).
    combos: Vec<(Vec<f32>, u64, u32)>,
    /// Date used until the sonde sends its own (normally today).
    pub date: Option<NaiveDate>,
    /// Every CRC-checked frame, when set (fixture dumps).
    pub tap: Option<Vec<Vec<u8>>>,
}

impl Default for MrzDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl MrzDecoder {
    pub fn new() -> Self {
        Self {
            header: bits_from_str(RAW_HEADER),
            window: Vec::new(),
            captures: Vec::new(),
            seen: 0,
            hold_until: 0,
            cfg: [None; 16],
            last_time: None,
            combos: Vec::new(),
            date: None,
            tap: None,
        }
    }

    /// Feed soft half-bit symbols; returns a report per new second.
    pub fn process(&mut self, soft: &[f32]) -> Vec<SondeReport> {
        let mut out = Vec::new();
        let hl = self.header.len();
        let need = 2 * 8 * FRAME_LEN;
        for &s in soft {
            self.seen += 1;
            let mut done = Vec::new();
            self.captures.retain_mut(|(buf, inv)| {
                buf.push(s);
                if buf.len() == need {
                    done.push((std::mem::take(buf), *inv));
                    false
                } else {
                    true
                }
            });
            for (buf, inv) in done {
                // Soft bits, positive = 1.
                let soft_bits: Vec<f32> = buf
                    .chunks_exact(2)
                    .map(|p| if inv { p[1] - p[0] } else { p[0] - p[1] })
                    .collect();
                if let Some(r) = self.handle_soft(soft_bits) {
                    out.push(r);
                }
            }
            if self.window.len() == hl {
                self.window.remove(0);
            }
            self.window.push(s);
            if self.window.len() < hl || self.seen < self.hold_until {
                continue;
            }
            let d = hamming_to_pattern(&self.window, &self.header, false);
            let di = hamming_to_pattern(&self.window, &self.header, true);
            if d.min(di) <= HEADER_TOL {
                let mut buf = Vec::with_capacity(need);
                buf.extend_from_slice(&self.window[FRAME_START..]);
                self.captures.push((buf, di < d));
                // The preamble repeats every 2 bits, so a match 2 bits early is
                // common: keep looking, and let the CRC pick.
                self.hold_until = self.seen + 1;
            }
        }
        out
    }

    /// One captured copy as soft bits. A copy that fails the CRC is summed
    /// with the earlier failed copies of the same frame (the sonde sends
    /// each frame several times), which often recovers it.
    fn handle_soft(&mut self, soft: Vec<f32>) -> Option<SondeReport> {
        let frame = pack(&soft);
        if crc_len(&frame).is_some() {
            self.combos.clear();
            return self.handle_frame(&frame);
        }
        let now = self.seen;
        self.combos
            .retain(|(_, at, _)| now - at <= COMBINE_SPAN * 2 * 8 * FRAME_LEN as u64);
        let hard: Vec<bool> = soft.iter().map(|x| *x >= 0.0).collect();
        // Copies of one frame differ in a few bits; other alignments and
        // other frames in many.
        let same = self.combos.iter().position(|(sum, _, _)| {
            sum.iter()
                .zip(&hard)
                .filter(|(a, b)| (**a >= 0.0) != **b)
                .count()
                <= 8 * FRAME_LEN / 10
        });
        let Some(i) = same else {
            if self.combos.len() == 4 {
                self.combos.remove(0);
            }
            self.combos.push((soft, now, 1));
            return None;
        };
        let (sum, at, n) = &mut self.combos[i];
        sum.iter_mut().zip(&soft).for_each(|(a, b)| *a += b);
        *at = now;
        *n += 1;
        let frame = pack(sum);
        if crc_len(&frame).is_some() {
            self.combos.remove(i);
            return self.handle_frame(&frame);
        }
        None
    }

    /// Handle one frame: keep its configuration value, and report it if it
    /// is the first good copy of its second.
    pub fn handle_frame(&mut self, f: &[u8]) -> Option<SondeReport> {
        let n = crc_len(f)?;
        if let Some(tap) = &mut self.tap {
            tap.push(f[..FRAME_LEN].to_vec());
        }
        // The lat/lon variant moves everything after the position up by 3.
        let o = if n == CRC_LEN_ECEF { 0 } else { 3 };
        self.cfg[(f[3] & 0xF) as usize] = Some(le32(&f[44 - o..]));
        let time = [f[4], f[5], f[6]];
        if self.last_time == Some(time) {
            return None;
        }
        self.last_time = Some(time);
        let tod = NaiveTime::from_hms_opt(time[0] as u32, time[1] as u32, time[2] as u32)?;
        let date = self.cfg[15]
            .and_then(|v| {
                NaiveDate::from_ymd_opt(2000 + (v % 100) as i32, v / 100 % 100, v / 10_000 % 100)
            })
            .or(self.date);
        let when = match date {
            Some(d) => Utc.from_utc_datetime(&d.and_time(tod)),
            None => nearest_day(tod, Utc::now()),
        };

        let gps = if o == 0 {
            let x = |k: usize| le32(&f[8 + 4 * k..]) as i32 as f64 / 100.0;
            let (lat, lon, alt) = ecef_to_geodetic(x(0), x(1), x(2));
            let v = [0, 1, 2].map(|k| le16(&f[20 + 2 * k..]) as f64 / 100.0);
            let (speed, course, climb) = enu(v, lat, lon);
            (-1000.0..=80_000.0).contains(&alt).then(|| GpsFix {
                lat: round(lat, 6),
                lon: round(lon, 6),
                alt_m: round(alt, 2),
                speed_ms: Some(round(speed, 2)),
                course_deg: Some(round(course, 1)),
                climb_ms: Some(round(climb, 2)),
                num_sv: Some(f[26] as u32),
                alt_ref: Some("ellipsoid"),
            })
        } else {
            let lat = le32(&f[7..]) as i32 as f64 * 1e-6;
            let lon = le32(&f[11..]) as i32 as f64 * 1e-6;
            let alt = le32(&f[15..]) as i32 as f64 / 100.0;
            let speed = le16(&f[19..]) as f64 / 100.0;
            let course = u16::from_le_bytes([f[21], f[22]]) as f64 / 100.0;
            ((-1000.0..=80_000.0).contains(&alt) && (-90.0..=90.0).contains(&lat)).then(|| GpsFix {
                lat: round(lat, 6),
                lon: round(lon, 6),
                alt_m: round(alt, 2),
                speed_ms: Some(speed),
                course_deg: Some(course),
                num_sv: Some(f[23] as u32),
                alt_ref: Some("msl"),
                ..Default::default()
            })
        };
        let temp = le16(&f[29 - o..]) as f64 / 100.0;
        let rh = le16(&f[31 - o..]) as f64 / 100.0;
        let serial = match (self.cfg[12], self.cfg[13]) {
            (Some(c), Some(d)) if c > 0 && d > 0 => Some(format!("{c}-{d}")),
            _ => None,
        };
        Some(SondeReport {
            kind: "mrz",
            serial,
            subtype: Some("MRZ-H1".into()),
            gps_pos: gps.filter(|g| g.lat != 0.0 || g.lon != 0.0),
            datetime: Some(when),
            temp_c: (-120.0..=60.0).contains(&temp).then_some(temp),
            humidity_pct: (0.0..=100.0).contains(&rh).then_some(rh),
            extra: Some(json!({
                "config_slot": f[3] & 0xF,
                "date_from_sonde": self.cfg[15].is_some(),
            })),
            crc_ok: true,
            raw: f[..FRAME_LEN].to_vec(),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_is_modbus() {
        assert_eq!(crc16(b"123456789"), 0x4B37);
    }

    #[test]
    fn header_is_the_preamble_then_aa_bf() {
        // Manchester (1 = high, low) of 1010...10 1111, the start of AA BF.
        let bits: String = RAW_HEADER
            .as_bytes()
            .chunks(2)
            .map(|p| if p == b"10" { '1' } else { '0' })
            .collect();
        assert_eq!(bits, "1010101010101010101111");
        assert_eq!(&bits[FRAME_START / 2..], "10101010101111");
    }

    #[test]
    fn failed_copies_are_combined() {
        let l = include_str!("../../tests/data/mrz_frames.txt")
            .lines()
            .next()
            .unwrap();
        let f: Vec<u8> = (0..l.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&l[i..i + 2], 16).unwrap())
            .collect();
        let soft: Vec<f32> = f
            .iter()
            .flat_map(|b| {
                (0..8)
                    .rev()
                    .map(move |i| if (b >> i) & 1 == 1 { 1.0 } else { -1.0 })
            })
            .collect();
        let mut d = MrzDecoder::new();
        // Three copies, each with a different weakly wrong bit: none passes
        // alone, their sum does.
        let mut out = Vec::new();
        for k in 0..3 {
            let mut c = soft.clone();
            c[40 + 50 * k] *= -0.3;
            assert!(crc_len(&pack(&c)).is_none());
            out.extend(d.handle_soft(c));
        }
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].raw, f);
    }

    #[test]
    fn velocity_east_at_the_equator() {
        // At 0°N 0°E, ECEF Y points east and Z north.
        let (s, c, u) = enu([0.0, 10.0, 0.0], 0.0, 0.0);
        assert!((s - 10.0).abs() < 1e-9 && (c - 90.0).abs() < 1e-9 && u.abs() < 1e-9);
        let (_, c, _) = enu([0.0, 0.0, 5.0], 0.0, 0.0);
        assert!(c.abs() < 1e-9);
    }
}
