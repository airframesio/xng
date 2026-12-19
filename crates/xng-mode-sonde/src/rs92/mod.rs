//! Vaisala RS92 (RS92-SGP, RS92-AGP, RS92-D) radiosondes.
//!
//! Air interface: GFSK at 4800 symbols a second, Manchester coded, so 2400
//! bits a second, sent as UART characters (start bit, 8 data bits least
//! significant first, stop bit). One 240-byte frame a second:
//!
//! | offset | field |
//! |---|---|
//! | 0 | header `2A 2A 2A 2A 2A 10` |
//! | 6 | blocks: id, length in 16-bit words, data, CRC-16 |
//! | 216 | 24 Reed-Solomon parity bytes |
//!
//! Reed-Solomon RS(255,231) over GF(2^8) (0x11D, roots from alpha^0, the
//! RS41 code) protects bytes 6..216, shortened by 21 zero bytes. Block CRCs
//! are CRC-16/CCITT-FALSE over the block data, sent little-endian.
//!
//! Blocks, at fixed offsets in an SGP frame:
//!
//! | id | at | data |
//! |---|---|---|
//! | `65 10` | 0x08 | frame number (u16), 2 spare, serial (8 characters), 3 status, calibration fragment number (0..31) and 16 fragment bytes |
//! | `69 0C` | 0x2C | PTU: eight 24-bit channel readings |
//! | `67 3D` | 0x48 | GPS: time of week (u32 ms), 12 PRNs (5 bits each in four u16), 12 status bytes, 12 x 8 bytes of measurements |
//! | `68 05` | 0xC6 | auxiliary sensor (ozone) data |
//!
//! The sonde sends raw GPS measurements, not a position: a code-phase
//! counter per satellite (pseudorange = -counter x 0.2862 m, counted in
//! 1/1024 chips) and its change over a second (Doppler). The position needs
//! the satellites' orbits ([`gps`]): broadcast ephemerides or an almanac,
//! given with [`set_nav_data`] (or read from the file named by
//! `XNG_GPS_NAV`). Without them the frame is reported without a position.
//!
//! The 32 calibration fragments make a 512-byte table; from 0x40 it holds
//! 66 five-byte records, a coefficient index and a little-endian f32. A
//! channel's value is `x = 1 / (c[k7] - (ref1 - ch) / (ref1 - ref))`, then
//! the 5th-degree polynomial `c[k0..k5]` in `x` (temperature: k = 30..,
//! reference channel 8; humidity: 40.. and 50.., channel 7; pressure: 10..,
//! channel 8). Protocol notes: rs1729/RS `rs92/rs92.txt` and Haeberli
//! (2001), used as references only.

pub mod gps;

use crate::fsk::hamming_to_pattern;
use crate::report::{GpsFix, SondeReport};
use crate::rs::Rs41Rs;
use chrono::{DateTime, Duration, TimeZone, Utc};
use gps::{Measurement, NavData};
use serde_json::json;
use std::sync::{Arc, OnceLock, RwLock};

/// Manchester half-bit symbols per second.
pub const BAUD: f64 = 4800.0;
pub const FRAME_LEN: usize = 240;
pub const HEADER: [u8; 6] = [0x2A, 0x2A, 0x2A, 0x2A, 0x2A, 0x10];
/// First Reed-Solomon parity byte.
const PARITY_POS: usize = 216;
const DATA_LEN: usize = PARITY_POS - HEADER.len();

const POS_FRAME_NB: usize = 0x08;
const POS_ID: usize = 0x0C;
const POS_CAL_NB: usize = 0x17;
const POS_PTU: usize = 0x2C;
const POS_GPS: usize = 0x48;
const POS_AUX: usize = 0xC6;

/// GPS time minus UTC (leap seconds since 1980, unchanged since 2017).
const GPS_UTC_LEAP_S: i64 = 18;
/// Meters per counter step: c / 1.023 Mchip/s / 1024.
const CHIP_M: f64 = 299_792.458 / 1023.0 / 1024.0;
/// Doppler counter steps per code step: L1 / chip rate / 4.
const DOPPLER_STEPS: f64 = 1575.42 / 1.023 / 4.0;

/// Header chips matched: the last four header characters.
const SYNC_BYTES: [u8; 4] = [0x2A, 0x2A, 0x2A, 0x10];
const HEADER_TOL: u32 = 6;

