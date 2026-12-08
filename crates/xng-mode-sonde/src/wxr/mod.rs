//! Weathex WxR-301D radiosondes (Malaysia), and the variant with PN9
//! whitening flown at the UAII 2022 intercomparison.
//!
//! Air interface: wide 2-FSK (about 64 kHz occupied), NRZ, bytes sent MSB
//! first. The plain variant runs at 4800 bit/s and starts a frame with
//! `AA AA AA 2D D4`; the PN9 variant runs at 5000 bit/s, starts with
//! `AA AA AA C1 94` and XORs every byte from offset 6 on with the CC1101
//! PN9 sequence (x^9 + x^5 + 1, all ones at the start).
//!
//! A frame is 69 bytes counted from the start of the preamble. Its data
//! starts at `ofs` (6 plain, 8 PN9), little-endian:
//!
//! | offset from `ofs` | field |
//! |---|---|
//! | 0 | serial number, u32 |
//! | 4 | frame counter, u16 |
//! | 6 | frame id (1, 2, 3, ...; 2 carries GPS) |
//! | 7 | (id 2) UTC time `hhmmss`, low 18 bits of 24 |
//! | 13 | (id 2) altitude above mean sea level, decimeters: bits 4..23 of 24 |
//! | 15 | (id 2) latitude, degrees x 1e5: bits 7..31 of 32 |
//! | 19 | (id 2) longitude, degrees x 1e5: low 26 bits of 32 |
//! | 53 | XOR of the 53 data bytes |
//! | 54 | sum of the 53 data bytes, mod 256 |
//!
//! The two check bytes are weak (16 bits, no CRC), so a GPS frame is only
//! reported when its id 1 frame (same serial and counter) also checked, or
//! its serial is one already confirmed that way.

use crate::imet::nearest_day;
use crate::report::{GpsFix, SondeReport};
use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};
use serde_json::json;

/// Bit rate of the plain variant.
pub const BAUD: f64 = 4800.0;
/// Bit rate of the PN9 variant.
pub const BAUD_PN9: f64 = 5000.0;
/// Frame length on air from the first preamble byte.
pub const FRAME_LEN: usize = 69;
const HEADER_LEN: usize = 5;
const HEADER: [u8; HEADER_LEN] = [0xAA, 0xAA, 0xAA, 0x2D, 0xD4];
const HEADER_PN9: [u8; HEADER_LEN] = [0xAA, 0xAA, 0xAA, 0xC1, 0x94];
/// Header bits allowed wrong.
const HEADER_TOL: u32 = 2;
/// Data bytes the check bytes cover.
const CHECKED: usize = 53;

/// Which air interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    /// 4800 bit/s, no whitening.
    Plain,
    /// 5000 bit/s, PN9 whitening.
    Pn9,
}

impl Variant {
    pub fn baud(self) -> f64 {
        match self {
            Variant::Plain => BAUD,
            Variant::Pn9 => BAUD_PN9,
        }
    }
    /// Offset of the data in the frame.
    pub fn ofs(self) -> usize {
        match self {
            Variant::Plain => 6,
            Variant::Pn9 => 8,
        }
    }
    fn header(self) -> [u8; HEADER_LEN] {
        match self {
            Variant::Plain => HEADER,
            Variant::Pn9 => HEADER_PN9,
        }
    }
    fn subtype(self) -> &'static str {
        match self {
            Variant::Plain => "WxR-301D",
            Variant::Pn9 => "WxR-301D-PN9",
        }
    }
}

/// The PN9 whitening bytes (CC1101 data whitening: x^9 + x^5 + 1, seeded
/// with all ones). The register's output bits are applied in the order
/// sent, and bytes go out MSB first, so each byte is the generator's
/// byte bit-reversed.
pub fn pn9(len: usize) -> Vec<u8> {
    let mut reg: u16 = 0x1FF;
    (0..len)
        .map(|_| {
            let byte = ((reg & 0xFF) as u8).reverse_bits();
            for _ in 0..8 {
                let fb = (reg ^ (reg >> 5)) & 1;
                reg = (reg >> 1) | (fb << 8);
            }
            byte
        })
        .collect()
}

/// XOR and sum of the checked bytes, as sent (XOR first).
pub fn check(data: &[u8]) -> [u8; 2] {
    data.iter()
        .fold([0u8, 0u8], |[x, s], &b| [x ^ b, s.wrapping_add(b)])
}

