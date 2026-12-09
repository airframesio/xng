//! Meisei iMS-100 and RS-11G radiosondes (Japan).
//!
//! Air interface: 2-FSK at 2400 chips a second, biphase-S at 1200 bit/s:
//! every bit starts with a tone change, and a 0 changes tone again in the
//! middle (so a 1 is two equal chips, a 0 two different ones). Either tone
//! polarity reads the same.
//!
//! Each second carries two 600-bit frames, each sent as two 300-bit
//! subframes. The first starts with the header `04 9D CE`, the second with
//! `FB 62 30` (the complement but for the last bit). Six 46-bit blocks
//! follow each header. A block is a BCH codeword: the (63,51) code with
//! g(x) = x^12+x^10+x^8+x^5+x^4+x^3+1 shortened to (46,34), corrects two
//! bit errors, check bits last. Its 34 data bits are 16 bits, a parity bit
//! (1 when the 16 bits hold an even number of ones), 16 bits and a parity
//! bit. So a subframe holds 24 data bytes, MSB first.
//!
//! First subframe (both models):
//!
//! | bytes | field |
//! |---|---|
//! | 0..2 | frame counter, two a second |
//! | 4..8 | configuration value `cfg[counter % 64]`, a float (below) |
//! | 14 | `30` (even counter) or `31` (odd) |
//! | 15 | model: `C1` iMS-100, `A2` RS-11G |
//! | 20..22 | GPS time, milliseconds of the minute |
//! | 22, 23 | GPS time, hour and minute |
//!
//! The iMS-100 sends the time with even counters, big-endian; it is the
//! time of the position in the same frame. The RS-11G sends it with odd
//! counters, little-endian, for the position of the frame before.
//! Configuration slots 0, 16, 32 and 48 hold the serial number. The iMS-100
//! sends IEEE 754 floats with the two 16-bit halves swapped; the RS-11G
//! sends Microsoft binary format (`m0 m1 m2 exp`: value = 1.m x 2^(exp-129),
//! sign in the top bit of m2).
//!
//! Second subframe, even counters (GPS):
//!
//! | model | bytes | field |
//! |---|---|---|
//! | iMS-100 | 0..2 | date, `ddmmy` (last digit of the year) |
//! | | 2..6 / 6..10 | latitude / longitude, `ddmm.mmmm` x 10^4 |
//! | | 10..13 | altitude, m x 100 |
//! | | 18..20 | course, degrees x 100 |
//! | | 20..22 | speed, knots x 100 |
//! | RS-11G | 2..6 / 6..10 | latitude / longitude, degrees x 10^7 |
//! | | 10..14 | altitude, m x 100 |
//! | | 14..16 / 16..18 / 18..20 | speed, course, climb (x 100) |
//! | | 21..24 | year (low byte), month, day |
//!
//! Every value is big-endian unless noted.
//!
//! Weather: first subframes carry a reference count (bytes 2..4 when the
//! counter is a multiple of 4; the iMS-100 also at 12..14 when it is 3 mod
//! 4) and, with even counters, the temperature count at 10..12 and the
//! humidity count at 12..14. With `f = 4 x count / reference`:
//! - temperature: `x = 1 / (f - 1)`, resistance `R = c[a] + c[a+1] x +
//!   c[a+2] x^2 - c[a+3]` (kOhm; a = 53 iMS-100, 33 RS-11G), then the
//!   calibration table: resistances `c[33..45]` (RS-11G `c[37..48]`) at
//!   temperatures `c[17..29]` (`c[17..28]`), interpolated in log R.
//! - humidity: `c[49] + c[50] f + c[51] f^2 + c[52] f^3` percent.
//!
//! (Protocol notes: rs1729/RS `meisei100mod.c`, used as a reference only.)

use crate::report::{GpsFix, SondeReport};
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, TimeZone, Timelike, Utc};
use serde_json::json;
use std::sync::OnceLock;

/// Chips per second (two per bit).
pub const BAUD: f64 = 2400.0;
/// Subframe headers.
pub const HEADER_A: u32 = 0x049DCE;
pub const HEADER_B: u32 = 0xFB6230;
const HEADER_BITS: usize = 24;
const HEADER_TOL: u32 = 2;
pub const BLOCKS: usize = 6;
const BLOCK_BITS: usize = 46;
/// Bits in a subframe, header included.
pub const SUBFRAME_BITS: usize = HEADER_BITS + BLOCKS * BLOCK_BITS;
/// Chips from one first subframe to the next (half a second).
const FRAME_CHIPS: u64 = 4 * SUBFRAME_BITS as u64;
/// BCH generator x^12+x^10+x^8+x^5+x^4+x^3+1.
const BCH_G: u32 = 0b1_0101_0011_1001;
/// Least reliable bits tried when a block has more errors than the code
/// corrects.
const CHASE_BITS: usize = 5;
/// The header bits as sent, one character per bit (`types` table).
pub const RAW_HEADER: &str = "000001001001110111001110";

