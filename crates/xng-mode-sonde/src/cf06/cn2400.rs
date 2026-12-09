//! The 2400 bit/s Chinese sondes flown at the UAII 2022 intercomparison
//! (Lindenberg): Aerospace Newsky CF-06AH and Huayuntianyi HT03G-1U (GTH3,
//! the family of the Changwang GTH-6).
//!
//! Air interface: 2-FSK at 2400 bit/s, bytes sent LSB first. A frame is
//! 109 bytes from the preamble: `AA` x5, `2D D4 63`, then (offsets from
//! the `2D`) `7F FF` at 3 and a model marker at 5: `AA AA` for the CF-06AH,
//! anything else (`FF FF` / `FF EE`) for the HT03G. No public recording
//! exists of either: this follows published protocol notes and is tested
//! on synthetic frames only.
//!
//! CF-06AH (little-endian; GPS time, not UTC):
//!
//! | offset | field |
//! |---|---|
//! | 7 | serial: four bytes, each two decimal digits |
//! | 11 | GPS time of week, u32 ms |
//! | 15 / 19 | longitude / latitude, i32 degrees x 1e7 |
//! | 23 | altitude above mean sea level, i32 mm |
//! | 27 / 29 / 31 | velocity east / north / down, i16 cm/s |
//! | 45 | 8-bit counter |
//! | 47 | CRC-16/XMODEM over 7..47, big-endian |
//!
//! Bytes 7..49 and the 6 bytes after them form a shortened Reed-Solomon
//! (255, 249) codeword (field 0x11D, roots from alpha^1); so do 55..96 and
//! the 6 after them (second block, contents unknown).
//!
//! HT03G (little-endian unless noted; UTC):
//!
//! | offset | field |
//! |---|---|
//! | 7 | serial, u32 big-endian (shown in hex) |
//! | 12 / 13 / 14 | hour (5 bits), minute (6 bits; top 2 bits are bits 8-9 of the tenths), tenths of a second |
//! | 16 / 20 | longitude / latitude, f32 radians |
//! | 24 | altitude above mean sea level, i32 decimeters |
//! | 28 / 30 / 32 | velocity north / east / up, i16 cm/s |
//! | 84 | air temperature, i16 °C x 100 |
//! | 88 | relative humidity, i16 % x 100 |
//! | 90 | pressure, u24 hPa x 100 |
//! | 97 | frame counter, u16 big-endian |
//! | 100 | CRC-16/KERMIT over 3..100 |

use super::crc16;
use crate::fsk::{CenteredSlicer, RawDiscriminator};
use crate::imet::nearest_day;
use crate::report::{GpsFix, SondeReport};
use chrono::{Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use num_complex::Complex;
use serde_json::json;
use xng_dsp::rs::ReedSolomon;

pub const BAUD: f64 = 2400.0;
/// Frame length from the `2D D4 63` sync (the preamble before it is
/// dropped).
pub const FRAME_LEN: usize = 104;
/// Two preamble bytes and the sync, as bytes (sent LSB first).
const HEADER: [u8; 5] = [0xAA, 0xAA, 0x2D, 0xD4, 0x63];
const HEADER_TOL: u32 = 2;
const RS_PARITY: usize = 6;
const MSG1: (usize, usize) = (7, 42);
const MSG2: (usize, usize) = (55, 41);
/// Seconds from GPS to UTC (leap seconds since 1980, unchanged since 2017).
const GPS_UTC_LEAP_S: i64 = 18;

/// CRC-16/KERMIT (reflected 0x1021, init 0), as the HT03G sends it.
pub fn crc16_kermit(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |mut c, &b| {
        c ^= b as u16;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0x8408
            } else {
                c >> 1
            };
        }
        c
    })
}

/// Which model a frame (from the sync) is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    Cf06ah,
    Ht03g,
}

pub fn model(frame: &[u8]) -> Model {
    if frame[5] == 0xAA && frame[6] == 0xAA {
        Model::Cf06ah
    } else {
        Model::Ht03g
    }
}

