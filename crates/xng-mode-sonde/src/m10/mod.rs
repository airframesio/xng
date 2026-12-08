//! Meteomodem M10 and M20 radiosondes.
//!
//! Air interface: 2-FSK, Manchester symbols at about 9615/s (M10) or
//! 9600/s (M20 and 2025+ M10s), with differential coding on top: a data bit
//! is 1 when a Manchester bit equals the previous one. Each frame opens with
//! a 16-bit sync (`00 00 11..` pattern) and then the frame bytes, MSB first:
//! byte 0 is the frame length (0x64 M10, 0x45 M20, more with aux data) and
//! byte 1 the type (0x9F M10 with Trimble GPS, 0xAF M10+ with GTop GPS,
//! 0x20 M20, 0x49 satellite levels). The last two bytes are a 16-bit
//! checksum over everything before them; see [`checksum`].
//!
//! Protocol facts from the public M10/M20 format notes in rs1729/RS and the
//! Trimble Copernicus II packet 0x8F-20 layout; see PROVENANCE.md.

use crate::fsk::{bits_from_str, hamming_to_pattern};
use crate::report::{GpsFix, SondeReport};
use chrono::{Duration, TimeZone, Utc};
use serde_json::json;

/// M10 symbol rate.
pub const BAUD_M10: f64 = 9615.0;
/// M20 symbol rate (also newer M10s).
pub const BAUD_M20: f64 = 9600.0;
/// End of the sync as transmitted (one character per Manchester half-bit),
/// either polarity.
pub const RAW_HEADER: &str = "10011001100110010100110010011001";

const HEADER_TOL: u32 = 2;
/// Longest frame: 0x64 + 64 aux bytes, plus the checksum.
const MAX_FRAME: usize = 0x64 + 64 + 2;
/// Symbols captured after a header: the frame plus slack for alignment.
const CAPTURE_SYMBOLS: usize = 2 * 8 * MAX_FRAME + 16;

/// GPS lat/lon scale of the Trimble receiver: 2^32 / 360 per degree.
const TRIMBLE_DEG: f64 = (1u64 << 30) as f64 / 90.0;

/// One step of the M10/M20 checksum. The 16-bit state is two bytes
/// (c1 = high, c0 = low); each input byte b becomes the new low byte
/// `rot_right(b) ^ (rot_right(b) >> 2) ^ T(c) ^ S(c)` and the old low byte
/// moves up. T keeps state bits 0-5 and puts the parity of bits 0,2,4 in
/// bit 6 and of bits 1,3,5 in bit 7; S is the state shifted right by 7
/// (bits 7-14) xored with itself shifted right by 2.
fn checksum_step(state: u16, byte: u8) -> u16 {
    let b = byte.rotate_right(1);
    let b = b ^ (b >> 2);
    let bit = |k: u16| (state >> k) & 1;
    let t = (state & 0x3F) | ((bit(0) ^ bit(2) ^ bit(4)) << 6) | ((bit(1) ^ bit(3) ^ bit(5)) << 7);
    let s = (state >> 7) & 0xFF;
    let s = s ^ (s >> 2);
    let low = (b as u16 ^ t ^ s) & 0xFF;
    ((state & 0xFF) << 8) | low
}

/// Checksum over `bytes`.
pub fn checksum(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0u16, |c, &b| checksum_step(c, b))
}

/// Frame length (bytes before the checksum) if the checksum holds.
pub fn check_frame(bytes: &[u8]) -> Option<usize> {
    let len = *bytes.first()? as usize;
    if !(0x40..=0x64 + 64).contains(&len) || bytes.len() < len + 1 {
        return None;
    }
    let want = u16::from_be_bytes([bytes[len - 1], bytes[len]]);
    (checksum(&bytes[..len - 1]) == want).then_some(len - 1)
}

/// Pack MSB-first bits into bytes.
fn pack(bits: &[u8]) -> Vec<u8> {
    bits.chunks_exact(8)
        .map(|c| c.iter().fold(0u8, |v, &b| (v << 1) | b))
        .collect()
}