/// UART bits of `bytes`, then Manchester chips (bit 1 = high, low).
fn sync_chips() -> Vec<u8> {
    let mut chips = Vec::new();
    for &b in &SYNC_BYTES {
        let mut bits = vec![0u8];
        bits.extend((0..8).map(|i| (b >> i) & 1));
        bits.push(1);
        for bit in bits {
            chips.push(bit);
            chips.push(1 - bit);
        }
    }
    chips
}

/// The sync as a symbol string for the type table.
pub const RAW_HEADER: &str =
    "01011001100110010110010110011001100101100101100110011001011001010101011001010110";

/// CRC-16/CCITT-FALSE.
pub fn crc16(data: &[u8]) -> u16 {
    let mut r = 0xFFFFu16;
    for &b in data {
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

/// Aux block status of an RS92 with an ozone interface (OIF92) attached.
const AUX_OZONE: u16 = 0x0300;

/// The `68 05` auxiliary block: a status word and four signed 16-bit
/// channels, all little-endian. Status `0303` (channels zero) means nothing
/// is attached and `0300` an ozone sonde (ra-firmware). The OIF92 sends the
/// ozone cell current, the pump temperature and two voltages (Vaisala
/// RS92 ozone manual), but no open decoder or document gives their order or
/// scaling, so the channels are reported as sent: `aux_channels` signed,
/// `aux` as four hex words like rs92mod and auto_rx (`aux_data` in its
/// logs).
#[derive(Debug, Clone, PartialEq)]
struct Aux {
    status: u16,
    channels: [i16; 4],
}

impl Aux {
    fn read(d: &[u8]) -> Option<Aux> {
        if d.len() < 10 {
            return None;
        }
        let w = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
        Some(Aux {
            status: w(0),
            channels: [0, 1, 2, 3].map(|k| w(2 + 2 * k) as i16),
        })
    }

    fn used(&self) -> bool {
        self.channels.iter().any(|&c| c != 0)
    }

    fn hex(&self) -> String {
        self.channels
            .iter()
            .map(|&c| format!("{:04x}", c as u16))
            .collect()
    }
}

/// Smallest data length the decoder reads from each block: blocks sit end
/// to end (data, CRC, next id and length), so a block's length is the gap
/// to the next one. A block that checks but is shorter is not read.
fn min_len(id: u8) -> usize {
    match id {
        0x65 => POS_PTU - POS_FRAME_NB - 4,
        0x69 => POS_GPS - POS_PTU - 4,
        0x67 => POS_AUX - POS_GPS - 4,
        _ => 3,
    }
}

/// Data of the block with `id` at `pos` (its id/length bytes just before)
/// when its length and CRC hold.
fn block(f: &[u8], pos: usize, id: u8) -> Option<&[u8]> {
    if pos < 2 || f.get(pos - 2) != Some(&id) {
        return None;
    }
    let len = 2 * *f.get(pos - 1)? as usize;
    if len < min_len(id) {
        return None;
    }
    let data = f.get(pos..pos + len)?;
    let crc = u16::from_le_bytes([*f.get(pos + len)?, *f.get(pos + len + 1)?]);
    (crc16(data) == crc).then_some(data)
}

/// Correct a frame in place with its Reed-Solomon parity; `erasures` are
/// frame byte offsets known to be unreliable. Returns the bytes changed.
pub fn correct(rs: &Rs41Rs, f: &mut [u8], erasures: &[usize]) -> Option<usize> {
    if f.len() < FRAME_LEN {
        return None;
    }
    // Codeword (coefficient of x^n at n): parity at 0..24, the data from
    // 24, zero padding above.
    let mut cw = [0u8; crate::rs::N];
    cw[..24].copy_from_slice(&f[PARITY_POS..FRAME_LEN]);
    cw[24..24 + DATA_LEN].copy_from_slice(&f[HEADER.len()..PARITY_POS]);
    let er: Vec<usize> = erasures
        .iter()
        .filter_map(|&p| match p {
            p if (PARITY_POS..FRAME_LEN).contains(&p) => Some(p - PARITY_POS),
            p if (HEADER.len()..PARITY_POS).contains(&p) => Some(24 + p - HEADER.len()),
            _ => None,
        })
        .collect();
    let n = rs.decode_errata(&mut cw, &er)?;
    if cw[24 + DATA_LEN..].iter().any(|&b| b != 0) {
        return None;
    }
    f[PARITY_POS..FRAME_LEN].copy_from_slice(&cw[..24]);
    f[HEADER.len()..PARITY_POS].copy_from_slice(&cw[24..24 + DATA_LEN]);
    Some(n)
}

/// A frame is good when its configuration block checks.
pub fn frame_ok(f: &[u8]) -> bool {
    f.len() >= FRAME_LEN && block(f, POS_FRAME_NB, 0x65).is_some()
}

static NAV: RwLock<Option<Arc<NavData>>> = RwLock::new(None);
static NAV_ENV: OnceLock<()> = OnceLock::new();

/// Set (or clear) the GPS orbits RS92 positions are computed from. The
/// application refreshes them (broadcast ephemerides daily, or an almanac).
pub fn set_nav_data(nav: Option<NavData>) {
    NAV_ENV.get_or_init(|| ());
    if let Ok(mut g) = NAV.write() {
        *g = nav.map(Arc::new);
    }
}

/// The current orbits; the first call reads `XNG_GPS_NAV` (a RINEX
/// navigation file or a SEM almanac) when nothing was set.
pub fn nav_data() -> Option<Arc<NavData>> {
    NAV_ENV.get_or_init(|| {
        if let Some(nav) = std::env::var("XNG_GPS_NAV")
            .ok()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| NavData::from_rinex(&t).or_else(|| NavData::from_sem(&t)))
        {
            if let Ok(mut g) = NAV.write() {
                *g = Some(Arc::new(nav));
            }
        }
    });
    NAV.read().ok()?.clone()
}

/// Raw GPS block contents.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpsRaw {
    pub tow_ms: u32,
    pub meas: Vec<Measurement>,
    /// Satellites the receiver reports locked.
    pub locked: usize,
}

