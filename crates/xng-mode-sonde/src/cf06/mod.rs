//! Changfeng (Aerospace Newsky) CF-06 radiosondes, 600 bit/s variant: a
//! wind-only ("pilot") sonde flown from Brest, Belarus (WMO 33008).
//!
//! Air interface: 2-FSK at about 599 bit/s with a very wide shift (about
//! 7.3 kHz), NRZ, bytes MSB first, idling on the low tone between frames.
//! One frame a second: preamble `AA AA AA AA`, sync `2D D4 2E`, a 44-byte
//! payload and a CRC-16 (polynomial 0x1021, init 0, big-endian) over the
//! payload. Payload, little-endian unless noted:
//!
//! | offset | field |
//! |---|---|
//! | 0 | hour (low 5 bits) |
//! | 1 | minute (low 6 bits); the top 2 bits are bits 8-9 of the tenths |
//! | 2 | tenths of a second, low 8 bits |
//! | 4 / 8 | longitude / latitude, f32 radians |
//! | 12 | altitude above mean sea level, u32 decimeters |
//! | 16 / 18 / 20 | velocity north / east / up, i16 cm/s |
//! | 38 | frame counter (seconds since power-on), u16 |
//! | 41 | serial number, u24 big-endian |
//!
//! The other bytes carry no PTU that has been identified.

pub mod cn2400;

use crate::fsk::{CenteredSlicer, RawDiscriminator};
use crate::imet::nearest_day;
use crate::narrow;
use crate::report::{GpsFix, SondeReport};
use chrono::{Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use num_complex::Complex;

pub const BAUD: f64 = 599.0;
/// One-sided cutoff around the centered signal (tones at about ±3.65 kHz).
const NARROW_CUTOFF_HZ: f64 = 5_000.0;
/// Two preamble bytes and the sync word, as sent.
const HEADER: [u8; 5] = [0xAA, 0xAA, 0x2D, 0xD4, 0x2E];
const HEADER_TOL: u32 = 2;
pub const PAYLOAD_LEN: usize = 44;
/// Payload and CRC.
pub const FRAME_LEN: usize = PAYLOAD_LEN + 2;

/// CRC-16/XMODEM (polynomial 0x1021, init 0, no reflection).
pub fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |mut c, &b| {
        c ^= (b as u16) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 {
                (c << 1) ^ 0x1021
            } else {
                c << 1
            };
        }
        c
    })
}

/// True when a frame (payload and CRC) checks.
pub fn frame_ok(frame: &[u8]) -> bool {
    frame.len() >= FRAME_LEN
        && crc16(&frame[..PAYLOAD_LEN])
            == u16::from_be_bytes([frame[PAYLOAD_LEN], frame[PAYLOAD_LEN + 1]])
}

fn f32le(d: &[u8]) -> f32 {
    f32::from_le_bytes([d[0], d[1], d[2], d[3]])
}

fn i16le(d: &[u8]) -> f64 {
    i16::from_le_bytes([d[0], d[1]]) as f64
}

fn round(v: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (v * p).round() / p
}

/// Decode a checked frame (payload and CRC).
pub fn decode(frame: &[u8], date: Option<NaiveDate>) -> Option<SondeReport> {
    if !frame_ok(frame) {
        return None;
    }
    let p = frame;
    let hour = (p[0] & 0x1F) as u32;
    let minute = (p[1] & 0x3F) as u32;
    let tenths = p[2] as u32 | ((p[1] as u32 & 0xC0) << 2);
    let tod =
        NaiveTime::from_hms_opt(hour, minute, 0)? + Duration::milliseconds(tenths as i64 * 100);
    if tenths >= 600 {
        return None;
    }
    let lon = f32le(&p[4..]).to_degrees() as f64;
    let lat = f32le(&p[8..]).to_degrees() as f64;
    let alt = u32::from_le_bytes([p[12], p[13], p[14], p[15]]) as f64 / 10.0;
    let (vn, ve, vu) = (
        i16le(&p[16..]) / 100.0,
        i16le(&p[18..]) / 100.0,
        i16le(&p[20..]) / 100.0,
    );
    let counter = u16::from_le_bytes([p[38], p[39]]);
    let serial = u32::from_be_bytes([0, p[41], p[42], p[43]]);
    let gps_ok = lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
        && (lat, lon) != (0.0, 0.0)
        && alt < 60_000.0;
    let when = match date {
        Some(d) => Utc.from_utc_datetime(&d.and_time(tod)),
        None => nearest_day(tod, Utc::now()),
    };
    Some(SondeReport {
        kind: "cf06",
        serial: Some(serial.to_string()),
        subtype: Some("CF-06 (600 bd)".into()),
        frame_num: Some(counter as u32),
        gps_pos: gps_ok.then(|| GpsFix {
            lat: round(lat, 6),
            lon: round(lon, 6),
            alt_m: alt,
            speed_ms: Some(round(vn.hypot(ve), 2)),
            course_deg: Some(round(ve.atan2(vn).to_degrees().rem_euclid(360.0), 1)),
            climb_ms: Some(vu),
            alt_ref: Some("msl"),
            ..Default::default()
        }),
        datetime: Some(when),
        crc_ok: true,
        raw: frame.to_vec(),
        ..Default::default()
    })
}