/// A checksum-verified frame from [`M10Decoder::process_frames`].
pub struct M10Frame {
    /// Frame bytes up to and including the checksum.
    pub bytes: Vec<u8>,
    /// One or two weak bits were flipped to make the checksum hold.
    pub repaired: bool,
    /// Symbols fed to the decoder when the frame ended.
    pub end_symbol: u64,
}

/// Streaming M10/M20 decoder for one symbol rate.
pub struct M10Decoder {
    header: Vec<u8>,
    window: Vec<f32>,
    captures: Vec<Vec<f32>>,
    seen: u64,
    hold_until: u64,
    /// Last frame decoded, to drop the copy the other symbol rate finds.
    last: Vec<u8>,
}

impl Default for M10Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl M10Decoder {
    pub fn new() -> Self {
        Self {
            header: bits_from_str(RAW_HEADER),
            window: Vec::new(),
            captures: Vec::new(),
            seen: 0,
            hold_until: 0,
            last: Vec::new(),
        }
    }

    /// Feed soft symbols; returns checksum-verified frames (bytes up to and
    /// including the checksum).
    pub fn process(&mut self, soft: &[f32]) -> Vec<Vec<u8>> {
        self.process_frames(soft)
            .into_iter()
            .map(|f| f.bytes)
            .collect()
    }