/// Read the GPS block (`g` from the block's first byte).
pub fn gps_raw(g: &[u8]) -> Option<GpsRaw> {
    if g.len() < 0x62 - 0x48 + 12 * 8 {
        return None;
    }
    let tow_ms = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
    let words: Vec<u16> = (0..4)
        .map(|k| u16::from_le_bytes([g[6 + 2 * k], g[7 + 2 * k]]))
        .collect();
    let status = &g[0x0E..0x1A];
    let locked = |i: usize| status[i] & 0x0F == 0x0F;
    // Five bits per PRN; PRN 32 is sent as 0 with its sixth bit in the
    // next field's lowest bit (or, for the third in a word, the word's top
    // bit), so the PRN after a 32 in the same word is ambiguous by its
    // lowest bit.
    let mut prn = [0u8; 12];
    let mut ambiguous = [false; 12];
    for i in 0..12 {
        prn[i] = ((words[i / 3] >> (5 * (i % 3))) & 0x1F) as u8;
    }
    for i in 0..12 {
        if prn[i] != 0 || status[i] & 0x0F == 0 {
            continue;
        }
        let w = words[i / 3];
        let sixth = if i % 3 == 2 {
            w >> 15 & 1 == 1
        } else {
            prn[i + 1] & 1 == 1
        };
        if sixth {
            prn[i] = 32;
            if i % 3 != 2 {
                ambiguous[i + 1] = true;
            }
        }
    }
    let mut meas = Vec::new();
    for i in 0..12 {
        if prn[i] == 0 || !locked(i) {
            continue;
        }
        let d = &g[0x1A + 8 * i..0x1A + 8 * i + 8];
        let chips = u32::from_le_bytes([d[0], d[1], d[2], d[3]]);
        if chips == 0x7FFF_FFFF
            || chips == 0x5555_5555
            || (0x1000_0000..0xF000_0000).contains(&chips)
        {
            continue;
        }
        let delta = u32::from_le_bytes([d[4], d[5], d[6], 0]);
        // Signed 24-bit count; 0x555555 means no Doppler.
        let signed = ((delta << 8) as i32 >> 8) as f64;
        let rate = (delta != 0x55_5555).then(|| -signed * CHIP_M / DOPPLER_STEPS);
        let range = -(chips as i32 as f64) * CHIP_M;
        let p = prn[i];
        if ambiguous[i] {
            // Keep the reading that no other satellite already has; drop it
            // when both are free.
            let other = p ^ 1;
            let taken = |q: u8| (0..12).any(|j| j != i && prn[j] == q && locked(j));
            match (taken(p), taken(other)) {
                (true, false) if other != 0 => meas.push(Measurement {
                    prn: other,
                    range,
                    rate,
                }),
                (false, true) => meas.push(Measurement {
                    prn: p,
                    range,
                    rate,
                }),
                _ => {}
            }
            continue;
        }
        meas.push(Measurement {
            prn: p,
            range,
            rate,
        });
    }
    Some(GpsRaw {
        tow_ms,
        locked: (0..12).filter(|&i| locked(i)).count(),
        meas,
    })
}