fn rs() -> ReedSolomon {
    ReedSolomon::new(0x11D, RS_PARITY, 1)
}

/// Correct one shortened RS block in place; returns the bytes fixed.
fn correct_block(rs: &ReedSolomon, frame: &mut [u8], (at, len): (usize, usize)) -> Option<usize> {
    let pad = 255 - len - RS_PARITY;
    let mut cw = vec![0u8; pad];
    cw.extend_from_slice(&frame[at..at + len + RS_PARITY]);
    let fixed = rs.correct(&mut cw, &[]).ok()?;
    // A "correction" in the padding means the block was beyond repair.
    if cw[..pad].iter().any(|&b| b != 0) {
        return None;
    }
    frame[at..at + len + RS_PARITY].copy_from_slice(&cw[pad..]);
    Some(fixed)
}

/// Check (and for the CF-06AH, Reed-Solomon correct) a frame in place.
/// Returns the bytes corrected, or None when it fails.
pub fn check(frame: &mut [u8]) -> Option<u32> {
    if frame.len() < FRAME_LEN {
        return None;
    }
    match model(frame) {
        Model::Cf06ah => {
            let rs = rs();
            let crc_ok = |f: &[u8]| crc16(&f[7..47]) == u16::from_be_bytes([f[47], f[48]]);
            if crc_ok(frame) {
                return Some(0);
            }
            let mut copy = frame.to_vec();
            let fixed = correct_block(&rs, &mut copy, MSG1)?;
            if !crc_ok(&copy) {
                return None;
            }
            // The second block is corrected too when it can be.
            let _ = correct_block(&rs, &mut copy, MSG2);
            frame.copy_from_slice(&copy[..frame.len()]);
            Some(fixed as u32)
        }
        Model::Ht03g => (crc16_kermit(&frame[3..100])
            == u16::from_le_bytes([frame[100], frame[101]]))
        .then_some(0),
    }
}

fn round(v: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (v * p).round() / p
}

fn i16le(d: &[u8]) -> f64 {
    i16::from_le_bytes([d[0], d[1]]) as f64
}

fn i32le(d: &[u8]) -> i32 {
    i32::from_le_bytes([d[0], d[1], d[2], d[3]])
}

fn f32le(d: &[u8]) -> f64 {
    f32::from_le_bytes([d[0], d[1], d[2], d[3]]) as f64
}

fn fix(lat: f64, lon: f64, alt: f64, vn: f64, ve: f64, vu: f64) -> Option<GpsFix> {
    let ok = lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
        && (lat, lon) != (0.0, 0.0)
        && (-500.0..60_000.0).contains(&alt);
    ok.then(|| GpsFix {
        lat: round(lat, 6),
        lon: round(lon, 6),
        alt_m: round(alt, 2),
        speed_ms: Some(round(vn.hypot(ve), 2)),
        course_deg: Some(round(ve.atan2(vn).to_degrees().rem_euclid(360.0), 1)),
        climb_ms: Some(round(vu, 2)),
        alt_ref: Some("msl"),
        ..Default::default()
    })
}