    /// As [`process`](Self::process), with whether each frame needed a
    /// repair and the symbol count at which it ended.
    pub fn process_frames(&mut self, soft: &[f32]) -> Vec<M10Frame> {
        let mut out = Vec::new();
        let hl = self.header.len();
        for &s in soft {
            self.seen += 1;
            let mut done = Vec::new();
            self.captures.retain_mut(|buf| {
                buf.push(s);
                if buf.len() == CAPTURE_SYMBOLS {
                    done.push(std::mem::take(buf));
                    false
                } else {
                    true
                }
            });
            for buf in done {
                if let Some((bytes, repaired)) = frame_from_symbols(&buf) {
                    out.push(M10Frame {
                        bytes,
                        repaired,
                        end_symbol: self.seen,
                    });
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
                // Keep the last few header symbols: the differential
                // decoding needs the bit before the frame, and the pairing
                // offset is found by the checksum.
                let mut buf = Vec::with_capacity(CAPTURE_SYMBOLS);
                buf.extend_from_slice(&self.window[hl - 4..]);
                self.captures.push(buf);
                self.hold_until = self.seen + 8;
            }
        }
        out.retain(|f| {
            let dup = f.bytes == self.last;
            self.last = f.bytes.clone();
            !dup
        });
        out
    }
}

/// Try the pairing offsets around the header end; return the first frame
/// whose checksum holds. When none does, try to repair one or two weak
/// Manchester bits ([`repair`]).
fn frame_from_symbols(sym: &[f32]) -> Option<(Vec<u8>, bool)> {
    let mut soft_pairs = Vec::with_capacity(4);
    for start in 0..4 {
        // Manchester bit = sign of (second half - first half); its polarity
        // does not matter because the differential step compares bits.
        let pairs: Vec<f32> = sym[start..].chunks_exact(2).map(|p| p[1] - p[0]).collect();
        let man: Vec<bool> = pairs.iter().map(|d| *d >= 0.0).collect();
        let bits: Vec<u8> = man.windows(2).map(|w| (w[0] == w[1]) as u8).collect();
        for skip in 0..3 {
            if bits.len() < skip + 8 * MAX_FRAME {
                continue;
            }
            let bytes = pack(&bits[skip..skip + 8 * MAX_FRAME]);
            if let Some(n) = check_frame(&bytes) {
                return Some((bytes[..n + 2].to_vec(), false));
            }
        }
        soft_pairs.push(pairs);
    }
    for pairs in &soft_pairs {
        for skip in 0..3 {
            if let Some(f) = repair(pairs, skip) {
                return Some((f, true));
            }
        }
    }
    None
}

/// Weakest Manchester bits considered for a repair.
const REPAIR_CANDIDATES: usize = 16;

/// Checksum residual of a frame of `len` bytes before the checksum:
/// computed checksum xor the transmitted one. Linear in the bits.
fn residual(bytes: &[u8], len: usize) -> u16 {
    checksum(&bytes[..len - 1]) ^ u16::from_be_bytes([bytes[len - 1], bytes[len]])
}

/// Repair a frame whose checksum fails by flipping one or two of its least
/// reliable Manchester bits. A flipped Manchester bit flips the two data
/// bits on either side of it (differential coding), and the checksum is
/// linear, so each candidate's effect on the residual is computed once and
/// a match is searched among singles and pairs. Only frames whose length
/// and type bytes are a known M10/M20 combination are tried, which keeps a
/// noise capture from being "repaired" into a frame.
fn repair(pairs: &[f32], skip: usize) -> Option<Vec<u8>> {
    let man: Vec<bool> = pairs.iter().map(|d| *d >= 0.0).collect();
    let bits: Vec<u8> = man.windows(2).map(|w| (w[0] == w[1]) as u8).collect();
    if bits.len() < skip + 8 * MAX_FRAME {
        return None;
    }
    let mut bytes = pack(&bits[skip..skip + 8 * MAX_FRAME]);
    let len = match (bytes[0], bytes[1]) {
        (0x64, 0x9F | 0x8F | 0xAF) => 0x64,
        (0x45, 0x20) => 0x45,
        _ => return None,
    };
    let target = residual(&bytes, len);
    // Manchester bit k flips data bits k - 1 and k; frame bit i is data bit
    // skip + i. Leave the length and type bytes (frame bits 0..16) alone.
    let nbits = 8 * (len + 1);
    let first = skip + 16 + 1;
    let last = skip + nbits; // flips data bits last - 1 and last (dropped if past the frame)
    let mut cand: Vec<usize> = (first..=last.min(pairs.len() - 1)).collect();
    cand.sort_by(|&a, &b| pairs[a].abs().total_cmp(&pairs[b].abs()));
    cand.truncate(REPAIR_CANDIDATES);
    let flip_effect = |k: usize| -> u16 {
        let mut e = vec![0u8; len + 1];
        for d in [k - 1, k] {
            if d < skip {
                continue;
            }
            let i = d - skip;
            if i < nbits {
                e[i / 8] ^= 0x80 >> (i % 8);
            }
        }
        residual(&e, len)
    };
    let effects: Vec<u16> = cand.iter().map(|&k| flip_effect(k)).collect();
    let apply = |bytes: &mut Vec<u8>, k: usize| {
        for d in [k - 1, k] {
            if d >= skip && d - skip < nbits {
                let i = d - skip;
                bytes[i / 8] ^= 0x80 >> (i % 8);
            }
        }
    };
    let mut fix: Option<Vec<usize>> = None;
    'search: for (a, &ea) in effects.iter().enumerate() {
        if ea != 0 && ea == target {
            fix = Some(vec![cand[a]]);
            break;
        }
        for (b, &eb) in effects.iter().enumerate().skip(a + 1) {
            if ea ^ eb == target && ea ^ eb != 0 {
                fix = Some(vec![cand[a], cand[b]]);
                break 'search;
            }
        }
    }
    for k in fix? {
        apply(&mut bytes, k);
    }
    let n = check_frame(&bytes)?;
    Some(bytes[..n + 2].to_vec())
}

fn be(b: &[u8]) -> u32 {
    b.iter().fold(0u32, |v, &x| (v << 8) | x as u32)
}

fn vel(b: &[u8], scale: f64) -> f64 {
    i16::from_be_bytes([b[0], b[1]]) as f64 / scale
}

