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

pub mod ptu;

use crate::fsk::{bits_from_str, hamming_to_pattern};
use crate::report::{GpsFix, SondeReport};
use chrono::{Duration, TimeZone, Utc};
use serde_json::{json, Value};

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
    /// Manchester bits the repair flipped (0 for a clean frame).
    pub flips: u32,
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

    /// Symbols fed so far (frames' [`M10Frame::end_symbol`] counts these).
    pub fn symbols_seen(&self) -> u64 {
        self.seen
    }

    /// Feed soft symbols; returns checksum-verified frames (bytes up to and
    /// including the checksum).
    pub fn process(&mut self, soft: &[f32]) -> Vec<Vec<u8>> {
        self.process_counted(soft).into_iter().map(|(f, _)| f).collect()
    }

    /// Like [`process`](Self::process), with the number of Manchester bits
    /// the checksum repair flipped in each frame (0 for a clean frame).
    pub fn process_counted(&mut self, soft: &[f32]) -> Vec<(Vec<u8>, u32)> {
        self.process_frames(soft)
            .into_iter()
            .map(|f| (f.bytes, f.flips))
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
                if let Some((bytes, flips)) = frame_from_symbols(&buf) {
                    out.push(M10Frame {
                        bytes,
                        repaired: flips > 0,
                        flips,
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

/// Least reliable Manchester bits tried by the checksum repair.
const REPAIR_CANDIDATES: usize = 16;
/// Most Manchester bits the repair flips.
const REPAIR_MAX_FLIPS: usize = 2;

/// Checksum change from flipping each data bit of an `l`-byte frame body
/// (MSB first). The checksum is linear, so a set of flips changes it by the
/// xor of their entries.
fn bit_syndromes(l: usize) -> &'static [u16] {
    use std::sync::OnceLock;
    static M10: OnceLock<Vec<u16>> = OnceLock::new();
    static M20: OnceLock<Vec<u16>> = OnceLock::new();
    let make = move || {
        let mut v = Vec::with_capacity(8 * l);
        let mut e = vec![0u8; l];
        for bit in 0..8 * l {
            e[bit / 8] = 0x80 >> (bit % 8);
            v.push(checksum(&e));
            e[bit / 8] = 0;
        }
        v
    };
    match l {
        0x63 => M10.get_or_init(make),
        _ => M20.get_or_init(make),
    }
}

/// Frame from hard bits, repaired by flipping up to [`REPAIR_MAX_FLIPS`] of
/// the least reliable Manchester bits when the checksum fails. A Manchester
/// bit feeds two data bits (the differential step), so each flip changes
/// both. Only frames whose length and type bytes already read right (an M10
/// or M20 frame) are repaired, and those two bytes are never changed, which
/// keeps repairs of noise rare.
fn repair(man: &[f32], skip: usize) -> Option<(Vec<u8>, u32)> {
    let hard: Vec<bool> = man.iter().map(|&m| m >= 0.0).collect();
    let bits: Vec<u8> = hard.windows(2).map(|w| (w[0] == w[1]) as u8).collect();
    let head = pack(bits.get(skip..skip + 16)?);
    let len = match (head[0], head[1]) {
        (0x64, 0x9F | 0x8F | 0xAF) => 0x64,
        (0x45, 0x20) => 0x45,
        _ => return None,
    };
    let nbits = 8 * (len + 1);
    let frame_bits = bits.get(skip..skip + nbits)?;
    let bytes = pack(frame_bits);
    let l = len - 1;
    let want = u16::from_be_bytes([bytes[l], bytes[l + 1]]);
    let target = checksum(&bytes[..l]) ^ want;
    if target == 0 {
        return Some((bytes, 0));
    }
    let table = bit_syndromes(l);
    // Change from flipping frame bit k (data bit, or a checksum bit).
    let syn = |k: usize| -> u16 {
        if k < 8 * l {
            table[k]
        } else {
            0x8000 >> (k - 8 * l)
        }
    };
    // Manchester bit j feeds data bits j-1 and j (frame bits j-1-skip and
    // j-skip); keep the first two bytes as read.
    let lo = skip + 17;
    // Manchester bit skip + nbits feeds only the last checksum bit.
    let hi = skip + nbits + 1;
    let mut cand: Vec<(usize, f32, u16)> = (lo..hi.min(man.len()))
        .map(|j| {
            let mut s = syn(j - 1 - skip);
            if j - skip < nbits {
                s ^= syn(j - skip);
            }
            (j, man[j].abs(), s)
        })
        .collect();
    cand.sort_by(|a, b| a.1.total_cmp(&b.1));
    cand.truncate(REPAIR_CANDIDATES);
    let mut best: Option<(f32, Vec<usize>)> = None;
    let mut consider = |cost: f32, js: &[usize]| {
        if best.as_ref().is_none_or(|(c, _)| cost < *c) {
            best = Some((cost, js.to_vec()));
        }
    };
    let n = cand.len();
    for a in 0..n {
        if cand[a].2 == target {
            consider(cand[a].1, &[cand[a].0]);
        }
        if REPAIR_MAX_FLIPS < 2 {
            continue;
        }
        for b in a + 1..n {
            let sab = cand[a].2 ^ cand[b].2;
            if sab == target {
                consider(cand[a].1 + cand[b].1, &[cand[a].0, cand[b].0]);
            }
            if REPAIR_MAX_FLIPS < 3 {
                continue;
            }
            for c in b + 1..n {
                if sab ^ cand[c].2 == target {
                    consider(
                        cand[a].1 + cand[b].1 + cand[c].1,
                        &[cand[a].0, cand[b].0, cand[c].0],
                    );
                }
            }
        }
    }
    let (_, js) = best?;
    let flips = js.len() as u32;
    let mut fixed = hard;
    for j in js {
        fixed[j] = !fixed[j];
    }
    let bits: Vec<u8> = fixed.windows(2).map(|w| (w[0] == w[1]) as u8).collect();
    let bytes = pack(&bits[skip..skip + nbits]);
    check_frame(&bytes).map(|n| (bytes[..n + 2].to_vec(), flips))
}

/// Try the pairing offsets around the header end; return the first frame
/// whose checksum holds, repairing a few weak bits if needed.
fn frame_from_symbols(sym: &[f32]) -> Option<(Vec<u8>, u32)> {
    let mut soft_tries = Vec::new();
    for start in 0..4 {
        // Manchester bit = sign of (second half - first half); its polarity
        // does not matter because the differential step compares bits.
        let man: Vec<f32> = sym[start..].chunks_exact(2).map(|p| p[1] - p[0]).collect();
        let hard: Vec<bool> = man.iter().map(|&m| m >= 0.0).collect();
        let bits: Vec<u8> = hard.windows(2).map(|w| (w[0] == w[1]) as u8).collect();
        for skip in 0..3 {
            if bits.len() < skip + 8 * MAX_FRAME {
                continue;
            }
            let bytes = pack(&bits[skip..skip + 8 * MAX_FRAME]);
            if let Some(n) = check_frame(&bytes) {
                return Some((bytes[..n + 2].to_vec(), 0));
            }
            soft_tries.push((start, skip));
        }
    }
    for (start, skip) in soft_tries {
        let man: Vec<f32> = sym[start..].chunks_exact(2).map(|p| p[1] - p[0]).collect();
        if let Some(f) = repair(&man, skip) {
            return Some(f);
        }
    }
    None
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
    let r = match f[1] {
        0x20 if n >= 0x26 => decode_m20(f).map(fec),
        0x9F | 0x8F if n >= 0x63 => decode_m10_trimble(f).map(fec),
        0xAF if n >= 0x63 => decode_m10_gtop(f).map(fec),
        _ => None,
    }?;
    let p = if f[1] == 0x20 {
        ptu::m20(&f[..n + 2])
    } else {
        ptu::m10(&f[..n + 2])
    };
    Some(with_ptu(r, &p))
}

fn with_ptu(mut r: SondeReport, p: &ptu::Ptu) -> SondeReport {
    r.temp_c = p.temp_c.map(round2);
    r.humidity_pct = p.humidity_pct.map(|h| (h * 10.0).round() / 10.0);
    r.pressure_hpa = p.pressure_hpa.map(round2);
    r.battery_v = p.battery_v.map(round2);
    if let Some(Value::Object(m)) = r.extra.as_mut() {
        if let Some(t) = p.humidity_sensor_temp_c {
            m.insert("humidity_sensor_temp_c".into(), json!(round2(t)));
        }
        if let Some(h) = p.raw_humidity_pct {
            m.insert("raw_humidity_pct".into(), json!((h * 10.0).round() / 10.0));
        }
    }
    r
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

    /// Manchester soft values (+-1) for frame bytes, starting with a bit
    /// before the frame.
    fn manchester(bytes: &[u8]) -> Vec<f32> {
        let mut m = vec![1.0f32];
        for i in 0..bytes.len() * 8 {
            let bit = (bytes[i / 8] >> (7 - i % 8)) & 1;
            let last = *m.last().unwrap();
            m.push(if bit == 1 { last } else { -last });
        }
        m
    }

    fn m20_frame() -> Vec<u8> {
        let hex = "4520EB58A405C10100244A0001000007FB4CF634044B0590FFFF08ABFDEE33EF08444895283FD44501100000FD34227254F609E3288E0000BBE21D580020005E0199F7043302";
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn repair_fixes_weak_manchester_bits() {
        let f = m20_frame();
        assert!(check_frame(&f).is_some());
        let mut man = manchester(&f);
        // Two weak, wrong Manchester bits (each spoils two data bits).
        for j in [40, 401] {
            man[j] *= -0.1;
        }
        assert_eq!(repair(&man, 0), Some((f.clone(), 2)));
        // Three are too many.
        man[300] *= -0.1;
        assert_ne!(repair(&man, 0).map(|r| r.0), Some(f.clone()));
        // The last Manchester bit feeds only the checksum's last bit.
        let mut man = manchester(&f);
        let j = 8 * f.len();
        man[j] *= -0.1;
        assert_eq!(repair(&man, 0), Some((f, 1)));
    }

    #[test]
    fn repair_rarely_accepts_noise() {
        // Random frames behind a valid M20 header: about 1 in 500 pass by
        // chance (136 tries against a 16-bit check).
        let mut seed = 12345u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut ok = 0;
        for _ in 0..500 {
            let mut f: Vec<u8> = (0..0x46).map(|_| rnd() as u8).collect();
            f[0] = 0x45;
            f[1] = 0x20;
            let mut man = manchester(&f);
            for m in man.iter_mut().skip(17) {
                *m *= 0.2 + (rnd() % 1000) as f32 / 1000.0;
            }
            ok += repair(&man, 0).is_some() as u32;
        }
        assert!(ok <= 4, "{ok}");
    }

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
