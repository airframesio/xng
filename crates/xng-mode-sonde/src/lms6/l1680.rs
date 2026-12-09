//! Lockheed Martin LMS6-1680 radiosondes (1680 MHz).
//!
//! Air interface: wide 2-FSK (tones about ±50 kHz from the carrier) at
//! 9616 bit/s, sent as UART characters (start bit, 8 data bits LSB first,
//! stop bit). Between frames the sonde sends `CA` (or `4E`) fill bytes.
//! Two subframe kinds start `24 52 4D` (status) and `24 52 54` (GPS), each
//! sent twice (byte 3 is `31`, then `32`). A subframe ends with a CRC-16
//! (polynomial 0x1021, initial value 0) over all its bytes before it, sent
//! big-endian; the length varies, so the CRC is looked for.
//!
//! | offset | field |
//! |---|---|
//! | 4 | sonde ID, low 16 bits |
//! | 6 | frame counter, u16 |
//! | 10 (GPS) | GPS time of week, u32 milliseconds |
//! | 18 / 22 (GPS) | latitude / longitude, i32, 2^31 = 180° |
//! | 26 (GPS) | altitude, i32 millimeters |
//! | 30 / 33 / 36 (GPS) | east / north / up velocity, i24 mm/s |
//! | 50 (status) | full ID: bytes 50, 51 repeat the low 16 bits, 52, 53 are the high 16 |
//!
//! Everything is big-endian. The GPS fields sit where the LMS6-403 frame
//! has them.

use super::{be, i24, round, tow_to_utc, SEMI};
use crate::report::{GpsFix, SondeReport};
use chrono::{DateTime, Utc};
use serde_json::json;

/// Bits per second.
pub const BAUD: f64 = 9616.0;
/// Longest subframe, CRC included.
pub const MAX_LEN: usize = 176;
/// Shortest subframe that can carry a CRC-checked GPS fix.
const MIN_LEN: usize = 41;
/// `24 52` as UART characters, one character per bit.
pub const RAW_HEADER: &str = "00010010010010010101";
const HEADER_TOL: u32 = 1;
const BITS_PER_BYTE: usize = 10;

/// CRC-16 (polynomial 0x1021, initial value 0).
pub fn crc16(bytes: &[u8]) -> u16 {
    super::crc16(bytes)
}

/// Subframe length (without the CRC) whose CRC holds, shortest first.
pub fn crc_len(f: &[u8]) -> Option<usize> {
    if f.len() < MIN_LEN || f[..2] != [0x24, 0x52] {
        return None;
    }
    (MIN_LEN - 2..=f.len() - 2).find(|&n| crc16(&f[..n]) == u16::from_be_bytes([f[n], f[n + 1]]))
}

/// Streaming LMS6-1680 decoder on soft NRZ bits (positive = 1 after the
/// polarity found from the header).
pub struct L1680Decoder {
    header: Vec<u8>,
    window: Vec<f32>,
    captures: Vec<(Vec<f32>, bool)>,
    /// Full ID once a status subframe gave it, with its low 16 bits.
    full_id: Option<u32>,
    last_frame: Option<u16>,
    /// Receive time used to place the GPS time of week.
    pub now: Option<DateTime<Utc>>,
}

impl Default for L1680Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl L1680Decoder {
    pub fn new() -> Self {
        Self {
            header: crate::fsk::bits_from_str(RAW_HEADER),
            window: Vec::new(),
            captures: Vec::new(),
            full_id: None,
            last_frame: None,
            now: None,
        }
    }