/// True when a frame's check bytes match (frame already de-whitened).
pub fn frame_ok(frame: &[u8], variant: Variant) -> bool {
    let o = variant.ofs();
    frame.len() >= o + CHECKED + 2
        && check(&frame[o..o + CHECKED]) == [frame[o + CHECKED], frame[o + CHECKED + 1]]
}

/// Frame fields every id carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHead {
    pub serial: u32,
    pub counter: u16,
    pub id: u8,
}

pub fn head(frame: &[u8], variant: Variant) -> FrameHead {
    let d = &frame[variant.ofs()..];
    FrameHead {
        serial: u32::from_le_bytes([d[0], d[1], d[2], d[3]]),
        counter: u16::from_le_bytes([d[4], d[5]]),
        id: d[6],
    }
}

fn le(d: &[u8]) -> u32 {
    d.iter().rev().fold(0, |v, &b| (v << 8) | b as u32)
}

fn round(v: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (v * p).round() / p
}

/// Decode a checked GPS frame (id 2).
pub fn decode(frame: &[u8], variant: Variant, date: Option<NaiveDate>) -> Option<SondeReport> {
    let h = head(frame, variant);
    if h.id != 2 {
        return None;
    }
    let d = &frame[variant.ofs()..];
    let hms = le(&d[7..10]) & 0x3FFFF;
    let tod = NaiveTime::from_hms_opt(hms / 10_000, hms / 100 % 100, hms % 100)?;
    let alt_dm = (le(&d[13..16]) >> 4) & 0x7FFFF;
    let lat_v = (le(&d[15..19]) >> 7) & 0x1FF_FFFF;
    let lon_v = le(&d[19..23]) & 0x3FF_FFFF;
    let (lat, lon, alt) = (lat_v as f64 / 1e5, lon_v as f64 / 1e5, alt_dm as f64 / 10.0);
    let gps_ok = (alt_dm, lat_v, lon_v) != (0, 0, 0) && lat <= 90.0 && lon <= 180.0;
    let when = match date {
        Some(day) => Utc.from_utc_datetime(&day.and_time(tod)),
        None => nearest_day(tod, Utc::now()),
    };
    Some(SondeReport {
        kind: "wxr301d",
        serial: Some(h.serial.to_string()),
        subtype: Some(variant.subtype().into()),
        frame_num: Some(h.counter as u32),
        gps_pos: gps_ok.then(|| GpsFix {
            lat: round(lat, 5),
            lon: round(lon, 5),
            alt_m: alt,
            alt_ref: Some("msl"),
            ..Default::default()
        }),
        datetime: Some(when),
        extra: Some(json!({ "pn9": variant == Variant::Pn9 })),
        crc_ok: true,
        raw: frame.to_vec(),
        ..Default::default()
    })
}

/// Bit slicer: zero-crossing timing, each bit the mean of the middle half
/// of its period (the edges carry most of the intersymbol interference).
///
/// Frames are mostly zero bytes, so a running mean of the frequency would
/// drift toward the low tone. The slicer takes the raw discriminator
/// output and centers it between slowly decaying peak trackers of the two
/// tones instead.
pub struct Slicer {
    sps: f64,
    timing: f64,
    prev: f32,
    acc: f32,
    n: u32,
    gain: f64,
    hi: f32,
    lo: f32,
}

/// Per-bit decay of the tone peak trackers toward each other.
const PEAK_DECAY: f32 = 0.0005;

impl Slicer {
    pub fn new(sample_rate: f64, baud: f64) -> Self {
        Self {
            sps: sample_rate / baud,
            timing: 0.0,
            prev: 0.0,
            acc: 0.0,
            n: 0,
            gain: 0.05,
            hi: 0.0,
            lo: 0.0,
        }
    }

    /// Feed discriminator samples (no DC removal needed); appends one soft
    /// bit per bit period, centered between the tones.
    pub fn process(&mut self, freq: &[f32], out: &mut Vec<f32>) {
        let sps = self.sps;
        for &raw in freq {
            let f = raw - 0.5 * (self.hi + self.lo);
            if f != 0.0 && self.prev != 0.0 && (f < 0.0) != (self.prev < 0.0) {
                let mut err = self.timing;
                if err > sps / 2.0 {
                    err -= sps;
                }
                self.timing -= self.gain * err;
            }
            self.prev = f;
            if self.timing >= 0.25 * sps && self.timing < 0.75 * sps {
                self.acc += f;
                self.n += 1;
            }
            self.timing += 1.0;
            if self.timing >= sps {
                self.timing -= sps;
                let v = if self.n > 0 {
                    self.acc / self.n as f32
                } else {
                    0.0
                };
                out.push(v);
                // Track the tones on the uncentered bit value.
                let u = v + 0.5 * (self.hi + self.lo);
                let span = self.hi - self.lo;
                self.hi = u.max(self.hi - PEAK_DECAY * span);
                self.lo = u.min(self.lo + PEAK_DECAY * span);
                self.acc = 0.0;
                self.n = 0;
            }
        }
    }
}