/// Remainder of a block (bits MSB first) divided by g(x); 0 for a codeword.
fn syndrome(bits: &[u8]) -> u16 {
    let mut r = 0u32;
    for &b in bits {
        r = (r << 1) | b as u32;
        if r >> 12 != 0 {
            r ^= BCH_G;
        }
    }
    r as u16
}

/// Error positions for every syndrome of one or two bit errors.
fn error_table() -> &'static [Option<(u8, u8)>] {
    static T: OnceLock<Vec<Option<(u8, u8)>>> = OnceLock::new();
    T.get_or_init(|| {
        let one = |i: usize| {
            let mut b = [0u8; BLOCK_BITS];
            b[i] = 1;
            syndrome(&b)
        };
        let s: Vec<u16> = (0..BLOCK_BITS).map(one).collect();
        let mut t = vec![None; 4096];
        for i in 0..BLOCK_BITS {
            t[s[i] as usize] = Some((i as u8, i as u8));
            for j in i + 1..BLOCK_BITS {
                t[(s[i] ^ s[j]) as usize] = Some((i as u8, j as u8));
            }
        }
        t
    })
}

/// True when both 16-bit halves of a block have the right parity bit.
fn parity_ok(bits: &[u8]) -> bool {
    [0, 17].iter().all(|&h| {
        let ones: u32 = bits[h..h + 16].iter().map(|&b| b as u32).sum();
        ones.is_multiple_of(2) == (bits[h + 16] == 1)
    })
}

/// Decode one block from soft bits (positive = 1): hard decision and BCH,
/// else flips of the least reliable bits first (Chase). Returns the 32
/// data bits and the bits corrected.
pub fn decode_block(soft: &[f32]) -> Option<(u32, u32)> {
    let table = error_table();
    let hard: Vec<u8> = soft.iter().map(|&s| (s >= 0.0) as u8).collect();
    let fix = |bits: &mut [u8]| -> Option<u32> {
        let s = syndrome(bits);
        if s == 0 {
            return Some(0);
        }
        let (i, j) = table[s as usize]?;
        bits[i as usize] ^= 1;
        if i == j {
            return Some(1);
        }
        bits[j as usize] ^= 1;
        Some(2)
    };
    let mut best: Option<(f32, Vec<u8>, u32)> = None;
    let mut bits = hard.clone();
    if let Some(n) = fix(&mut bits) {
        if parity_ok(&bits) {
            best = Some((0.0, bits, n));
        }
    }
    if best.is_none() {
        let mut order: Vec<usize> = (0..BLOCK_BITS).collect();
        order.sort_by(|&a, &b| soft[a].abs().total_cmp(&soft[b].abs()));
        let weak = &order[..CHASE_BITS];
        for mask in 1u32..1 << CHASE_BITS {
            let mut bits = hard.clone();
            for (k, &p) in weak.iter().enumerate() {
                if mask >> k & 1 == 1 {
                    bits[p] ^= 1;
                }
            }
            if fix(&mut bits).is_none() || !parity_ok(&bits) {
                continue;
            }
            // Cost: confidence of every bit that now differs from the hard
            // decision.
            let cost: f32 = (0..BLOCK_BITS)
                .filter(|&p| bits[p] != hard[p])
                .map(|p| soft[p].abs())
                .sum();
            if best.as_ref().is_none_or(|b| cost < b.0) {
                let n = (0..BLOCK_BITS).filter(|&p| bits[p] != hard[p]).count() as u32;
                best = Some((cost, bits, n));
            }
        }
    }
    let (_, bits, n) = best?;
    let word = |h: usize| {
        bits[h..h + 16]
            .iter()
            .fold(0u32, |v, &b| (v << 1) | b as u32)
    };
    Some((word(0) << 16 | word(17), n))
}

/// Decode the six blocks after a header: 24 data bytes and the bits
/// corrected in each block (block k holds bytes 4k..4k+4).
pub fn decode_subframe(soft: &[f32]) -> Option<([u8; 24], [u32; BLOCKS])> {
    if soft.len() < BLOCKS * BLOCK_BITS {
        return None;
    }
    let mut data = [0u8; 24];
    let mut fixed = [0; BLOCKS];
    for k in 0..BLOCKS {
        let (w, n) = decode_block(&soft[k * BLOCK_BITS..(k + 1) * BLOCK_BITS])?;
        data[4 * k..4 * k + 4].copy_from_slice(&w.to_be_bytes());
        fixed[k] = n;
    }
    Some((data, fixed))
}