/// Decode a checked frame (from the sync). `date` completes the time of
/// day (normally today).
pub fn decode(frame: &[u8], date: Option<NaiveDate>, fixed: u32) -> Option<SondeReport> {
    let f = frame;
    let complete = |tod: NaiveTime| match date {
        Some(d) => Utc.from_utc_datetime(&d.and_time(tod)),
        None => nearest_day(tod, Utc::now()),
    };
    match model(f) {
        Model::Cf06ah => {
            let serial: String = f[7..11].iter().map(|b| format!("{:02}", b % 100)).collect();
            let tow_ms = u32::from_le_bytes([f[11], f[12], f[13], f[14]]) as i64;
            if tow_ms >= 7 * 86_400_000 {
                return None;
            }
            // GPS time of day, then to UTC.
            let utc_ms = (tow_ms - GPS_UTC_LEAP_S * 1000).rem_euclid(86_400_000);
            let tod = NaiveTime::from_hms_opt(0, 0, 0)? + Duration::milliseconds(utc_ms);
            let gps = fix(
                i32le(&f[19..]) as f64 / 1e7,
                i32le(&f[15..]) as f64 / 1e7,
                i32le(&f[23..]) as f64 / 1e3,
                i16le(&f[29..]) / 100.0,
                i16le(&f[27..]) / 100.0,
                -i16le(&f[31..]) / 100.0,
            );
            Some(SondeReport {
                kind: "cf06ah",
                serial: Some(serial),
                subtype: Some("CF-06AH".into()),
                frame_num: Some(((tow_ms + 500) / 1000) as u32),
                gps_pos: gps,
                datetime: Some(complete(tod)),
                extra: Some(json!({ "counter": f[45] })),
                crc_ok: true,
                fec_corrected: fixed,
                raw: f.to_vec(),
                ..Default::default()
            })
        }
        Model::Ht03g => {
            let tenths = f[14] as u32 | ((f[13] as u32 & 0xC0) << 2);
            if tenths >= 600 {
                return None;
            }
            let tod = NaiveTime::from_hms_opt((f[12] & 0x1F) as u32, (f[13] & 0x3F) as u32, 0)?
                + Duration::milliseconds(tenths as i64 * 100);
            let gps = fix(
                f32le(&f[20..]).to_degrees(),
                f32le(&f[16..]).to_degrees(),
                i32le(&f[24..]) as f64 / 10.0,
                i16le(&f[28..]) / 100.0,
                i16le(&f[30..]) / 100.0,
                i16le(&f[32..]) / 100.0,
            );
            let temp = i16le(&f[84..]) / 100.0;
            let rh = i16le(&f[88..]) / 100.0;
            let p = u32::from_le_bytes([f[90], f[91], f[92], 0]) as f64 / 100.0;
            Some(SondeReport {
                kind: "ht03g",
                serial: Some(format!(
                    "{:08X}",
                    u32::from_be_bytes([f[7], f[8], f[9], f[10]])
                )),
                subtype: Some("HT03G-1U".into()),
                frame_num: Some(u16::from_be_bytes([f[97], f[98]]) as u32),
                gps_pos: gps,
                datetime: Some(complete(tod)),
                temp_c: (-100.0..60.0).contains(&temp).then_some(round(temp, 2)),
                humidity_pct: (0.0..=100.0).contains(&rh).then_some(round(rh, 1)),
                pressure_hpa: (p > 0.0 && p < 1100.0).then_some(round(p, 2)),
                crc_ok: true,
                raw: f.to_vec(),
                ..Default::default()
            })
        }
    }
}

/// Streaming decoder on channel IQ (tones within the channel).
pub struct Cn2400Decoder {
    disc: RawDiscriminator,
    freq: Vec<f32>,
    slicer: CenteredSlicer,
    soft: Vec<f32>,
    header: u64,
    reg: u64,
    seen: u64,
    captures: Vec<(Vec<u8>, bool)>,
    last: Vec<u8>,
    /// Date used to complete the time of day (normally today).
    pub date: Option<NaiveDate>,
}

/// Header bits, in the order sent (each byte LSB first).
fn header_bits() -> u64 {
    HEADER
        .iter()
        .fold(0, |v, &b| (v << 8) | b.reverse_bits() as u64)
}

const HEADER_BITS: usize = HEADER.len() * 8;
const HEADER_MASK: u64 = (1 << HEADER_BITS) - 1;

impl Cn2400Decoder {
    pub fn new(sample_rate: f64) -> Self {
        Self {
            disc: RawDiscriminator::default(),
            freq: Vec::new(),
            slicer: CenteredSlicer::new(sample_rate, BAUD, 0.6),
            soft: Vec::new(),
            header: header_bits(),
            reg: 0,
            seen: 0,
            captures: Vec::new(),
            last: Vec::new(),
            date: None,
        }
    }