/// UTC of a GPS time of week, in the week nearest `now`.
fn gps_datetime(tow_ms: u32, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if tow_ms >= 604_800_000 {
        return None;
    }
    let epoch = Utc.with_ymd_and_hms(1980, 1, 6, 0, 0, 0).single()?;
    let gps_now = now + Duration::seconds(GPS_UTC_LEAP_S);
    let weeks = (gps_now - epoch).num_seconds().div_euclid(604_800);
    let at = |w: i64| epoch + Duration::weeks(w) + Duration::milliseconds(tow_ms as i64);
    let t = [weeks - 1, weeks, weeks + 1]
        .into_iter()
        .map(at)
        .min_by_key(|t| (*t - gps_now).num_seconds().abs())?;
    Some(t - Duration::seconds(GPS_UTC_LEAP_S))
}

/// Calibration fragments of one sonde.
#[derive(Debug, Clone)]
struct Calibration {
    serial: String,
    bytes: [u8; 512],
    have: u32,
    coeff: Option<Box<[f32; 256]>>,
}

impl Calibration {
    fn new(serial: &str) -> Self {
        Self {
            serial: serial.to_string(),
            bytes: [0; 512],
            have: 0,
            coeff: None,
        }
    }

    fn add(&mut self, nb: u8, data: &[u8]) {
        if nb >= 32 || data.len() < 16 {
            return;
        }
        let k = nb as usize;
        self.bytes[16 * k..16 * k + 16].copy_from_slice(&data[..16]);
        self.have |= 1 << k;
        if self.have == u32::MAX && self.coeff.is_none() {
            let mut c = Box::new([0f32; 256]);
            for rec in self.bytes[0x40..0x40 + 66 * 5].chunks_exact(5) {
                c[rec[0] as usize] = f32::from_le_bytes([rec[1], rec[2], rec[3], rec[4]]);
            }
            self.coeff = Some(c);
        }
    }

    /// Transmit frequency (MHz) from fragment 0.
    fn freq_mhz(&self) -> Option<f64> {
        if self.have & 1 == 0 {
            return None;
        }
        let code = u16::from_le_bytes([self.bytes[2], self.bytes[3]]);
        let f = 400.0 + code as f64 * 0.01;
        (400.0..=406.0)
            .contains(&f)
            .then_some((f * 100.0).round() / 100.0)
    }
}