/// Only a block that needed no correction is taken as sent: a corrected
/// block can be a wrong codeword, so its values need other evidence.
fn sure(fixes: u32) -> bool {
    fixes == 0
}

/// Meisei models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    Ims100,
    Rs11g,
}

impl Model {
    fn from_byte(b: u8) -> Option<Self> {
        match b {
            0xC1 => Some(Model::Ims100),
            0xA2 => Some(Model::Rs11g),
            _ => None,
        }
    }

    pub fn kind(self) -> &'static str {
        match self {
            Model::Ims100 => "ims100",
            Model::Rs11g => "rs11g",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Model::Ims100 => "iMS-100",
            Model::Rs11g => "RS-11G",
        }
    }

    /// A configuration value.
    pub fn cfg_value(self, b: [u8; 4]) -> f64 {
        match self {
            Model::Ims100 => f32::from_bits(u32::from_be_bytes([b[2], b[3], b[0], b[1]])) as f64,
            Model::Rs11g => {
                let exp = b[3] as i32;
                if exp == 0 {
                    return 0.0;
                }
                let mant = ((b[2] as u32 | 0x80) << 16) | (b[1] as u32) << 8 | b[0] as u32;
                let v = mant as f64 * 2f64.powi(exp - 152);
                if b[2] & 0x80 != 0 {
                    -v
                } else {
                    v
                }
            }
        }
    }
}

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn round(v: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (v * p).round() / p
}

/// `ddmm.mmmm` x 10^4 to degrees.
fn nmea(v: i32) -> f64 {
    let a = v.unsigned_abs() as f64;
    let deg = (a / 1e6).floor();
    let d = deg + (a - deg * 1e6) / 1e4 / 60.0;
    if v < 0 {
        -d
    } else {
        d
    }
}

/// The year nearest `now` (not after next year) that `matches`.
fn year_near(now: DateTime<Utc>, matches: impl Fn(i32) -> bool) -> Option<i32> {
    let y = now.year() + 1;
    (y - 300..=y).rev().find(|&y| matches(y))
}

/// Frame counter difference `a - b` (the counter wraps at 2^16).
fn cnt_diff(a: u16, b: u16) -> i32 {
    a.wrapping_sub(b) as i16 as i32
}

/// Streaming Meisei decoder on soft chips (positive = one tone).
pub struct MeiseiDecoder {
    /// Soft bit ending at each recent chip: the bit made of that chip and
    /// the one before (positive = equal chips = 1).
    bits: Vec<f32>,
    prev_chip: f32,
    /// Chips seen.
    seen: u64,
    hold_until: u64,
    /// Subframes being captured: (start chip, first subframe, soft bits).
    captures: Vec<(u64, bool, Vec<f32>)>,
    headers: [[u8; HEADER_BITS]; 2],
    model: Option<Model>,
    /// Latest first subframe: counter and its header's chip.
    last_a: Option<(u16, u64)>,
    /// Configuration values by slot, as sent.
    cfg: [Option<[u8; 4]>; 64],
    /// Latest copy of each slot, kept or not.
    cfg_seen: [Option<[u8; 4]>; 64],
    /// Counter of the position the latest GPS time is for, and the time
    /// (time of day and milliseconds of the minute).
    time_ref: Option<(u16, NaiveTime)>,
    /// Latest fix: counter, latitude, longitude, altitude and speed.
    last_fix: Option<(u16, f64, f64, f64, f64)>,
    /// Course and climb rate of the last fix (climb: RS-11G only).
    /// The last fix whose blocks all came through as sent: counter,
    /// altitude, speed, course and climb rate as sent.
    last_sure: Option<(u16, f64, Option<f64>, Option<f64>, Option<f64>)>,
    /// Latest date the sonde sent.
    date: Option<NaiveDate>,
    /// GPS time of the frame that sent `date`, to roll it over midnight.
    date_at: Option<NaiveTime>,
    last_report: Option<u16>,
    /// Reference count for the weather sensors.
    f_ref: Option<u16>,
    /// Temperature and humidity measured in the first subframe with this
    /// counter.
    ptu: Option<(u16, Option<f64>, Option<f64>)>,
    /// Day used when the sonde sends none (normally today).
    pub now: Option<DateTime<Utc>>,
    /// Every decoded subframe, when set (fixture dumps): `A <chip> <fixes>
    /// <hex>` for first subframes, `B <counter> <fixes> <hex>` for second
    /// ones (`fixes`: bits corrected per block).
    pub tap: Option<Vec<String>>,
}