    /// Feed channel IQ; returns a report per checked frame.
    pub fn process(&mut self, iq: &[Complex<f32>]) -> Vec<SondeReport> {
        self.disc.process(iq, &mut self.freq);
        self.soft.clear();
        self.slicer.process(&self.freq, &mut self.soft);
        let mut out = Vec::new();
        // The sync's 3 bytes are already in; collect the rest.
        let rest = (FRAME_LEN - 3) * 8;
        for i in 0..self.soft.len() {
            let bit = (self.soft[i] > 0.0) as u8;
            self.seen += 1;
            let mut done = Vec::new();
            self.captures.retain_mut(|(buf, inv)| {
                buf.push(bit ^ *inv as u8);
                if buf.len() == rest {
                    done.push(std::mem::take(buf));
                    false
                } else {
                    true
                }
            });
            for bits in done {
                let mut frame = HEADER[2..].to_vec();
                frame.extend(
                    bits.chunks(8)
                        .map(|c| c.iter().enumerate().fold(0u8, |b, (k, &x)| b | (x << k))),
                );
                let Some(fixed) = check(&mut frame) else {
                    continue;
                };
                if frame == self.last {
                    continue;
                }
                self.last = frame.clone();
                out.extend(decode(&frame, self.date, fixed));
            }
            self.reg = ((self.reg << 1) | bit as u64) & HEADER_MASK;
            if self.seen < HEADER_BITS as u64 {
                continue;
            }
            let d = (self.reg ^ self.header).count_ones();
            let di = ((!self.reg & HEADER_MASK) ^ self.header).count_ones();
            if d.min(di) <= HEADER_TOL {
                self.captures.push((Vec::with_capacity(rest), di < d));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kermit_check_value() {
        assert_eq!(crc16_kermit(b"123456789"), 0x2189);
    }

    /// A CF-06AH frame (from the sync) with valid CRC and RS parity.
    fn cf06ah() -> Vec<u8> {
        let mut f = vec![0u8; FRAME_LEN];
        f[..7].copy_from_slice(&[0x2D, 0xD4, 0x63, 0x7F, 0xFF, 0xAA, 0xAA]);
        f[7..11].copy_from_slice(&[20, 22, 15, 3]);
        // Tuesday 10:30:15 GPS.
        let tow: u32 = (2 * 86_400 + 10 * 3600 + 30 * 60 + 15) * 1000;
        f[11..15].copy_from_slice(&tow.to_le_bytes());
        f[15..19].copy_from_slice(&(141_234_567i32).to_le_bytes());
        f[19..23].copy_from_slice(&(522_087_654i32).to_le_bytes());
        f[23..27].copy_from_slice(&(12_345_678i32).to_le_bytes());
        f[27..29].copy_from_slice(&300i16.to_le_bytes());
        f[29..31].copy_from_slice(&(-400i16).to_le_bytes());
        f[31..33].copy_from_slice(&(-520i16).to_le_bytes());
        f[45] = 77;
        let c = crc16(&f[7..47]);
        f[47..49].copy_from_slice(&c.to_be_bytes());
        let rs = rs();
        for (at, len) in [MSG1, MSG2] {
            let p = rs.encode(&f[at..at + len]);
            f[at + len..at + len + RS_PARITY].copy_from_slice(&p);
        }
        f
    }

    fn ht03g() -> Vec<u8> {
        let mut f = vec![0u8; FRAME_LEN];
        f[..7].copy_from_slice(&[0x2D, 0xD4, 0x63, 0x7F, 0xFF, 0xFF, 0xEE]);
        f[7..11].copy_from_slice(&0x1234_ABCDu32.to_be_bytes());
        f[12] = 9;
        f[13] = 41 | ((375u32 >> 8) << 6) as u8;
        f[14] = (375 & 0xFF) as u8;
        f[16..20].copy_from_slice(&(14.123f32.to_radians()).to_le_bytes());
        f[20..24].copy_from_slice(&(52.208f32.to_radians()).to_le_bytes());
        f[24..28].copy_from_slice(&(85_000i32).to_le_bytes());
        f[28..30].copy_from_slice(&500i16.to_le_bytes());
        f[30..32].copy_from_slice(&500i16.to_le_bytes());
        f[32..34].copy_from_slice(&480i16.to_le_bytes());
        f[84..86].copy_from_slice(&(-1234i16).to_le_bytes());
        f[88..90].copy_from_slice(&4567i16.to_le_bytes());
        f[90..93].copy_from_slice(&[0x44, 0x5E, 0x01]); // 89668 -> 896.68 hPa
        f[97..99].copy_from_slice(&321u16.to_be_bytes());
        let c = crc16_kermit(&f[3..100]);
        f[100..102].copy_from_slice(&c.to_le_bytes());
        f
    }

    #[test]
    fn cf06ah_fields_and_rs_repair() {
        let day = NaiveDate::from_ymd_opt(2022, 9, 6);
        let mut f = cf06ah();
        assert_eq!(check(&mut f.clone()), Some(0));
        let r = decode(&f, day, 0).unwrap();
        assert_eq!(r.kind, "cf06ah");
        assert_eq!(r.serial.as_deref(), Some("20221503"));
        assert_eq!(
            r.datetime.unwrap().to_rfc3339(),
            "2022-09-06T10:29:57+00:00"
        );
        let p = r.gps_pos.unwrap();
        assert!((p.lat - 52.2087654).abs() < 1e-6 && (p.lon - 14.1234567).abs() < 1e-6);
        assert!((p.alt_m - 12345.68).abs() < 0.01);
        assert_eq!(p.climb_ms, Some(5.2));
        assert_eq!(p.speed_ms, Some(5.0));
        // Three byte errors in the first block are corrected.
        let good = f.clone();
        for i in [9, 20, 40] {
            f[i] ^= 0x5A;
        }
        assert_eq!(check(&mut f), Some(3));
        assert_eq!(f, good);
    }

    #[test]
    fn ht03g_fields() {
        let day = NaiveDate::from_ymd_opt(2022, 9, 6);
        let mut f = ht03g();
        assert_eq!(check(&mut f), Some(0));
        let r = decode(&f, day, 0).unwrap();
        assert_eq!(r.kind, "ht03g");
        assert_eq!(r.serial.as_deref(), Some("1234ABCD"));
        assert_eq!(r.frame_num, Some(321));
        assert_eq!(
            r.datetime.unwrap().to_rfc3339(),
            "2022-09-06T09:41:37.500+00:00"
        );
        assert_eq!(r.temp_c, Some(-12.34));
        assert_eq!(r.humidity_pct, Some(45.7));
        assert_eq!(r.pressure_hpa, Some(896.68));
        let p = r.gps_pos.unwrap();
        assert!((p.lat - 52.208).abs() < 1e-4 && (p.alt_m - 8500.0).abs() < 0.01);
        f[50] ^= 1;
        assert_eq!(check(&mut f), None);
    }

    fn fm(frames: &[Vec<u8>], rate: f64) -> Vec<Complex<f32>> {
        let mut bits = vec![0u8; 64];
        for f in frames {
            let mut on_air = vec![0xAA; 5];
            on_air.extend(f);
            for b in on_air {
                for k in 0..8 {
                    bits.push(b >> k & 1);
                }
            }
            bits.extend([1u8; 48]);
        }
        let sps = rate / BAUD;
        let mut ph = 0f32;
        (0..(bits.len() as f64 * sps) as usize)
            .map(|i| {
                let f = if bits[(i as f64 / sps) as usize] == 1 {
                    4800.0
                } else {
                    -4800.0
                };
                ph += std::f32::consts::TAU * (f + 700.0) / rate as f32;
                Complex::from_polar(1.0, ph)
            })
            .collect()
    }

    #[test]
    fn streams_both_models() {
        let iq = fm(&[cf06ah(), ht03g()], 96_000.0);
        let mut d = Cn2400Decoder::new(96_000.0);
        let r = d.process(&iq);
        let kinds: Vec<_> = r.iter().map(|r| r.kind).collect();
        assert_eq!(kinds, ["cf06ah", "ht03g"]);
    }
}