    /// Feed soft bits; returns a report per new GPS subframe.
    pub fn process(&mut self, soft: &[f32]) -> Vec<SondeReport> {
        let hl = self.header.len();
        let need = MAX_LEN * BITS_PER_BYTE;
        let mut out = Vec::new();
        for &s in soft {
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
                let bytes = uart_bytes(&buf, inv);
                if let Some(r) = self.handle_subframe(&bytes) {
                    out.push(r);
                }
            }
            if self.window.len() == hl {
                self.window.remove(0);
            }
            self.window.push(s);
            if self.window.len() < hl {
                continue;
            }
            let d = crate::fsk::hamming_to_pattern(&self.window, &self.header, false);
            let di = crate::fsk::hamming_to_pattern(&self.window, &self.header, true);
            if d.min(di) <= HEADER_TOL {
                self.captures.push((self.window.clone(), di < d));
            }
        }
        out
    }

    /// Handle one subframe (bytes from `24 52`).
    pub fn handle_subframe(&mut self, f: &[u8]) -> Option<SondeReport> {
        let n = crc_len(f)?;
        let low = u16::from_be_bytes([f[4], f[5]]);
        match f[2] {
            0x4D if n >= 54 && f[50..52] == f[4..6] => {
                self.full_id = Some(be(&f[50..54]).rotate_left(16));
                None
            }
            0x54 => {
                let frame = u16::from_be_bytes([f[6], f[7]]);
                // Each subframe is sent twice.
                if self.last_frame == Some(frame) {
                    return None;
                }
                self.last_frame = Some(frame);
                let id = self.full_id.filter(|id| (*id & 0xFFFF) as u16 == low);
                Some(decode_gps(&f[..n], id, self.now.unwrap_or_else(Utc::now)))
            }
            _ => None,
        }
    }
}

/// UART characters from soft bits that start at a start bit.
fn uart_bytes(soft: &[f32], inv: bool) -> Vec<u8> {
    soft.chunks_exact(BITS_PER_BYTE)
        .map(|c| {
            (0..8).fold(0u8, |v, k| {
                let one = (c[1 + k] >= 0.0) != inv;
                v | (one as u8) << k
            })
        })
        .collect()
}

/// Decode a CRC-checked GPS subframe (CRC removed).
pub fn decode_gps(f: &[u8], full_id: Option<u32>, now: DateTime<Utc>) -> SondeReport {
    let frame_num = u16::from_be_bytes([f[6], f[7]]) as u32;
    let tow_ms = be(&f[10..14]);
    let lat = be(&f[18..22]) as i32 as f64 / SEMI;
    let lon = be(&f[22..26]) as i32 as f64 / SEMI;
    let alt = be(&f[26..30]) as i32 as f64 / 1000.0;
    let (ve, vn, vu) = (
        i24(&f[30..]) / 1000.0,
        i24(&f[33..]) / 1000.0,
        i24(&f[36..]) / 1000.0,
    );
    let gps_ok = (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
        && (-200.0..=60_000.0).contains(&alt)
        && (lat != 0.0 || lon != 0.0);
    let mut course = ve.atan2(vn).to_degrees();
    if course < 0.0 {
        course += 360.0;
    }
    SondeReport {
        kind: "lms6",
        serial: full_id.map(|id| id.to_string()),
        subtype: Some("LMS6-1680".into()),
        frame_num: Some(frame_num),
        gps_pos: gps_ok.then(|| GpsFix {
            lat: round(lat, 6),
            lon: round(lon, 6),
            alt_m: round(alt, 2),
            speed_ms: Some(round(ve.hypot(vn), 2)),
            course_deg: Some(round(course, 1)),
            climb_ms: Some(round(vu, 2)),
            alt_ref: Some("ellipsoid"),
            ..Default::default()
        }),
        datetime: (tow_ms < 7 * 86_400_000).then(|| tow_to_utc(tow_ms, now)),
        extra: Some(json!({ "gps_tow_ms": tow_ms, "id_low": u16::from_be_bytes([f[4], f[5]]) })),
        crc_ok: true,
        raw: f.to_vec(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_is_24_52_as_uart() {
        let mut bits = String::new();
        for b in [0x24u8, 0x52] {
            bits.push('0');
            for k in 0..8 {
                bits.push(if b >> k & 1 == 1 { '1' } else { '0' });
            }
            bits.push('1');
        }
        assert_eq!(bits, RAW_HEADER);
    }
}