impl Default for MeiseiDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl MeiseiDecoder {
    pub fn new() -> Self {
        let pat = |h: u32| {
            let mut p = [0u8; HEADER_BITS];
            for (i, b) in p.iter_mut().enumerate() {
                *b = (h >> (HEADER_BITS - 1 - i) & 1) as u8;
            }
            p
        };
        Self {
            bits: Vec::new(),
            prev_chip: 0.0,
            seen: 0,
            hold_until: 0,
            captures: Vec::new(),
            headers: [pat(HEADER_A), pat(HEADER_B)],
            model: None,
            last_a: None,
            cfg: [None; 64],
            cfg_seen: [None; 64],
            time_ref: None,
            last_fix: None,
            last_sure: None,
            date: None,
            date_at: None,
            last_report: None,
            f_ref: None,
            ptu: None,
            now: None,
            tap: None,
        }
    }

    /// Feed soft chips; returns a report per new position.
    pub fn process(&mut self, chips: &[f32]) -> Vec<SondeReport> {
        let mut out = Vec::new();
        let span = 2 * HEADER_BITS - 1;
        for &c in chips {
            // ML soft bit of a chip pair: equal chips (1) or different (0).
            let b = (self.prev_chip + c).abs() - (self.prev_chip - c).abs();
            self.prev_chip = c;
            self.seen += 1;

            // Captures take every other chip's bit.
            let mut done = Vec::new();
            let seen = self.seen;
            self.captures.retain_mut(|(start, first, buf)| {
                if (seen - *start).is_multiple_of(2) {
                    buf.push(b);
                    if buf.len() == BLOCKS * BLOCK_BITS {
                        done.push((*start, *first, std::mem::take(buf)));
                        return false;
                    }
                }
                true
            });
            for (start, first, buf) in done {
                if let Some(r) = self.handle_soft(start, first, &buf) {
                    out.push(r);
                }
            }

            if self.bits.len() == span {
                self.bits.remove(0);
            }
            self.bits.push(b);
            if self.bits.len() < span || self.seen < self.hold_until {
                continue;
            }
            for (k, h) in self.headers.iter().enumerate() {
                let d = self
                    .bits
                    .iter()
                    .step_by(2)
                    .zip(h)
                    .filter(|(s, &p)| (**s >= 0.0) != (p == 1))
                    .count() as u32;
                if d <= HEADER_TOL {
                    self.captures.push((self.seen, k == 0, Vec::new()));
                    self.hold_until = self.seen + 1;
                }
            }
        }
        out
    }

    /// One captured subframe (`start` = chip of its header's last bit).
    fn handle_soft(&mut self, start: u64, first: bool, soft: &[f32]) -> Option<SondeReport> {
        let (data, fixed) = decode_subframe(soft)?;
        let hex = |d: &[u8; 24]| {
            let fixes: String = fixed.iter().map(|n| n.min(&9).to_string()).collect();
            let bytes: String = d.iter().map(|b| format!("{b:02X}")).collect();
            format!("{fixes} {bytes}")
        };
        if first {
            if let Some(tap) = &mut self.tap {
                tap.push(format!("A {start} {}", hex(&data)));
            }
            self.handle_first(start, &data, fixed);
            None
        } else {
            // The counter of the first subframe before this one.
            let cnt = self.counter_at(start - FRAME_CHIPS / 2)?;
            if let Some(tap) = &mut self.tap {
                tap.push(format!("B {cnt} {}", hex(&data)));
            }
            self.handle_second(cnt, &data, fixed)
        }
    }

    /// The counter a first subframe starting at chip `at` has, from the
    /// latest one (up to two minutes back).
    fn counter_at(&self, at: u64) -> Option<u16> {
        let (cnt, last) = self.last_a?;
        let frames = (at as f64 - last as f64) / FRAME_CHIPS as f64;
        if (frames - frames.round()).abs() > 0.05 || !(0.0..=240.0).contains(&frames) {
            return None;
        }
        Some(cnt.wrapping_add(frames.round() as u16))
    }