/// Bits tried flipping when a frame fails its CRC: the least certain ones.
const REPAIR_BITS: usize = 8;

fn pack(bits: &[f32]) -> Vec<u8> {
    bits.chunks(8)
        .map(|c| c.iter().fold(0u8, |b, &x| (b << 1) | (x > 0.0) as u8))
        .collect()
}

/// The frame from soft bits, flipping up to two of the least certain bits
/// when the CRC fails. Returns the frame and the bits flipped.
fn repair(soft: &[f32]) -> Option<(Vec<u8>, u32)> {
    let mut frame = pack(soft);
    if frame_ok(&frame) {
        return Some((frame, 0));
    }
    let mut weak: Vec<usize> = (0..soft.len()).collect();
    weak.sort_by(|&a, &b| soft[a].abs().total_cmp(&soft[b].abs()));
    weak.truncate(REPAIR_BITS);
    let flip = |f: &mut Vec<u8>, i: usize| f[i / 8] ^= 0x80 >> (i % 8);
    for (n, &i) in weak.iter().enumerate() {
        flip(&mut frame, i);
        if frame_ok(&frame) {
            return Some((frame, 1));
        }
        for &j in &weak[n + 1..] {
            flip(&mut frame, j);
            if frame_ok(&frame) {
                return Some((frame, 2));
            }
            flip(&mut frame, j);
        }
        flip(&mut frame, i);
    }
    None
}

/// Streaming CF-06 decoder on channel IQ (any rate; tones within about
/// ±8 kHz of the center).
pub struct Cf06Decoder {
    /// Finds the signal's center on the wide input...
    coarse_disc: RawDiscriminator,
    coarse: CenteredSlicer,
    /// ...which is mixed to 0 Hz and filtered to the tones.
    phase: f32,
    mixed: Vec<Complex<f32>>,
    fir: narrow::Fir,
    narrow: Vec<Complex<f32>>,
    disc: RawDiscriminator,
    freq: Vec<f32>,
    slicer: CenteredSlicer,
    soft: Vec<f32>,
    header: u64,
    reg: u64,
    seen: u64,
    captures: Vec<(Vec<f32>, bool)>,
    last: Vec<u8>,
    /// Date used to complete the UTC time of day (normally today).
    pub date: Option<NaiveDate>,
    /// Every CRC-checked frame, when set (fixture dumps).
    pub tap: Option<Vec<Vec<u8>>>,
}

const HEADER_BITS: usize = HEADER.len() * 8;
const HEADER_MASK: u64 = (1 << HEADER_BITS) - 1;

impl Cf06Decoder {
    pub fn new(sample_rate: f64) -> Self {
        Self {
            coarse_disc: RawDiscriminator::default(),
            coarse: CenteredSlicer::new(sample_rate, BAUD, 1.0),
            phase: 0.0,
            mixed: Vec::new(),
            fir: narrow::Fir::new(sample_rate, NARROW_CUTOFF_HZ, 1),
            narrow: Vec::new(),
            disc: RawDiscriminator::default(),
            freq: Vec::new(),
            // 600 bit/s against a 7 kHz shift leaves little intersymbol
            // interference: integrate nearly the whole bit.
            slicer: CenteredSlicer::new(sample_rate, BAUD, 1.0),
            soft: Vec::new(),
            header: HEADER.iter().fold(0, |v, &b| (v << 8) | b as u64),
            reg: 0,
            seen: 0,
            captures: Vec::new(),
            last: Vec::new(),
            date: None,
            tap: None,
        }
    }

