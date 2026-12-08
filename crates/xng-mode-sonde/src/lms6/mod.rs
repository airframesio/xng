//! Lockheed Martin Sippican LMS6 (403 MHz) radiosondes.
//!
//! Air interface: 2-FSK at 4800 bit/s, NRZ, carrying one continuous
//! convolutionally coded stream: rate 1/2, K = 7, the CCSDS generators
//! (0o171, 0o133) with the second output inverted. The decoded stream (2400
//! bit/s, bytes LSB first) is a sequence of 260-byte blocks: the sync
//! `00 58 F3 3F B8` and a Reed-Solomon RS(255,223) codeword over GF(2^8)
//! (polynomial 0x187, generator roots `β^112 .. β^143` with `β = α^11`, the
//! CCSDS code in conventional basis), first byte the highest-degree
//! coefficient.
//!
//! The 223 message bytes of consecutive blocks form one byte stream that
//! carries a 223-byte data frame every second: `24 54 00 00` (`24 54 00 05`
//! on the LMS6-403-2), the fields, and a CRC-16 (polynomial 0x1021, initial
//! value 0) over the first 221 bytes, sent big-endian.
//!
//! | offset | field |
//! |---|---|
//! | 0x04 | serial number, low 24 bits of a u32 |
//! | 0x08 | frame counter, u16 |
//! | 0x0A | GPS time of week, u32 milliseconds |
//! | 0x12 / 0x16 | latitude / longitude, i32, 2^31 = 180° |
//! | 0x1A | altitude above the WGS84 ellipsoid, i32 millimeters |
//! | 0x1E / 0x21 / 0x24 | east / north / up velocity, i24 mm/s |
//!
//! Everything is big-endian. The frame has no GPS week; the time is placed
//! in the week nearest the receive time.

use crate::fsk::{bits_from_str, hamming_to_pattern};
use crate::report::{GpsFix, SondeReport};
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::json;
use xng_dsp::rs::ReedSolomon;
use xng_dsp::viterbi::Viterbi;

pub mod l1680;

/// Symbols per second on air.
pub const BAUD: f64 = 4800.0;
/// The coded block sync `58 F3 3F B8` (after a zero byte), one character
/// per symbol, second output of each pair inverted.
pub const RAW_HEADER: &str = "0101011000001000000111001001011100011010101001110011110100111110";
const HEADER_TOL: u32 = 4;
/// Block sync after the zero byte, as decoded bytes.
const SYNC: [u8; 4] = [0x58, 0xF3, 0x3F, 0xB8];
const RS_N: usize = 255;
const RS_K: usize = 223;
/// Decoded bits after the header that a block needs, plus 8 bits for the
/// Viterbi decoder to settle.
const BLOCK_BITS: usize = RS_N * 8 + 8;
/// Data frame length and its CRC position.
pub const FRAME_LEN: usize = 223;
/// Symbols from one block's start to the next (260 bytes, rate 1/2).
const BLOCK_SYMS: u64 = 2 * 8 * (RS_N + 5) as u64;
/// Blocks read on the block clock alone after the last good one.
const COAST_BLOCKS: u32 = 8;
const CRC_POS: usize = 221;
/// Semicircles: 2^31 = 180°.
pub(crate) const SEMI: f64 = (1u64 << 30) as f64 / 90.0;
/// GPS - UTC.
const LEAP_SECONDS: i64 = 18;

/// CRC-16 (polynomial 0x1021, initial value 0, no final XOR).
pub fn crc16(bytes: &[u8]) -> u16 {
    let mut r = 0u16;
    for &b in bytes {
        r ^= (b as u16) << 8;
        for _ in 0..8 {
            r = if r & 0x8000 != 0 {
                (r << 1) ^ 0x1021
            } else {
                r << 1
            };
        }
    }
    r
}

/// True when the frame starts with the data sync and its CRC holds.
pub fn frame_ok(f: &[u8]) -> bool {
    f.len() >= FRAME_LEN
        && f[..3] == [0x24, 0x54, 0x00]
        && matches!(f[3], 0x00 | 0x05)
        && crc16(&f[..CRC_POS]) == u16::from_be_bytes([f[CRC_POS], f[CRC_POS + 1]])
}

pub(crate) fn be(b: &[u8]) -> u32 {
    b.iter().fold(0u32, |v, &x| (v << 8) | x as u32)
}

pub(crate) fn i24(b: &[u8]) -> f64 {
    (((be(&b[..3]) << 8) as i32) >> 8) as f64
}

pub(crate) fn round(v: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (v * p).round() / p
}