    /// Handle a decoded first subframe.
    pub fn handle_first(&mut self, start: u64, d: &[u8; 24], fixed: [u32; BLOCKS]) {
        let cnt = be16(&d[0..2]);
        if d[14] != 0x30 | (cnt & 1) as u8 {
            return;
        }
        // A counter that disagrees with the chips counted since the last
        // one is believed only from a block taken as sent.
        if let Some(pred) = self.counter_at(start) {
            if pred != cnt && !sure(fixed[0]) {
                return;
            }
        }
        let Some(model) = Model::from_byte(d[15]) else {
            return;
        };
        if self.model != Some(model) {
            // Another sonde on the channel.
            self.cfg = [None; 64];
            self.cfg_seen = [None; 64];
            self.time_ref = None;
            self.last_fix = None;
            self.last_sure = None;
            self.date = None;
            self.date_at = None;
            self.f_ref = None;
            self.ptu = None;
        }
        self.model = Some(model);
        // Two copies of one subframe (two header matches): keep the first.
        if matches!(self.last_a, Some((c, _)) if c == cnt) {
            return;
        }
        self.last_a = Some((cnt, start));
        // A configuration value is kept when its block needed at most one
        // correction, or two copies agree.
        let slot = (cnt % 64) as usize;
        let value = [d[4], d[5], d[6], d[7]];
        if fixed[1] <= 1 || self.cfg_seen[slot] == Some(value) {
            self.cfg[slot] = Some(value);
        }
        self.cfg_seen[slot] = Some(value);
        match cnt % 4 {
            0 if fixed[0] <= 1 => self.f_ref = Some(be16(&d[2..4])),
            3 if model == Model::Ims100 && fixed[3] <= 1 => self.f_ref = Some(be16(&d[12..14])),
            _ => {}
        }
        if cnt.is_multiple_of(2) {
            let t = (fixed[2] <= 2)
                .then(|| self.temperature(model, be16(&d[10..12])))
                .flatten();
            let u = (fixed[3] <= 2)
                .then(|| self.humidity(be16(&d[12..14])))
                .flatten();
            self.ptu = Some((cnt, t, u));
        }
        let (ms, time_cnt) = match model {
            Model::Ims100 if cnt.is_multiple_of(2) => (be16(&d[20..22]), cnt),
            Model::Rs11g if cnt % 2 == 1 => {
                (u16::from_le_bytes([d[20], d[21]]), cnt.wrapping_sub(1))
            }
            _ => return,
        };
        let (hh, mm) = (d[22] as u32, d[23] as u32);
        if ms >= 60_000 {
            return;
        }
        let Some(t) = NaiveTime::from_hms_milli_opt(hh, mm, ms as u32 / 1000, ms as u32 % 1000)
        else {
            return;
        };
        // A time from a heavily corrected block must agree with the last.
        let agrees = self
            .time_at(time_cnt)
            .is_some_and(|p| (t - p).num_milliseconds().abs() < 1000);
        if sure(fixed[5]) || agrees {
            self.time_ref = Some((time_cnt, t));
        }
    }

    fn cfg_at(&self, model: Model, slot: usize) -> Option<f64> {
        Some(model.cfg_value(self.cfg[slot]?)).filter(|v| v.is_finite())
    }

    /// Sensor count over the reference count, x 4.
    fn ratio(&self, count: u16) -> Option<f64> {
        let r = self.f_ref.filter(|&r| r != 0)?;
        Some(4.0 * count as f64 / r as f64)
    }

    /// Temperature (°C) from the main sensor's count.
    fn temperature(&self, model: Model, count: u16) -> Option<f64> {
        let (poly, table, points) = match model {
            Model::Ims100 => (53, 33, 12),
            Model::Rs11g => (33, 37, 11),
        };
        let c = |k: usize| self.cfg_at(model, k);
        let rs: Vec<f64> = (table..table + points).map(c).collect::<Option<_>>()?;
        let ts: Vec<f64> = (17..17 + points).map(c).collect::<Option<_>>()?;
        // Resistance rises and temperature falls along the table.
        if rs.windows(2).any(|w| w[1] <= w[0])
            || ts.windows(2).any(|w| w[1] >= w[0])
            || rs[0] <= 0.0
        {
            return None;
        }
        let f = self.ratio(count)?;
        if f <= 1.0 {
            return None;
        }
        let x = 1.0 / (f - 1.0);
        let r = c(poly)? + c(poly + 1)? * x + c(poly + 2)? * x * x - c(poly + 3)?;
        let t = if r <= rs[0] {
            ts[0]
        } else if r >= rs[points - 1] {
            ts[points - 1]
        } else {
            let j = rs.windows(2).position(|w| r < w[1])?;
            let k = (r.ln() - rs[j].ln()) / (rs[j + 1].ln() - rs[j].ln());
            ts[j] + k * (ts[j + 1] - ts[j])
        };
        (-100.0..=60.0).contains(&t).then(|| round(t, 2))
    }