fn speed_course(ve: f64, vn: f64) -> (f64, f64) {
    let mut course = ve.atan2(vn).to_degrees();
    if course < 0.0 {
        course += 360.0;
    }
    (round2(ve.hypot(vn)), round2(course))
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// GPS week + time of week (ms) to UTC, given GPS - UTC in seconds.
fn gps_time(week: u32, tow_ms: u32, leap: i64) -> Option<chrono::DateTime<Utc>> {
    let epoch = Utc.with_ymd_and_hms(1980, 1, 6, 0, 0, 0).single()?;
    Some(
        epoch + Duration::days(7 * week as i64) + Duration::milliseconds(tow_ms as i64)
            - Duration::seconds(leap),
    )
}

/// Decode a checksum-verified frame into the shared report shape.
pub fn decode(frame: &[u8]) -> Option<SondeReport> {
    let n = check_frame(frame)?;
    let f = frame;
    let fec = |r: SondeReport| SondeReport {
        crc_ok: true,
        raw: f[..n + 2].to_vec(),
        ..r
    };
    match f[1] {
        0x20 if n >= 0x26 => decode_m20(f).map(fec),
        0x9F | 0x8F if n >= 0x63 => decode_m10_trimble(f).map(fec),
        0xAF if n >= 0x63 => decode_m10_gtop(f).map(fec),
        _ => None,
    }
}

/// M10 serial: `<year digit><month>-<batch>-<lot><number>` from bytes 0x5D-0x61.
fn m10_serial(f: &[u8]) -> String {
    let sn = &f[0x5D..0x62];
    let word = u16::from_le_bytes([sn[3], sn[4]]);
    format!(
        "{:X}{:02}-{:X}-{}{:04}",
        sn[2] >> 4,
        sn[2] & 0xF,
        sn[0] & 0xF,
        (word >> 13) & 7,
        word & 0x1FFF
    )
}

fn decode_m10_trimble(f: &[u8]) -> Option<SondeReport> {
    // Bytes 0x02-0x21 are the Trimble 0x8F-20 packet. 0x23 at 0x02 means
    // no GPS solution yet.
    if f[2] != 0x20 {
        return None;
    }
    let tow_ms = be(&f[0x0A..0x0E]);
    let mut week = be(&f[0x20..0x22]);
    if week < 1304 {
        week += 1024; // 10-bit week rollover
    }
    let lat = be(&f[0x0E..0x12]) as i32 as f64 / TRIMBLE_DEG;
    let lon = be(&f[0x12..0x16]) as i32 as f64 / TRIMBLE_DEG;
    let alt = be(&f[0x16..0x1A]) as i32 as f64 / 1000.0;
    let (ve, vn, vu) = (
        vel(&f[0x04..], 200.0),
        vel(&f[0x06..], 200.0),
        vel(&f[0x08..], 200.0),
    );
    let (speed, course) = speed_course(ve, vn);
    let leap = f[0x1F] as i64;
    // Packet byte 27 bit 0 set = no valid fix (the position is then a
    // placeholder, e.g. the north pole).
    let fix = f[0x1D] & 1 == 0 && f[0x1E] > 0;
    Some(SondeReport {
        kind: "m10",
        serial: Some(m10_serial(f)),
        subtype: Some("M10".into()),
        frame_num: Some(f[0x62] as u32),
        gps_pos: fix.then_some(GpsFix {
            lat,
            lon,
            alt_m: alt,
            speed_ms: Some(speed),
            course_deg: Some(course),
            climb_ms: Some(round2(vu)),
            num_sv: Some(f[0x1E] as u32),
            alt_ref: Some("ellipsoid"),
        }),
        // Before the first fix the receiver sends a placeholder week/time.
        datetime: if fix {
            gps_time(week, tow_ms, leap)
        } else {
            None
        },
        extra: Some(
            json!({"gps_time": {"week": week, "tow_ms": tow_ms}, "utc_offset_s": leap, "gps": "trimble"}),
        ),
        ..Default::default()
    })
}

fn decode_m10_gtop(f: &[u8]) -> Option<SondeReport> {
    let lat = be(&f[0x04..0x08]) as i32 as f64 / 1e6;
    let lon = be(&f[0x08..0x0C]) as i32 as f64 / 1e6;
    let mut alt = be(&f[0x0C..0x0F]) as i32;
    if alt & 0x80_0000 != 0 {
        alt -= 0x100_0000;
    }
    let (ve, vn, vu) = (
        vel(&f[0x0F..], 100.0),
        vel(&f[0x11..], 100.0),
        vel(&f[0x13..], 100.0),
    );
    let (speed, course) = speed_course(ve, vn);
    let time = be(&f[0x15..0x18]);
    let date = be(&f[0x18..0x1B]);
    let when = Utc
        .with_ymd_and_hms(
            2000 + (date % 100) as i32,
            (date % 10000) / 100,
            date / 10000,
            time / 10000,
            (time % 10000) / 100,
            time % 100,
        )
        .single();
    Some(SondeReport {
        kind: "m10",
        serial: Some(m10_serial(f)),
        subtype: Some("M10+".into()),
        frame_num: Some(f[0x62] as u32),
        gps_pos: Some(GpsFix {
            lat,
            lon,
            alt_m: alt as f64 / 100.0,
            speed_ms: Some(speed),
            course_deg: Some(course),
            climb_ms: Some(round2(vu)),
            num_sv: None,
            alt_ref: Some("msl"),
        }),
        datetime: when,
        extra: Some(json!({"gps": "gtop"})),
        ..Default::default()
    })
}

/// M20 serial: `<year><month>-<batch>-<n><number>` from the 24-bit value at
/// 0x12 (little-endian): bits 0-6 year*12+month, 7-9 batch-1, 10-22 number,
/// 23 the digit before it.
fn m20_serial(f: &[u8]) -> Option<String> {
    let sn = u32::from_le_bytes([f[0x12], f[0x13], f[0x14], 0]);
    if sn == 0 {
        return None;
    }
    let ym = sn & 0x7F;
    Some(format!(
        "{}{:02}-{}-{}{:04}",
        ym / 12,
        ym % 12 + 1,
        ((sn >> 7) & 7) + 1,
        (sn >> 23) & 1,
        (sn >> 10) & 0x1FFF
    ))
}

fn decode_m20(f: &[u8]) -> Option<SondeReport> {
    let tow_s = be(&f[0x0F..0x12]);
    // A time of week past the end of the week is a corrupt frame.
    if tow_s >= 7 * 86_400 {
        return None;
    }
    let mut week = be(&f[0x1A..0x1C]);
    if week < 1304 {
        week += 1024;
    }
    let lat = be(&f[0x1C..0x20]) as i32 as f64 / 1e6;
    let lon = be(&f[0x20..0x24]) as i32 as f64 / 1e6;
    let alt = be(&f[0x08..0x0B]) as f64 / 100.0;
    let (ve, vn, vu) = (
        vel(&f[0x0B..], 100.0),
        vel(&f[0x0D..], 100.0),
        vel(&f[0x18..], 100.0),
    );
    let (speed, course) = speed_course(ve, vn);
    Some(SondeReport {
        kind: "m20",
        serial: m20_serial(f),
        subtype: Some("M20".into()),
        frame_num: Some(f[0x15] as u32),
        gps_pos: Some(GpsFix {
            lat,
            lon,
            alt_m: alt,
            speed_ms: Some(speed),
            course_deg: Some(course),
            climb_ms: Some(round2(vu)),
            num_sv: None,
            alt_ref: Some("msl"),
        }),
        datetime: gps_time(week, tow_s * 1000, 18),
        extra: Some(json!({"gps_time": {"week": week, "tow_ms": tow_s * 1000}})),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_is_linear_and_shifts_state() {
        assert_eq!(checksum(&[]), 0);
        // One byte into a zero state lands in the low byte only.
        assert_eq!(checksum(&[0x80]) >> 8, 0);
        // Linear over GF(2): g(a ^ b) = g(a) ^ g(b) for equal lengths.
        let a = [0x12u8, 0x34, 0x56, 0x78];
        let b = [0x9Au8, 0xBC, 0xDE, 0xF0];
        let x: Vec<u8> = a.iter().zip(&b).map(|(p, q)| p ^ q).collect();
        assert_eq!(checksum(&x), checksum(&a) ^ checksum(&b));
    }
}