/// Streaming decoder for one variant, on discriminator samples.
pub struct WxrDecoder {
    variant: Variant,
    slicer: Slicer,
    soft: Vec<f32>,
    header: u64,
    reg: u64,
    seen: u64,
    hold_until: u64,
    captures: Vec<(Vec<u8>, bool)>,
    whitening: Vec<u8>,
    /// Serial and counter of the last checked id 1 frame.
    last_id1: Option<(u32, u16)>,
    confirmed: Vec<u32>,
    last_report: Option<(u32, u16)>,
    /// Date used to complete the UTC time of day (normally today).
    pub date: Option<NaiveDate>,
    /// Every checked frame, de-whitened, when set (fixture dumps).
    pub tap: Option<Vec<Vec<u8>>>,
}

const HEADER_BITS: usize = HEADER_LEN * 8;
const HEADER_MASK: u64 = (1 << HEADER_BITS) - 1;

impl WxrDecoder {
    pub fn new(sample_rate: f64, variant: Variant) -> Self {
        Self {
            variant,
            slicer: Slicer::new(sample_rate, variant.baud()),
            soft: Vec::new(),
            header: variant.header().iter().fold(0, |v, &b| (v << 8) | b as u64),
            reg: 0,
            seen: 0,
            hold_until: 0,
            captures: Vec::new(),
            whitening: pn9(FRAME_LEN),
            last_id1: None,
            confirmed: Vec::new(),
            last_report: None,
            date: None,
            tap: None,
        }
    }