    /// Relative humidity (%) from the humidity sensor's count.
    fn humidity(&self, count: u16) -> Option<f64> {
        let model = self.model?;
        let f = self.ratio(count)?;
        let c = |k: usize| self.cfg_at(model, k);
        let h = c(49)? + c(50)? * f + c(51)? * f * f + c(52)? * f * f * f;
        h.is_finite().then(|| round(h.clamp(0.0, 100.0), 2))
    }

    /// The time of the position with counter `cnt`, from the latest GPS
    /// time (up to two minutes away).
    fn time_at(&self, cnt: u16) -> Option<NaiveTime> {
        let (c, t) = self.time_ref?;
        let half = cnt_diff(cnt, c);
        (-240..=240)
            .contains(&half)
            .then(|| t + chrono::Duration::milliseconds(500 * half as i64))
    }

    /// The serial number, once a serial slot was received.
    pub fn serial(&self) -> Option<String> {
        let model = self.model?;
        [0, 16, 32, 48].iter().find_map(|&s| {
            let v = model.cfg_value(self.cfg[s]?);
            ((1.0..1e9).contains(&v) && v.fract() == 0.0).then(|| format!("{}", v as u64))
        })
    }

    /// Handle a decoded second subframe whose counter is `cnt`.
    pub fn handle_second(
        &mut self,
        cnt: u16,
        d: &[u8; 24],
        fixed: [u32; BLOCKS],
    ) -> Option<SondeReport> {
        let model = self.model?;
        if cnt % 2 == 1 || self.last_report == Some(cnt) {
            return None;
        }
        let now = self.now.unwrap_or_else(Utc::now);
        let (gps, date) = match model {
            Model::Ims100 => {
                let lat = nmea(be32(&d[2..6]) as i32);
                let lon = nmea(be32(&d[6..10]) as i32);
                // 24-bit signed.
                let alt = ((be32(&d[9..13]) << 8) as i32 >> 8) as f64 / 100.0;
                let course = be16(&d[18..20]) as f64 / 100.0;
                let speed = be16(&d[20..22]) as f64 / 100.0 * 1852.0 / 3600.0;
                let v = be16(&d[0..2]) as u32;
                let (day, month, digit) = (v / 1000, v / 10 % 100, (v % 10) as i32);
                let date = year_near(now, |y| y.rem_euclid(10) == digit)
                    .and_then(|y| NaiveDate::from_ymd_opt(y, month, day));
                (
                    GpsFix {
                        lat: round(lat, 6),
                        lon: round(lon, 6),
                        alt_m: round(alt, 2),
                        speed_ms: Some(round(speed, 2)),
                        course_deg: Some(round(course, 2)),
                        ..Default::default()
                    },
                    date,
                )
            }
            Model::Rs11g => {
                let lat = be32(&d[2..6]) as i32 as f64 / 1e7;
                let lon = be32(&d[6..10]) as i32 as f64 / 1e7;
                let alt = be32(&d[10..14]) as i32 as f64 / 100.0;
                let speed = be16(&d[14..16]) as f64 / 100.0;
                let course = be16(&d[16..18]) as f64 / 100.0;
                let climb = be16(&d[18..20]) as i16 as f64 / 100.0;
                let date = year_near(now, |y| y & 0xFF == d[21] as i32)
                    .and_then(|y| NaiveDate::from_ymd_opt(y, d[22] as u32, d[23] as u32));
                (
                    GpsFix {
                        lat: round(lat, 7),
                        lon: round(lon, 7),
                        alt_m: round(alt, 2),
                        speed_ms: Some(speed),
                        course_deg: Some(course),
                        climb_ms: Some(climb),
                        ..Default::default()
                    },
                    date,
                )
            }
        };
        let valid = (-90.0..=90.0).contains(&gps.lat)
            && (-180.0..=180.0).contains(&gps.lon)
            && (gps.lat != 0.0 || gps.lon != 0.0)
            && (-1000.0..=60_000.0).contains(&gps.alt_m)
            && gps.course_deg.is_some_and(|c| c <= 360.0)
            && gps.speed_ms.is_some_and(|v| v <= 200.0)
            && gps.climb_ms.is_none_or(|v| v.abs() <= 100.0);
        if !valid {
            return None;
        }
        // Every block taken as sent, else the fix must follow on from the
        // last one: a wrong correction usually moves one field far. With no
        // recent fix to compare with, blocks that needed one correction
        // each are enough (a wrong codeword one bit away from what was
        // received, with both parity bits right, takes four or more bit
        // errors), so a weak signal still gets its first fix.
        let all_sure = fixed.iter().all(|&n| sure(n));
        let dt_last = self
            .last_fix
            .map(|(c, ..)| cnt_diff(cnt, c) as f64 / 2.0)
            .filter(|dt| (0.0..=60.0).contains(dt));
        let first_fix = dt_last.is_none() && fixed.iter().all(|&n| n <= 1);
        if !all_sure && !first_fix {
            let (Some(dt), Some((_, lat, lon, alt, speed))) = (dt_last, self.last_fix) else {
                return None;
            };
            let north = (gps.lat - lat) * 111_320.0;
            let east = (gps.lon - lon) * 111_320.0 * lat.to_radians().cos();
            let follows = north.hypot(east) <= (speed + 30.0) * dt + 50.0
                && (gps.alt_m - alt).abs() <= 15.0 * dt + 20.0
                && gps
                    .speed_ms
                    .is_some_and(|v| (v - speed).abs() <= 10.0 * dt + 5.0);
            // Course and climb rate share a block the checks above do not
            // cover (RS-11G bytes 16..20): a wrong correction there once
            // gave a 55 m/s climb between two 4.3 m/s fixes. They are
            // compared with the last fix taken as sent, so that one wrong
            // value let through does not turn the right ones after it away.
            let sure_ref = self.last_sure.and_then(|(c, alt, speed, course, climb)| {
                let dt = cnt_diff(cnt, c) as f64 / 2.0;
                (0.0..=60.0)
                    .contains(&dt)
                    .then_some((dt, alt, speed, course, climb))
            });
            // Horizontal velocity as a vector: a balloon's wind changes
            // slowly, so a fix 13 s on with the course 84 degrees off
            // (once seen at 14 dB) did not follow. GPS speed itself swings
            // by a few m/s from second to second in a jet stream.
            let course_ok = match (sure_ref, gps.course_deg, gps.speed_ms) {
                (Some((dt, _, Some(v0), Some(a), _)), Some(b), Some(v)) => {
                    let (a, b) = (a.to_radians(), b.to_radians());
                    let dn = v * b.cos() - v0 * a.cos();
                    let de = v * b.sin() - v0 * a.sin();
                    dn.hypot(de) <= 1.0 * dt + 5.0 + 0.15 * v0.max(v)
                }
                _ => true,
            };
            // Climb rate, and the altitude it predicts.
            let climb_ok = match (sure_ref, gps.climb_ms) {
                (Some((dt, alt0, _, _, Some(a))), Some(b)) => {
                    (b - a).abs() <= 1.0 * dt + 4.0
                        && (gps.alt_m - alt0 - a * dt).abs() <= 1.5 * dt + 15.0
                }
                _ => true,
            };
            if !follows || !course_ok || !climb_ok {
                return None;
            }
        }
        if all_sure {
            self.last_sure = Some((cnt, gps.alt_m, gps.speed_ms, gps.course_deg, gps.climb_ms));
        }
        let mut gps = gps;
        if gps.climb_ms.is_none() {
            // The iMS-100 sends no climb rate: from the previous fix.
            gps.climb_ms = dt_last
                .filter(|&dt| dt > 0.0 && dt <= 5.0)
                .zip(self.last_fix)
                .map(|(dt, (.., alt, _))| round((gps.alt_m - alt) / dt, 2));
        }
        self.last_fix = Some((
            cnt,
            gps.lat,
            gps.lon,
            gps.alt_m,
            gps.speed_ms.unwrap_or(0.0),
        ));
        self.last_report = Some(cnt);

        // The date's block (iMS-100 0, RS-11G 5) taken as sent, or the same
        // date as before.
        let date_block = if model == Model::Ims100 { 0 } else { 5 };
        let time = self.time_at(cnt);
        let date = match date {
            Some(d) if sure(fixed[date_block]) || self.date.is_none_or(|p| p == d) => {
                // Keep the old reference for the same date when this frame
                // has no GPS time.
                if time.is_some() || self.date != Some(d) {
                    self.date_at = time;
                }
                self.date = Some(d);
                Some(d)
            }
            // A date from an earlier frame: move it on if the time has
            // crossed midnight since.
            _ => self.date.map(|d| match (time, self.date_at) {
                (Some(t), Some(a)) => roll_day(d, a, t),
                _ => d,
            }),
        };

        // Time: the latest GPS time moved on by the counter.
        let datetime = time.map(|t| {
            let t = t - chrono::Duration::nanoseconds(t.nanosecond() as i64);
            let day = date.unwrap_or_else(|| now.date_naive());
            Utc.from_utc_datetime(&day.and_time(t))
        });

        let ptu = self.ptu.filter(|p| p.0 == cnt).map(|(_, t, u)| (t, u));
        Some(SondeReport {
            kind: model.kind(),
            serial: self.serial(),
            subtype: Some(model.name().into()),
            frame_num: Some(cnt as u32),
            gps_pos: Some(gps),
            datetime,
            temp_c: ptu.and_then(|p| p.0),
            humidity_pct: ptu.and_then(|p| p.1),
            extra: Some(json!({ "date_from_sonde": date.is_some() })),
            crc_ok: true,
            fec_corrected: fixed.iter().sum(),
            raw: d.to_vec(),
            ..Default::default()
        })
    }
}