/// UTC time for a GPS time of week, in the GPS week nearest `now`.
pub(crate) fn tow_to_utc(tow_ms: u32, now: DateTime<Utc>) -> DateTime<Utc> {
    let epoch = Utc.with_ymd_and_hms(1980, 1, 6, 0, 0, 0).unwrap();
    let gps_now = now + Duration::seconds(LEAP_SECONDS);
    let week = (gps_now - epoch).num_seconds().div_euclid(7 * 86_400);
    let at = |w: i64| {
        epoch + Duration::weeks(w) + Duration::milliseconds(tow_ms as i64)
            - Duration::seconds(LEAP_SECONDS)
    };
    [week - 1, week, week + 1]
        .into_iter()
        .map(at)
        .min_by_key(|t| (*t - now).num_milliseconds().abs())
        .unwrap()
}

/// Decode a CRC-checked data frame. `now` places the GPS time of week.
pub fn decode(f: &[u8], now: DateTime<Utc>, fec_corrected: u32) -> Option<SondeReport> {
    if !frame_ok(f) {
        return None;
    }
    let serial = be(&f[4..8]) & 0xFF_FFFF;
    if serial == 0 {
        return None;
    }
    let frame_num = u16::from_be_bytes([f[8], f[9]]) as u32;
    let tow_ms = be(&f[10..14]);
    let lat = be(&f[18..22]) as i32 as f64 / SEMI;
    let lon = be(&f[22..26]) as i32 as f64 / SEMI;
    let alt = be(&f[26..30]) as i32 as f64 / 1000.0;
    let (ve, vn, vu) = (
        i24(&f[30..]) / 1000.0,
        i24(&f[33..]) / 1000.0,
        i24(&f[36..]) / 1000.0,
    );
    let tow_ok = tow_ms < 7 * 86_400_000;
    let gps_ok = (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
        && (-200.0..=60_000.0).contains(&alt)
        && (lat != 0.0 || lon != 0.0);
    let mut course = ve.atan2(vn).to_degrees();
    if course < 0.0 {
        course += 360.0;
    }
    Some(SondeReport {
        kind: "lms6",
        serial: Some(serial.to_string()),
        subtype: Some(
            if f[3] == 0x05 {
                "LMS6-403-2"
            } else {
                "LMS6-403"
            }
            .into(),
        ),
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
        datetime: tow_ok.then(|| tow_to_utc(tow_ms, now)),
        extra: Some(json!({ "gps_tow_ms": tow_ms })),
        crc_ok: true,
        fec_corrected,
        raw: f[..FRAME_LEN].to_vec(),
        ..Default::default()
    })
}

/// Streaming LMS6 decoder on soft NRZ symbols.
pub struct Lms6Decoder {
    header: Vec<u8>,
    window: Vec<f32>,
    /// Symbols after a header (header included), with its polarity.
    captures: Vec<(Vec<f32>, bool)>,
    seen: u64,
    hold_until: u64,
    viterbi: Viterbi,
    rs: ReedSolomon,
    /// Message bytes of recent blocks, in order, for frames that cross a
    /// block boundary; `None` after a block that failed.
    stream: Vec<u8>,
    /// Symbol index where the last good block started.
    last_block_at: Option<u64>,
    last_frame: Vec<u8>,
    /// Blocks follow each other without a gap: after a good block the
    /// next one starts exactly one block later (polarity, symbol index),
    /// and it is read even when noise hides its sync.
    next_block: Option<(bool, u64)>,
    coasted: u32,
    /// Time that places the GPS time of week (normally now).
    pub now: Option<DateTime<Utc>>,
    /// Every CRC-checked frame, when set (fixture dumps).
    pub tap: Option<Vec<Vec<u8>>>,
}

impl Default for Lms6Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Lms6Decoder {
    pub fn new() -> Self {
        Self {
            header: bits_from_str(RAW_HEADER),
            window: Vec::new(),
            captures: Vec::new(),
            seen: 0,
            hold_until: 0,
            viterbi: Viterbi::k7(),
            rs: ReedSolomon::with_generator(0x187, 11, RS_N - RS_K, 112),
            stream: Vec::new(),
            last_block_at: None,
            last_frame: Vec::new(),
            next_block: None,
            coasted: 0,
            now: None,
            tap: None,
        }
    }

    /// Feed soft symbols (positive = high tone); returns a report per
    /// CRC-checked data frame.
    pub fn process(&mut self, soft: &[f32]) -> Vec<SondeReport> {
        let mut out = Vec::new();
        let hl = self.header.len();
        let need = hl + 2 * BLOCK_BITS;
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
                let start = self.seen - need as u64;
                let good = self.block(&buf, inv, start, &mut out);
                if good {
                    self.coasted = 0;
                    self.next_block = Some((inv, start + BLOCK_SYMS));
                } else if self.next_block.is_some_and(|(_, n)| n == start) {
                    self.coasted += 1;
                    self.next_block =
                        (self.coasted < COAST_BLOCKS).then_some((inv, start + BLOCK_SYMS));
                }
            }
            if self.window.len() == hl {
                self.window.remove(0);
            }
            self.window.push(s);
            if self.window.len() < hl {
                continue;
            }
            // Read the predicted block unless its sync was already found.
            let header_start = self.seen - hl as u64;
            if let Some((inv, n)) = self.next_block {
                if header_start == n {
                    let near = self.captures.iter().any(|c| {
                        let at = self.seen - c.0.len() as u64;
                        at.abs_diff(n) <= 16
                    });
                    if !near {
                        let mut buf = Vec::with_capacity(need);
                        buf.extend_from_slice(&self.window);
                        self.captures.push((buf, inv));
                        self.hold_until = self.seen + 8;
                    }
                }
            }
            if self.seen < self.hold_until {
                continue;
            }
            let d = hamming_to_pattern(&self.window, &self.header, false);
            let di = hamming_to_pattern(&self.window, &self.header, true);
            if d.min(di) <= HEADER_TOL {
                let mut buf = Vec::with_capacity(need);
                buf.extend_from_slice(&self.window);
                self.captures.push((buf, di < d));
                self.hold_until = self.seen + 8;
            }
        }
        out
    }

    /// Decode one captured block and scan the message stream for frames.
    /// Returns whether the block passed Reed-Solomon.
    fn block(&mut self, sym: &[f32], inv: bool, start: u64, out: &mut Vec<SondeReport>) -> bool {
        // Undo the polarity and the inverted second output, scale to ±1.
        let scale = sym.iter().map(|x| x.abs()).sum::<f32>() / sym.len() as f32;
        if scale <= 0.0 {
            return false;
        }
        let soft: Vec<f32> = sym
            .iter()
            .enumerate()
            .map(|(i, &x)| {
                let v = (x / scale).clamp(-1.0, 1.0);
                let v = if inv { -v } else { v };
                if i % 2 == 1 {
                    -v
                } else {
                    v
                }
            })
            .collect();
        // The zero byte before the sync leaves the encoder in state 0.
        let bits = self.viterbi.decode(&soft);
        let bytes: Vec<u8> = bits
            .chunks_exact(8)
            .map(|c| c.iter().rev().fold(0u8, |v, &b| (v << 1) | b))
            .collect();
        if bytes.len() < 4 + RS_N
            || bytes[..4]
                .iter()
                .zip(SYNC)
                .map(|(a, b)| (a ^ b).count_ones())
                .sum::<u32>()
                > 4
        {
            return false;
        }
        let mut cw = bytes[4..4 + RS_N].to_vec();
        let Ok(fixed) = self.rs.correct(&mut cw, &[]) else {
            self.stream.clear();
            return false;
        };
        // Blocks follow each other every 260 bytes (4160 symbols); after a
        // gap the old stream no longer continues.
        let continues = self
            .last_block_at
            .is_some_and(|at| start.abs_diff(at + BLOCK_SYMS) <= 16);
        if !continues {
            self.stream.clear();
        }
        self.last_block_at = Some(start);
        self.stream.extend_from_slice(&cw[..RS_K]);
        let mut i = 0;
        while i + FRAME_LEN <= self.stream.len() {
            let f = &self.stream[i..i + FRAME_LEN];
            if frame_ok(f) {
                if f != self.last_frame.as_slice() {
                    self.last_frame = f.to_vec();
                    if let Some(tap) = &mut self.tap {
                        tap.push(f.to_vec());
                    }
                    let now = self.now.unwrap_or_else(Utc::now);
                    out.extend(decode(f, now, fixed as u32));
                }
                i += FRAME_LEN;
            } else {
                i += 1;
            }
        }
        // Keep the tail: a frame may continue in the next block.
        let keep = self.stream.len().saturating_sub(i).min(FRAME_LEN - 1);
        self.stream.drain(..self.stream.len() - keep);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On-air symbols (0/1) for decoded bytes, LSB first, starting from
    /// encoder state 0.
    fn encode(bytes: &[u8]) -> Vec<u8> {
        let bits: Vec<u8> = bytes
            .iter()
            .flat_map(|b| (0..8).map(move |i| (b >> i) & 1))
            .collect();
        Viterbi::k7()
            .encode(&bits)
            .chunks_exact(2)
            .flat_map(|p| [p[0], p[1] ^ 1])
            .collect()
    }

    #[test]
    fn raw_header_is_the_coded_block_sync() {
        let sym = encode(&[0x00, 0x58, 0xF3, 0x3F, 0xB8]);
        let s: String = sym[16..].iter().map(|b| (b'0' + b) as char).collect();
        assert_eq!(s, RAW_HEADER);
    }

    #[test]
    fn crc16_check_value() {
        assert_eq!(crc16(b"123456789"), 0x31C3);
    }

    #[test]
    fn tow_lands_in_the_nearest_week() {
        let now = Utc.with_ymd_and_hms(2026, 12, 2, 8, 0, 0).unwrap();
        // Wednesday 08:00:18 GPS = 08:00:00 UTC.
        let tow = (3 * 86_400 + 8 * 3600 + 18) * 1000;
        assert_eq!(tow_to_utc(tow, now), now);
        // Late Saturday GPS time seen early Sunday UTC is last week.
        let sun = Utc.with_ymd_and_hms(2026, 12, 6, 0, 5, 0).unwrap();
        let sat = (6 * 86_400 + 23 * 3600 + 59 * 60) * 1000;
        assert_eq!(
            tow_to_utc(sat, sun),
            Utc.with_ymd_and_hms(2026, 12, 5, 23, 58, 42).unwrap()
        );
    }

    /// A synthetic block stream (two blocks, one frame across the boundary)
    /// decodes through the Viterbi, RS and frame search.
    #[test]
    fn coded_blocks_decode_to_the_frame() {
        let rs = ReedSolomon::with_generator(0x187, 11, RS_N - RS_K, 112);
        let mut frame = vec![0u8; FRAME_LEN];
        frame[..4].copy_from_slice(&[0x24, 0x54, 0x00, 0x00]);
        frame[4..8].copy_from_slice(&[0x00, 0x7A, 0x9A, 0x4A]);
        frame[8..10].copy_from_slice(&[0x1C, 0x5C]);
        frame[10..14].copy_from_slice(&(3 * 86_400_000u32 + 1000).to_be_bytes());
        frame[18..22].copy_from_slice(&((50.5 * SEMI) as i32).to_be_bytes());
        frame[22..26].copy_from_slice(&((-0.95 * SEMI) as i32).to_be_bytes());
        frame[26..30].copy_from_slice(&18_802_280i32.to_be_bytes());
        frame[30..33].copy_from_slice(&[0x00, 0xB1, 0x1B]); // 45.339 m/s east
        frame[36..39].copy_from_slice(&[0xFF, 0xFF, 0x9C]); // -0.1 m/s up
        let crc = crc16(&frame[..CRC_POS]);
        frame[CRC_POS..].copy_from_slice(&crc.to_be_bytes());
        // Message stream: 100 fill bytes, the frame, fill.
        let mut msg = vec![0x30u8; 100];
        msg.extend_from_slice(&frame);
        msg.resize(2 * RS_K, 0x30);
        let mut decoded = Vec::new();
        for m in msg.chunks(RS_K) {
            decoded.extend_from_slice(&[0x00, 0x58, 0xF3, 0x3F, 0xB8]);
            decoded.extend_from_slice(m);
            decoded.extend(rs.encode(m));
        }
        decoded.extend_from_slice(&[0x00; 8]);
        let sym = encode(&decoded);
        let mut soft: Vec<f32> = vec![0.3; 500];
        soft.extend(sym[16..].iter().map(|&b| if b == 1 { 0.8 } else { -0.8 }));
        // A few symbol errors for the Viterbi decoder.
        for k in (900..soft.len()).step_by(700) {
            soft[k] = -soft[k];
        }
        let mut d = Lms6Decoder::new();
        d.now = Some(Utc.with_ymd_and_hms(2026, 12, 2, 8, 0, 0).unwrap());
        let rs_out = d.process(&soft);
        assert_eq!(rs_out.len(), 1, "{rs_out:?}");
        let r = &rs_out[0];
        assert_eq!(r.serial.as_deref(), Some("8034890"));
        assert_eq!(r.frame_num, Some(0x1C5C));
        let g = r.gps_pos.as_ref().unwrap();
        assert!((g.lat - 50.5).abs() < 1e-6 && (g.lon + 0.95).abs() < 1e-6);
        assert_eq!(g.alt_m, 18802.28);
        assert_eq!(g.speed_ms, Some(45.34));
        assert_eq!(g.climb_ms, Some(-0.1));
        assert_eq!(
            r.datetime,
            Utc.with_ymd_and_hms(2026, 12, 2, 0, 0, 1)
                .single()
                .map(|t| t - Duration::seconds(LEAP_SECONDS))
        );
        // Inverted signal decodes too.
        let mut d = Lms6Decoder::new();
        d.now = Some(Utc.with_ymd_and_hms(2026, 12, 2, 8, 0, 0).unwrap());
        let inv: Vec<f32> = soft.iter().map(|x| -x).collect();
        assert_eq!(d.process(&inv).len(), 1);
    }
}