    /// Feed discriminator samples; returns a report per confirmed GPS frame.
    pub fn process(&mut self, freq: &[f32]) -> Vec<SondeReport> {
        let mut soft = std::mem::take(&mut self.soft);
        soft.clear();
        self.slicer.process(freq, &mut soft);
        let mut out = Vec::new();
        for &s in &soft {
            let bit = (s > 0.0) as u8;
            self.seen += 1;
            let rest = (FRAME_LEN - HEADER_LEN) * 8;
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
                if let Some(r) = self.frame(&bits) {
                    out.push(r);
                }
            }
            self.reg = ((self.reg << 1) | bit as u64) & HEADER_MASK;
            if self.seen < HEADER_BITS as u64 || self.seen < self.hold_until {
                continue;
            }
            let d = (self.reg ^ self.header).count_ones();
            let di = (!self.reg & HEADER_MASK ^ self.header).count_ones();
            if d.min(di) <= HEADER_TOL {
                self.captures.push((Vec::with_capacity(rest), di < d));
                self.hold_until = self.seen + 8;
            }
        }
        self.soft = soft;
        out
    }

    fn frame(&mut self, bits: &[u8]) -> Option<SondeReport> {
        let v = self.variant;
        let mut frame = v.header().to_vec();
        frame.extend(
            bits.chunks(8)
                .map(|c| c.iter().fold(0u8, |b, &x| (b << 1) | x)),
        );
        if v == Variant::Pn9 {
            for (j, b) in frame.iter_mut().enumerate().skip(6) {
                *b ^= self.whitening[j - 6];
            }
        }
        if !frame_ok(&frame, v) {
            return None;
        }
        if let Some(tap) = &mut self.tap {
            tap.push(frame.clone());
        }
        let h = head(&frame, v);
        match h.id {
            1 => {
                self.last_id1 = Some((h.serial, h.counter));
                None
            }
            2 => {
                let key = (h.serial, h.counter);
                if self.last_report == Some(key) {
                    return None;
                }
                if self.last_id1 == Some(key) {
                    if !self.confirmed.contains(&h.serial) {
                        if self.confirmed.len() == 8 {
                            self.confirmed.remove(0);
                        }
                        self.confirmed.push(h.serial);
                    }
                } else if !self.confirmed.contains(&h.serial) {
                    return None;
                }
                self.last_report = Some(key);
                decode(&frame, v, self.date)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pn9_matches_cc1101_whitening() {
        // First bytes of the CC1101 whitening sequence (TI DN509 / SWRA322).
        assert_eq!(pn9(8), [0xFF, 0x87, 0xB8, 0x59, 0xB7, 0xA1, 0xCC, 0x24]);
    }

    /// A GPS frame recorded in Malaysia (2023-08-15, 401.1 MHz).
    const GPS_FRAME: &str = "aaaaaa2dd4aa35583789e70c023799b7df60b0e016143d1802b4269b88ad47\
        00000000000000000000000000000000000000000000000000000000820a0070000000000000";

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn decodes_a_recorded_gps_frame() {
        let f = hex(GPS_FRAME);
        assert_eq!(f.len(), FRAME_LEN);
        assert!(frame_ok(&f, Variant::Plain));
        let day = NaiveDate::from_ymd_opt(2023, 8, 14);
        let r = decode(&f, Variant::Plain, day).unwrap();
        assert_eq!(r.serial.as_deref(), Some("2302105653"));
        assert_eq!(r.frame_num, Some(3303));
        let p = r.gps_pos.unwrap();
        assert!((p.lat - 2.74554).abs() < 1e-6, "{}", p.lat);
        assert!((p.lon - 101.67988).abs() < 1e-6, "{}", p.lon);
        assert!((p.alt_m - 8228.6).abs() < 0.01, "{}", p.alt_m);
        assert_eq!(
            r.datetime.unwrap().to_rfc3339(),
            "2023-08-14T23:58:31+00:00"
        );
    }

    #[test]
    fn bad_check_bytes_fail() {
        let mut f = hex(GPS_FRAME);
        f[20] ^= 0x10;
        assert!(!frame_ok(&f, Variant::Plain));
    }

    /// FM-modulate a frame (as discriminator output: +1/-1 per bit).
    fn freq_of(frame: &[u8], sps: usize) -> Vec<f32> {
        let mut out = vec![0.3f32; 50];
        for b in frame {
            for i in (0..8).rev() {
                let v = if b >> i & 1 == 1 { 1.0 } else { -1.0 };
                out.extend(std::iter::repeat_n(v, sps));
            }
        }
        out.extend(std::iter::repeat_n(0.2, 200));
        out
    }

    fn id1_of(gps: &[u8]) -> Vec<u8> {
        let mut f = gps.to_vec();
        f[12] = 1;
        for b in &mut f[13..59] {
            *b = 0;
        }
        let c = check(&f[6..59]);
        f[59] = c[0];
        f[60] = c[1];
        f
    }

    #[test]
    fn streams_id1_then_gps_frames() {
        let gps = hex(GPS_FRAME);
        let mut sig = freq_of(&id1_of(&gps), 20);
        sig.extend(freq_of(&gps, 20));
        let mut d = WxrDecoder::new(96_000.0, Variant::Plain);
        d.date = NaiveDate::from_ymd_opt(2023, 8, 14);
        let r = d.process(&sig);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].frame_num, Some(3303));
        // Inverted polarity works the same.
        let mut d = WxrDecoder::new(96_000.0, Variant::Plain);
        let inv: Vec<f32> = sig.iter().map(|v| -v).collect();
        assert_eq!(d.process(&inv).len(), 1);
    }

    #[test]
    fn gps_frame_without_its_id1_frame_is_held_back() {
        let gps = hex(GPS_FRAME);
        let mut d = WxrDecoder::new(96_000.0, Variant::Plain);
        assert!(d.process(&freq_of(&gps, 20)).is_empty());
    }

    #[test]
    fn pn9_variant_round_trips() {
        // Plain frame -> PN9 layout: data moves from offset 6 to 8.
        let plain = hex(GPS_FRAME);
        let mut f = HEADER_PN9.to_vec();
        f.extend([0xC1, 0xC6, 0x00]);
        f.extend(&plain[6..6 + 55]);
        f.resize(FRAME_LEN, 0);
        let mut id1 = f.clone();
        id1[14] = 1;
        for b in &mut id1[15..61] {
            *b = 0;
        }
        let c = check(&id1[8..61]);
        id1[61] = c[0];
        id1[62] = c[1];
        let w = pn9(FRAME_LEN);
        let whiten = |mut x: Vec<u8>| {
            for j in 6..FRAME_LEN {
                x[j] ^= w[j - 6];
            }
            x
        };
        let mut sig = freq_of(&whiten(id1), 19);
        sig.extend(freq_of(&whiten(f), 19));
        let mut d = WxrDecoder::new(95_000.0, Variant::Pn9);
        d.date = NaiveDate::from_ymd_opt(2023, 8, 14);
        let r = d.process(&sig);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].subtype.as_deref(), Some("WxR-301D-PN9"));
        assert!((r[0].gps_pos.as_ref().unwrap().lon - 101.67988).abs() < 1e-6);
    }
}