/// The day of time `t`, given that time `a` fell on day `d` and the two
/// are less than 12 h apart.
fn roll_day(d: NaiveDate, a: NaiveTime, t: NaiveTime) -> NaiveDate {
    let delta = (t - a).num_seconds();
    if delta < -43_200 {
        d.succ_opt().unwrap_or(d)
    } else if delta > 43_200 {
        d.pred_opt().unwrap_or(d)
    } else {
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_rolls_over_midnight() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
        let t = |h, m| NaiveTime::from_hms_opt(h, m, 0).unwrap();
        assert_eq!(
            roll_day(d, t(23, 59), t(0, 1)),
            NaiveDate::from_ymd_opt(2027, 1, 1).unwrap()
        );
        assert_eq!(
            roll_day(d, t(0, 1), t(23, 59)),
            NaiveDate::from_ymd_opt(2026, 12, 30).unwrap()
        );
        assert_eq!(roll_day(d, t(10, 0), t(10, 5)), d);
    }

    fn block_bits(w: u32) -> Vec<u8> {
        // 16 + parity + 16 + parity, then the 12 check bits.
        let mut b = Vec::new();
        for half in [w >> 16, w & 0xFFFF] {
            for i in (0..16).rev() {
                b.push((half >> i & 1) as u8);
            }
            b.push((half.count_ones() % 2 == 0) as u8);
        }
        let mut m = b.clone();
        m.extend([0u8; 12]);
        let r = syndrome(&m);
        for i in (0..12).rev() {
            b.push((r >> i & 1) as u8);
        }
        b
    }

    fn soft(bits: &[u8]) -> Vec<f32> {
        bits.iter()
            .map(|&b| if b == 1 { 1.0 } else { -1.0 })
            .collect()
    }

    #[test]
    fn blocks_correct_two_errors() {
        let w = 0x0225_DA26;
        let b = block_bits(w);
        assert_eq!(syndrome(&b), 0);
        assert_eq!(decode_block(&soft(&b)), Some((w, 0)));
        let mut e = soft(&b);
        e[3] = -e[3];
        e[40] = -e[40];
        assert_eq!(decode_block(&e), Some((w, 2)));
    }

    #[test]
    fn weak_bits_correct_more_errors() {
        let w = 0x1234_5678;
        let mut e = soft(&block_bits(w));
        // Four errors, all on weak bits: too many for the code alone.
        for p in [1, 9, 20, 33] {
            e[p] *= -0.2;
        }
        assert_eq!(decode_block(&e), Some((w, 4)));
    }

    #[test]
    fn floats_of_both_models() {
        // Serial slots of the two sample sondes.
        assert_eq!(
            Model::Ims100.cfg_value([0x77, 0x10, 0x4A, 0x00]),
            2_104_772.0
        );
        assert_eq!(
            Model::Rs11g.cfg_value([0x1E, 0xC9, 0x59, 0x97]),
            7_136_399.0
        );
        assert_eq!(Model::Rs11g.cfg_value([0x00, 0x00, 0x70, 0x84]), 15.0);
    }

    #[test]
    fn nmea_positions() {
        assert!((nmea(36_035_110) - 36.058_516_7).abs() < 1e-6);
        assert!((nmea(-140_077_836) + 140.129_727).abs() < 1e-6);
    }

    #[test]
    fn header_pattern() {
        let s: String = (0..24)
            .map(|i| {
                if HEADER_A >> (23 - i) & 1 == 1 {
                    '1'
                } else {
                    '0'
                }
            })
            .collect();
        assert_eq!(s, RAW_HEADER);
        assert_eq!(HEADER_A ^ HEADER_B, 0xFF_FFFE);
    }
}