    /// Feed channel IQ; returns a report per CRC-checked frame.
    pub fn process(&mut self, iq: &[Complex<f32>]) -> Vec<SondeReport> {
        // Center: the tones' midpoint on the wide input, updated per block.
        self.coarse_disc.process(iq, &mut self.freq);
        self.soft.clear();
        self.coarse.process(&self.freq, &mut self.soft);
        let w = self.coarse.center();
        self.mixed.clear();
        for &x in iq {
            self.phase = (self.phase - w) % std::f32::consts::TAU;
            self.mixed.push(x * Complex::from_polar(1.0, self.phase));
        }
        self.narrow.clear();
        self.fir.process(&self.mixed, &mut self.narrow);
        self.disc.process(&self.narrow, &mut self.freq);
        self.soft.clear();
        self.slicer.process(&self.freq, &mut self.soft);
        let mut out = Vec::new();
        let rest = FRAME_LEN * 8;
        for i in 0..self.soft.len() {
            let v = self.soft[i];
            let bit = (v > 0.0) as u8;
            self.seen += 1;
            let mut done = Vec::new();
            self.captures.retain_mut(|(buf, inv)| {
                buf.push(if *inv { -v } else { v });
                if buf.len() == rest {
                    done.push(std::mem::take(buf));
                    false
                } else {
                    true
                }
            });
            for soft in done {
                let Some((frame, flips)) = repair(&soft) else {
                    continue;
                };
                if frame == self.last {
                    continue;
                }
                self.last = frame.clone();
                if let Some(tap) = &mut self.tap {
                    tap.push(frame.clone());
                }
                out.extend(decode(&frame, self.date).map(|mut r| {
                    r.fec_corrected = flips;
                    r
                }));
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
    fn crc_is_xmodem() {
        assert_eq!(crc16(b"123456789"), 0x31C3);
    }

    fn frame(lat: f64, lon: f64) -> Vec<u8> {
        let mut p = vec![0u8; PAYLOAD_LEN];
        p[0] = 13;
        // 06 min, 43.0 s = 430 tenths: bits 8-9 into the minute byte.
        p[1] = 6 | ((430u32 >> 8) << 6) as u8;
        p[2] = (430 & 0xFF) as u8;
        p[4..8].copy_from_slice(&(lon.to_radians() as f32).to_le_bytes());
        p[8..12].copy_from_slice(&(lat.to_radians() as f32).to_le_bytes());
        p[12..16].copy_from_slice(&181_040u32.to_le_bytes());
        p[16..18].copy_from_slice(&265i16.to_le_bytes());
        p[18..20].copy_from_slice(&(-23i16).to_le_bytes());
        p[20..22].copy_from_slice(&(-1572i16).to_le_bytes());
        p[38..40].copy_from_slice(&8625u16.to_le_bytes());
        p[41..44].copy_from_slice(&203_049u32.to_be_bytes()[1..]);
        let c = crc16(&p);
        p.extend(c.to_be_bytes());
        p
    }

    #[test]
    fn decodes_fields() {
        let f = frame(52.64929, 23.49889);
        let r = decode(&f, NaiveDate::from_ymd_opt(2026, 6, 12)).unwrap();
        assert_eq!(r.serial.as_deref(), Some("203049"));
        assert_eq!(r.frame_num, Some(8625));
        assert_eq!(
            r.datetime.unwrap().to_rfc3339(),
            "2026-06-12T13:06:43+00:00"
        );
        let p = r.gps_pos.unwrap();
        assert!((p.lat - 52.64929).abs() < 1e-5);
        assert!((p.lon - 23.49889).abs() < 1e-5);
        assert_eq!(p.alt_m, 18104.0);
        assert_eq!(p.climb_ms, Some(-15.72));
        assert!((p.course_deg.unwrap() - 355.0).abs() < 0.1);
    }

    #[test]
    fn streams_fm_iq() {
        let rate = 24_000.0;
        let mut bits = Vec::new();
        for _ in 0..40 {
            bits.push(0u8);
        }
        let mut on_air = vec![0xAA, 0xAA];
        on_air.extend(HEADER);
        on_air.extend(frame(52.6, 23.5));
        for b in on_air {
            for i in (0..8).rev() {
                bits.push(b >> i & 1);
            }
        }
        bits.extend([0u8; 40]);
        let sps = rate / BAUD;
        let n = (bits.len() as f64 * sps) as usize;
        let mut ph = 0f32;
        let iq: Vec<Complex<f32>> = (0..n)
            .map(|i| {
                let b = bits[(i as f64 / sps) as usize];
                // +1 kHz carrier error, ±3.65 kHz tones.
                let f = 1000.0 + if b == 1 { 3650.0 } else { -3650.0 };
                ph += std::f32::consts::TAU * f / rate as f32;
                Complex::from_polar(1.0, ph)
            })
            .collect();
        let mut d = Cf06Decoder::new(rate);
        let r = d.process(&iq);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].frame_num, Some(8625));
    }
}