/// Temperature (°C), humidity (%) and pressure (hPa) from the PTU block.
fn ptu(c: &[f32; 256], m: &[u8]) -> (Option<f64>, Option<f64>, Option<f64>) {
    let ch = |k: usize| {
        (m[3 * k] as u32 | (m[3 * k + 1] as u32) << 8 | (m[3 * k + 2] as u32) << 16) as f64
    };
    let (temp, hum1, hum2, ref1, pres, ref3, ref4) =
        (ch(0), ch(1), ch(2), ch(3), ch(5), ch(6), ch(7));
    let value = |reading: f64, reference: f64, base: usize| -> Option<f64> {
        let span = ref1 - reference;
        if span == 0.0 {
            return None;
        }
        let x = 1.0 / (c[base + 7] as f64 - (ref1 - reading) / span);
        let p = (0..6)
            .rev()
            .fold(0.0, |acc, k| acc * x + c[base + k] as f64);
        p.is_finite().then_some(p)
    };
    let t = value(temp, ref4, 30).filter(|t| (-120.0..80.0).contains(t));
    let rh = match (value(hum1, ref3, 40), value(hum2, ref3, 50)) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
    .filter(|h| (-20.0..150.0).contains(h))
    .map(|h| h.clamp(0.0, 100.0));
    let p = value(pres, ref4, 10).filter(|p| (0.0..1200.0).contains(p));
    let r = |v: f64| (v * 100.0).round() / 100.0;
    (t.map(r), rh.map(r), p.map(r))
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

/// Streaming RS92 decoder on soft Manchester half-bit symbols.
pub struct Rs92Decoder {
    sync: Vec<u8>,
    window: std::collections::VecDeque<f32>,
    window_buf: Vec<f32>,
    captures: Vec<(Vec<f32>, bool)>,
    rs: Rs41Rs,
    cal: Option<Calibration>,
    last_frame: Option<(String, u16)>,
    /// Reference time for the GPS week (defaults to now).
    pub now: Option<DateTime<Utc>>,
    /// Every corrected frame, when set (fixture dumps).
    pub tap: Option<Vec<Vec<u8>>>,
    /// Symbols from the stream start, kept until the first sync
    /// ([`Rs92Decoder::look_back`]).
    head: Option<Vec<f32>>,
    /// RS92-NGP (1680 MHz): same frames, but the calibration is scrambled,
    /// so no weather and no calibrated frequency.
    ngp: bool,
}

/// Half-bit symbols per frame (frames follow each other without a gap).
const FRAME_SYMS: usize = 2 * 10 * FRAME_LEN;

impl Default for Rs92Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Rs92Decoder {
    pub fn new() -> Self {
        Self {
            sync: sync_chips(),
            window: Default::default(),
            window_buf: Vec::new(),
            captures: Vec::new(),
            rs: Rs41Rs::new(),
            cal: None,
            last_frame: None,
            now: None,
            tap: None,
            head: Some(Vec::with_capacity(2 * FRAME_SYMS)),
            ngp: false,
        }
    }

    /// A decoder for RS92-NGP, the 1680 MHz RS92: reports carry subtype
    /// `RS92-NGP` and no weather or calibrated frequency.
    pub fn new_ngp() -> Self {
        Self {
            ngp: true,
            ..Self::new()
        }
    }

    /// Feed soft half-bit symbols; returns a report per frame.
    pub fn process(&mut self, soft: &[f32]) -> Vec<SondeReport> {
        let mut out = Vec::new();
        let sl = self.sync.len();
        let need = 2 * 10 * (FRAME_LEN - HEADER.len());
        for &s in soft {
            if let Some(h) = &mut self.head {
                if h.len() < 2 * FRAME_SYMS {
                    h.push(s);
                } else {
                    self.head = None;
                }
            }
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
                if let Some(r) = self.handle_chips(&buf, inv) {
                    out.push(r);
                }
            }
            if self.window.len() == sl {
                self.window.pop_front();
            }
            self.window.push_back(s);
            if self.window.len() < sl {
                continue;
            }
            self.window_buf.clear();
            self.window_buf.extend(self.window.iter());
            let d = hamming_to_pattern(&self.window_buf, &self.sync, false);
            let di = hamming_to_pattern(&self.window_buf, &self.sync, true);
            if d.min(di) <= HEADER_TOL && self.captures.len() < 4 {
                if let Some(r) = self.look_back(di < d) {
                    out.push(r);
                }
                self.captures.push((Vec::with_capacity(need), di < d));
            }
        }
        out
    }

    /// At the first sync of the stream, read the frame before it from the
    /// stream start: frames follow each other without a gap, so it began
    /// exactly one frame earlier. When the stream began inside it, the
    /// missing symbols are 0 and their bytes are erased (up to 24 can be
    /// rebuilt by the Reed-Solomon code).
    fn look_back(&mut self, inv: bool) -> Option<SondeReport> {
        let head = self.head.take()?;
        let p = head.len() as isize;
        // from >= 0: the whole frame is here, but its header was cut or
        // missed; Reed-Solomon and the CRCs still check it.
        let from = p - FRAME_SYMS as isize;
        let need = 2 * 10 * (FRAME_LEN - HEADER.len());
        let chips: Vec<f32> = (0..need as isize)
            .map(|k| {
                let i = from + k;
                if i >= 0 && i < p {
                    head[i as usize]
                } else {
                    0.0
                }
            })
            .collect();
        self.handle_chips(&chips, inv)
    }

    /// Chips after the header to bytes (with per-byte reliabilities), then
    /// Reed-Solomon and the blocks.
    fn handle_chips(&mut self, chips: &[f32], inv: bool) -> Option<SondeReport> {
        let mut f = HEADER.to_vec();
        let mut weak = Vec::with_capacity(FRAME_LEN);
        for ch in chips.chunks_exact(20) {
            let mut b = 0u8;
            let mut rel = f32::MAX;
            for i in 0..8 {
                let c = &ch[2 * (i + 1)..2 * (i + 1) + 2];
                let v = if inv { c[1] - c[0] } else { c[0] - c[1] };
                if v >= 0.0 {
                    b |= 1 << i;
                }
                rel = rel.min(v.abs());
            }
            weak.push((f.len(), rel));
            f.push(b);
        }
        let mut fixed = None;
        let mut order = weak.clone();
        order.sort_by(|a, b| a.1.total_cmp(&b.1));
        // Bytes with no signal at all (before the stream start) are always
        // erased.
        let blank = weak.iter().filter(|w| w.1 == 0.0).count();
        for n_er in [0usize, 8, 16, 22, 24] {
            let n_er = n_er.max(blank);
            if n_er > 24 {
                break;
            }
            let mut g = f.clone();
            let er: Vec<usize> = order.iter().take(n_er).map(|w| w.0).collect();
            if let Some(n) = correct(&self.rs, &mut g, &er) {
                if frame_ok(&g) {
                    fixed = Some((g, n));
                    break;
                }
            }
        }
        // Past what Reed-Solomon can rebuild (a long fade, or a frame cut
        // by the end of the stream), each block still carries its own CRC:
        // report the blocks that check, as auto_rx does. The frame as a
        // whole failed, so its report says so (`crc_ok` false).
        if let Some((g, n)) = fixed {
            return self.handle_frame(&g, n as u32);
        }
        // Only blocks received whole count: missing symbols read as 0xFF,
        // and a block cut short could still pass its CRC.
        let blank: Vec<bool> = {
            let mut b = vec![false; f.len()];
            for &(i, rel) in &weak {
                b[i] = rel == 0.0;
            }
            b
        };
        if !frame_ok(&f) {
            return None;
        }
        let mut r = self.handle_frame_received(&f, 0, &blank)?;
        r.crc_ok = false;
        Some(r)
    }

    /// End of stream: frames still being read are cut short. Their
    /// missing symbols are erased (0) and the blocks that check are
    /// reported.
    pub fn finish(&mut self) -> Vec<SondeReport> {
        let need = 2 * 10 * (FRAME_LEN - HEADER.len());
        let mut out = Vec::new();
        for (mut buf, inv) in std::mem::take(&mut self.captures) {
            buf.resize(need, 0.0);
            if let Some(r) = self.handle_chips(&buf, inv) {
                out.push(r);
            }
        }
        out
    }

    /// Handle one corrected frame.
    pub fn handle_frame(&mut self, f: &[u8], fec_corrected: u32) -> Option<SondeReport> {
        self.handle_frame_received(f, fec_corrected, &[])
    }

    /// [`Self::handle_frame`], using only blocks none of whose bytes are
    /// marked in `blank` (bytes never received).
    fn handle_frame_received(
        &mut self,
        f: &[u8],
        fec_corrected: u32,
        blank: &[bool],
    ) -> Option<SondeReport> {
        fn received<'a>(f: &'a [u8], pos: usize, id: u8, blank: &[bool]) -> Option<&'a [u8]> {
            let d = block(f, pos, id)?;
            let span = pos - 2..(pos + d.len() + 2).min(blank.len());
            (!blank.get(span).is_some_and(|b| b.contains(&true))).then_some(d)
        }
        let block = |f, pos, id| received(f, pos, id, blank);
        let cfg = block(f, POS_FRAME_NB, 0x65)?;
        let frame_nb = u16::from_le_bytes([cfg[0], cfg[1]]);
        let id = &cfg[POS_ID - POS_FRAME_NB..POS_ID - POS_FRAME_NB + 8];
        if !id.iter().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        let serial = String::from_utf8_lossy(id).to_string();
        if self.last_frame.as_ref() == Some(&(serial.clone(), frame_nb)) {
            return None;
        }
        self.last_frame = Some((serial.clone(), frame_nb));
        if let Some(tap) = &mut self.tap {
            tap.push(f[..FRAME_LEN].to_vec());
        }
        if self
            .cal
            .as_ref()
            .map(|c| c.serial != serial)
            .unwrap_or(true)
        {
            self.cal = Some(Calibration::new(&serial));
        }
        let cal = self.cal.as_mut()?;
        let k = POS_CAL_NB - POS_FRAME_NB;
        cal.add(cfg[k], &cfg[k + 1..]);

        let (temp_c, humidity_pct, pressure_hpa) = match (&cal.coeff, block(f, POS_PTU, 0x69)) {
            (Some(c), Some(m)) if !self.ngp => ptu(c, m),
            _ => (None, None, None),
        };
        let raw = block(f, POS_GPS, 0x67).and_then(gps_raw);
        let now = self.now.unwrap_or_else(Utc::now);
        let datetime = raw.as_ref().and_then(|g| gps_datetime(g.tow_ms, now));
        let nav = nav_data();
        let fix = match (&raw, &nav) {
            (Some(g), Some(nav)) => gps::solve(nav, g.tow_ms as f64 / 1000.0, &g.meas),
            _ => None,
        };
        let gps_pos = fix.as_ref().and_then(|s| {
            let (speed, course, climb) = s
                .vel_ecef
                .map(|v| enu(v, s.lat, s.lon))
                .map_or((None, None, None), |(a, b, c)| {
                    (Some(round(a, 2)), Some(round(b, 1)), Some(round(c, 2)))
                });
            ((-1000.0..=60_000.0).contains(&s.alt)).then(|| GpsFix {
                lat: round(s.lat, 6),
                lon: round(s.lon, 6),
                alt_m: round(s.alt, 2),
                speed_ms: speed,
                course_deg: course,
                climb_ms: climb,
                num_sv: Some(s.sats as u32),
                alt_ref: Some("ellipsoid"),
            })
        });
        let aux = block(f, POS_AUX, 0x68).and_then(Aux::read);
        Some(SondeReport {
            kind: "rs92",
            serial: Some(serial),
            subtype: Some(if self.ngp { "RS92-NGP" } else { "RS92" }.into()),
            frame_num: Some(frame_nb as u32),
            gps_pos,
            datetime,
            temp_c,
            humidity_pct,
            pressure_hpa,
            extra: Some(json!({
                "freq_mhz": if self.ngp { None } else { cal.freq_mhz() },
                "calibration_fragments": cal.have.count_ones(),
                "sats_locked": raw.as_ref().map(|g| g.locked),
                "sats_measured": raw.as_ref().map(|g| g.meas.len()),
                "gps_orbits": nav.as_ref().map(|n| if n.almanac { "almanac" } else { "ephemeris" }),
                "gps_pdop": fix.as_ref().map(|s| round(s.pdop, 2)),
                "gps_rms_m": fix.as_ref().map(|s| round(s.rms, 1)),
                "aux_status": aux.as_ref().map(|a| format!("{:04x}", a.status)),
                "ozone": aux.as_ref().map(|a| a.status == AUX_OZONE),
                "aux_channels": aux.as_ref().filter(|a| a.used()).map(|a| a.channels),
                "aux": aux.as_ref().filter(|a| a.used()).map(Aux::hex),
            })),
            crc_ok: true,
            fec_corrected,
            raw: f[..FRAME_LEN].to_vec(),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The worked example frame in rs1729/RS `rs92/rs92.txt`.
    const EXAMPLE: &str = "2a2a2a2a2a106510e81820204b34393533393334006100083d3d07b342bb3e9809d3bc3f754c963bebfb690cca2b0fd9670f00670f8c0f11a458111e8810da410d30430ddc84673db01c852167ab07298b3cb05a536e0fffcf4faf7f4f3fff8fcfffffffff7fe5918aef20e8110175879900d0e0e900061f8c048aa393009edea1fe2557dc0019549f04b5160d00ae998b00e12a4200370b8608cacc1900b3e08905bd60040126da9303e1d4b4006d04a00573469700d6a98b00699f120195828f046ed7680503030000000000000000b27dff0202000200f0be2a40a7cd69b9ed0668ec12182e8560ea6dd0733612a1";

    fn example() -> Vec<u8> {
        (0..EXAMPLE.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&EXAMPLE[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn crc_is_ccitt_false() {
        assert_eq!(crc16(b"123456789"), 0x29B1);
    }

    #[test]
    fn example_frame_checks() {
        let f = example();
        assert_eq!(f.len(), FRAME_LEN);
        assert!(frame_ok(&f));
        assert!(block(&f, POS_PTU, 0x69).is_some());
        assert!(block(&f, POS_GPS, 0x67).is_some());
        assert!(block(&f, POS_AUX, 0x68).is_some());
        let rs = Rs41Rs::new();
        let mut g = f.clone();
        assert_eq!(correct(&rs, &mut g, &[]), Some(0));
        // Twelve byte errors are corrected.
        for k in 0..12 {
            g[10 + 17 * k] ^= 0x5A;
        }
        assert_eq!(correct(&rs, &mut g, &[]), Some(12));
        assert_eq!(g, f);
    }

    #[test]
    fn aux_block_without_instrument() {
        let mut d = Rs92Decoder::new();
        let r = d.handle_frame(&example(), 0).unwrap();
        let x = r.extra.unwrap();
        assert_eq!(x["aux_status"], "0303");
        assert_eq!(x["ozone"], false);
        assert!(x["aux_channels"].is_null());
        assert!(x["aux"].is_null());
    }

    #[test]
    fn aux_block_of_an_ozone_sonde() {
        let mut f = example();
        // Status 0x0300 and channels 1234, -2, 0x7FFF, 7 (little-endian).
        let data = [0x00, 0x03, 0xD2, 0x04, 0xFE, 0xFF, 0xFF, 0x7F, 0x07, 0x00];
        f[POS_AUX..POS_AUX + 10].copy_from_slice(&data);
        let crc = crc16(&data).to_le_bytes();
        f[POS_AUX + 10..POS_AUX + 12].copy_from_slice(&crc);
        let mut d = Rs92Decoder::new();
        let x = d.handle_frame(&f, 0).unwrap().extra.unwrap();
        assert_eq!(x["aux_status"], "0300");
        assert_eq!(x["ozone"], true);
        assert_eq!(x["aux_channels"], json!([1234, -2, 32767, 7]));
        // rs92mod's and auto_rx's `aux` string: the four words in hex.
        assert_eq!(x["aux"], "04d2fffe7fff0007");
        // A bad CRC drops the block.
        f[POS_AUX + 3] ^= 1;
        let mut d = Rs92Decoder::new();
        let x = d.handle_frame(&f, 0).unwrap().extra.unwrap();
        assert!(x["aux_status"].is_null() && x["ozone"].is_null());
    }

    #[test]
    fn example_frame_fields() {
        let mut d = Rs92Decoder::new();
        d.now = Some(Utc.with_ymd_and_hms(2015, 10, 17, 12, 0, 0).unwrap());
        let r = d.handle_frame(&example(), 0).unwrap();
        assert_eq!(r.serial.as_deref(), Some("K4953934"));
        assert_eq!(r.frame_num, Some(0x18E8));
        let g = gps_raw(block(&example(), POS_GPS, 0x67).unwrap()).unwrap();
        assert_eq!(g.tow_ms, 0x2185_1CB0);
        assert!(g.meas.len() >= 6, "{:?}", g.meas);
        let mut prns: Vec<u8> = g.meas.iter().map(|m| m.prn).collect();
        prns.sort();
        prns.dedup();
        assert_eq!(prns.len(), g.meas.len());
        // Saturday 12:12:51 GPS.
        assert_eq!(
            r.datetime.unwrap(),
            Utc.with_ymd_and_hms(2015, 10, 17, 12, 12, 51).unwrap() + Duration::milliseconds(760)
                - Duration::seconds(GPS_UTC_LEAP_S)
        );
    }

    /// UART bits then Manchester chips (+1 high, -1 low), as sent.
    fn chips(bytes: &[u8]) -> Vec<f32> {
        let mut out = Vec::new();
        for &b in bytes {
            let mut bits = vec![0u8];
            bits.extend((0..8).map(|i| (b >> i) & 1));
            bits.push(1);
            for bit in bits {
                let v = if bit == 1 { 1.0 } else { -1.0 };
                out.extend([v, -v]);
            }
        }
        out
    }

    #[test]
    fn frame_cut_by_the_end_of_stream_is_reported() {
        let mut d = Rs92Decoder::new();
        // Idle line, then the frame up to the middle of its GPS block:
        // too much missing for Reed-Solomon, but the configuration and
        // PTU blocks check.
        let mut s = vec![1.0f32, -1.0].repeat(400);
        s.extend(chips(&example()[..POS_GPS + 20]));
        assert!(d.process(&s).is_empty());
        let r = d.finish();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].serial.as_deref(), Some("K4953934"));
        assert_eq!(r[0].frame_num, Some(0x18E8));
        assert!(r[0].datetime.is_none());
        // Reed-Solomon failed: the report says so.
        assert!(!r[0].crc_ok);
        assert!(d.finish().is_empty());
    }

    #[test]
    fn sync_matches_table_string() {
        let s: String = sync_chips().iter().map(|b| (b'0' + b) as char).collect();
        assert_eq!(s, RAW_HEADER);
    }
}
