//! InterMet iMet-54 (and iMet-50) radiosondes.
//!
//! Air interface: GFSK at 4800 bit/s, NRZ, carrying UART characters (8N1,
//! LSB first). A frame starts with a preamble of `00 55` pairs (often
//! written `00 AA`, the same bits read MSB first), then four
//! `24` sync bytes and `42`. The 8 data bits of every character, in the
//! order sent, are then grouped in blocks of 64 bits that are sent
//! transposed (an 8x8 bit interleaver). Each 8 bits is one codeword of an
//! extended Hamming [8,4] code (single errors corrected, double detected)
//! carrying one nibble; two nibbles (high first) make a byte. The standard
//! frame is 108 bytes.
//!
//! | offset | field |
//! |---|---|
//! | 0x00 | serial number, u32 |
//! | 0x04 | GPS time of day, i32 `hhmmssmmm` (UTC) |
//! | 0x08 / 0x0C | latitude / longitude, i32 `dddmm.mmmm` x 10^4 |
//! | 0x10 | altitude above mean sea level, i32 decimeters |
//! | 0x14 | pressure sensor temperature, i32 1/100 °C (0: no sensor) |
//! | 0x18 | pressure, i32 1/100 hPa (0: no pressure sensor) |
//! | 0x1C | air temperature, f32 °C |
//! | 0x20 | humidity as measured, f32 % |
//! | 0x24 | humidity sensor temperature, f32 °C |
//! | 0x29 | satellites used in the fix, u8 |
//! | 0x2A | status, u16 |
//! | 0x34 | CRC-32 over 0x00..0x34 (continuous frames) |
//! | 0x64, 0x6A | CRC-32 over the frame (standard frames, `40 00` at 0x68) |
//!
//! Everything is big-endian. A float of `0x4E6E6B28` (1e9) means "no
//! sensor". The optional pressure sensor (an MS5607) and the
//! housekeeping block below follow the iMet-54 notes of ra-firmware
//! (einergehtnochrein, BSD-3, `src/imet/imet54.c`, from firmware analysis).
//!
//! Every frame also carries one 8-byte fragment of an 88-byte housekeeping
//! block, with its index (0 to 10); the block repeats every 11 frames.
//! Read in the CRC's byte order (each 32-bit word reversed, see
//! [`word_swapped`]), the index is at 0x5D and the fragment at 0x5E in a
//! standard frame (0x2B and 0x2C in a continuous one). The block,
//! little-endian:
//!
//! | offset | field |
//! |---|---|
//! | 14 | CPU temperature, i16 1/100 °C |
//! | 16 | battery voltage, u16 1/100 V |
//! | 18 | inner temperature (sensor boom, LM75A), i16 1/100 °C |
//! | 20 | 32 satellites, 2 bytes each: PRN (NMEA numbering), then bit 7 = used in the fix, bits 0-5 = C/N0 dB-Hz |
//! | 86 | satellites listed (visible), u8 |
//!
//! ra-firmware's notes put the used flag and a GNSS system field elsewhere
//! in the satellite entries; on the auto_rx sample (55064062) bit 7 of the
//! second byte is set on as many satellites as the main block counts as
//! used (8 of 17 to 19, when that count did not change during the 11 s
//! cycle), and the PRNs are NMEA numbers (GPS 1-32, SBAS 40, GLONASS
//! 66-83), so xng reads them that way. The satellite list is reported only
//! from a cycle received whole ([`Housekeeping`]). Both frame checks are CRC-32 (polynomial 0x04C11DB7, MSB
//! first) over the frame with the bytes of each 32-bit word reversed; see
//! [`crc_ok`]. Humidity is reported at the humidity sensor's
//! temperature; it is scaled to air temperature by the ratio of the
//! saturation vapor pressures (Hyland and Wexler).
//!
//! The iMet-50 sends the same frame with every PTU field empty, a zero
//! status and zero bytes 0x2C..0x52.

use crate::fsk::{bits_from_str, hamming_to_pattern};
use crate::imet::nearest_day;
use crate::report::{GpsFix, SondeReport};
use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};
use serde_json::json;

/// Symbols per second (the sondes run slightly slow of 4800).
pub const BAUD: f64 = 4798.0;
/// The last `00 55` pair and the first two sync bytes, as UART bits.
pub const RAW_HEADER: &str = "0000000001010101010100010010010001001001";
const HEADER_TOL: u32 = 3;
/// UART characters after the header that hold the frame: the two other
/// sync bytes, `42`, 27 interleaver blocks of 8 characters, and slack.
const FRAME_CHARS: usize = 220;
/// Data bits to skip after the header (`24 24 42`).
const SKIP_BITS: usize = 24;
/// Interleaver blocks in a standard frame.
const BLOCKS: usize = 27;
pub const FRAME_BYTES: usize = BLOCKS * 4;
const CRC_POS: usize = 0x34;
const NO_SENSOR: u32 = 0x4E6E6B28;

/// Parity-check matrix rows; the syndrome is row 0 in bit 0.
const H: [u8; 4] = [0b0101_0101, 0b0110_0110, 0b0111_1000, 0b1111_1111];

/// Correct one codeword (bit j = j-th bit sent). Returns the nibble and
/// whether a bit was flipped, or None when two or more bits are wrong.
fn hamming_decode(mut c: u8) -> Option<(u8, bool)> {
    let syn = H.iter().enumerate().fold(0u8, |s, (i, row)| {
        s | ((((row & c).count_ones() & 1) as u8) << i)
    });
    let fixed = syn != 0;
    if fixed {
        // Single errors leave the overall parity (bit 3) set; the other bits
        // then name the column.
        if syn & 0x8 == 0 {
            return None;
        }
        let j = (0..8).find(|&j| column(j) == syn)?;
        c ^= 1 << j;
    }
    // Data bits sit at codeword positions 2, 4, 5 and 6.
    let nib =
        ((c >> 2) & 1) | (((c >> 4) & 1) << 1) | (((c >> 5) & 1) << 2) | (((c >> 6) & 1) << 3);
    Some((nib, fixed))
}

/// Syndrome of a single error in bit `j`.
fn column(j: usize) -> u8 {
    H.iter()
        .enumerate()
        .fold(0u8, |s, (i, row)| s | (((row >> j) & 1) << i))
}

const CRC_POLY: u32 = 0x04C1_1DB7;

/// CRC-32 register, MSB first, initial value 0, no final XOR.
fn crc32_raw(bytes: &[u8]) -> u32 {
    let mut r = 0u32;
    for &b in bytes {
        r ^= (b as u32) << 24;
        for _ in 0..8 {
            r = if r & 0x8000_0000 != 0 {
                (r << 1) ^ CRC_POLY
            } else {
                r << 1
            };
        }
    }
    r
}

/// Divide by x modulo the CRC polynomial (the inverse of one register
/// step with a zero input bit).
fn div_x(v: u32) -> u32 {
    if v & 1 != 0 {
        ((v ^ CRC_POLY) >> 1) | 0x8000_0000
    } else {
        v >> 1
    }
}

/// The frame with the bytes of each 32-bit word reversed, the order in
/// which the CRCs read it.
fn word_swapped(bytes: &[u8]) -> Vec<u8> {
    bytes
        .chunks(4)
        .flat_map(|w| w.iter().rev().copied())
        .collect()
}

/// Standard 108-byte frames: a CRC-32 over the word-swapped frame with the
/// check bytes (100, 101, 106, 107) zeroed, taken 48 bits back (the check
/// sits 48 bits before the end of the frame). Its top 20 bits, XOR the
/// check value read from bytes 106, 107, 100, 101, are always 0x1DAD5; the
/// low 12 bits are not checked.
fn crc_ok_standard(frame: &[u8]) -> bool {
    if frame.len() < FRAME_BYTES || frame[104..106] != [0x40, 0x00] {
        return false;
    }
    let mut f = frame[..FRAME_BYTES].to_vec();
    for i in [100, 101, 106, 107] {
        f[i] = 0;
    }
    let mut r = crc32_raw(&word_swapped(&f));
    for _ in 0..48 {
        r = div_x(r);
    }
    let check = u32::from_be_bytes([frame[106], frame[107], frame[100], frame[101]]);
    (r ^ check) >> 12 == 0x1DAD5
}

/// Continuous frames: CRC-32 with a final XOR of 0x63D60875 over the
/// word-swapped first 52 bytes, sent big-endian at 0x34.
fn crc_ok_continuous(frame: &[u8]) -> bool {
    frame.len() >= CRC_POS + 4
        && crc32_raw(&word_swapped(&frame[..CRC_POS])) ^ 0x63D6_0875 == be32(&frame[CRC_POS..])
}

/// True when either form of the frame check holds.
pub fn crc_ok(frame: &[u8]) -> bool {
    crc_ok_standard(frame) || crc_ok_continuous(frame)
}

/// Fragments in the housekeeping block.
pub const HOUSEKEEPING_FRAGMENTS: usize = 11;

/// The housekeeping fragment a checked frame carries: its index (0 to 10)
/// and 8 bytes, in the block's byte order.
pub fn housekeeping_fragment(frame: &[u8]) -> Option<(usize, [u8; 8])> {
    let (index_at, at) = if crc_ok_standard(frame) {
        (0x5D, 0x5E)
    } else if crc_ok_continuous(frame) {
        (0x2B, 0x2C)
    } else {
        return None;
    };
    let w = word_swapped(&frame[..FRAME_BYTES.min(frame.len())]);
    let index = *w.get(index_at)? as usize;
    let bytes: [u8; 8] = w.get(at..at + 8)?.try_into().ok()?;
    (index < HOUSEKEEPING_FRAGMENTS).then_some((index, bytes))
}

/// One satellite of the housekeeping block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Satellite {
    /// NMEA satellite number.
    pub prn: u8,
    /// Carrier to noise density, dB-Hz (0: not received).
    pub cn0_db: u8,
    /// Used in the position fix.
    pub used: bool,
}

impl Satellite {
    /// GNSS by NMEA number.
    pub fn system(&self) -> Option<&'static str> {
        match self.prn {
            1..=32 => Some("GPS"),
            33..=64 => Some("SBAS"),
            65..=96 => Some("GLONASS"),
            _ => None,
        }
    }
}

/// How long a housekeeping fragment's values stay in reports after the
/// fragment was last heard (a cycle is 11 s).
pub const HOUSEKEEPING_MAX_AGE_S: f64 = 30.0;
/// How long the satellite list of the last whole cycle stays in reports.
pub const SATELLITES_MAX_AGE_S: f64 = 60.0;

/// Block bytes holding the satellite list and its count (fragments 2-10).
const SAT_TABLE: std::ops::Range<usize> = 20..88;

/// The housekeeping block of one sonde, built up a fragment at a time.
/// Battery and temperatures come from the latest copy of their fragment,
/// for [`HOUSEKEEPING_MAX_AGE_S`]; the satellite list only from a cycle
/// whose fragments 2 to 10 all came, so it never mixes two cycles. Times
/// are seconds on the caller's clock.
#[derive(Debug, Clone, Default)]
pub struct Housekeeping {
    fragments: [Option<([u8; 8], f64)>; HOUSEKEEPING_FRAGMENTS],
    /// Fragments of the cycle being received (the index rises through it).
    cycle: [Option<[u8; 8]>; HOUSEKEEPING_FRAGMENTS],
    /// Index of the last fragment and when it came.
    last: Option<(usize, f64)>,
    /// Satellite list bytes ([`SAT_TABLE`]) of the last whole cycle, and when.
    table: Option<(Vec<u8>, f64)>,
    now: f64,
}

impl Housekeeping {
    /// Add fragment `index`, heard at `now_s`.
    pub fn add(&mut self, index: usize, bytes: [u8; 8], now_s: f64) {
        if index >= HOUSEKEEPING_FRAGMENTS {
            return;
        }
        self.tick(now_s);
        self.fragments[index] = Some((bytes, now_s));
        // One fragment a second: a new cycle when the index does not rise,
        // or when more time passed than the step from the last index takes
        // (a whole cycle or more was missed).
        if self
            .last
            .is_some_and(|(l, t)| index <= l || now_s - t > (index - l) as f64 + 5.5)
        {
            self.cycle = Default::default();
        }
        self.last = Some((index, now_s));
        self.cycle[index] = Some(bytes);
        let first = SAT_TABLE.start / 8;
        let last = (SAT_TABLE.end - 1) / 8;
        if index == last && self.cycle[first..=last].iter().all(Option::is_some) {
            let table = SAT_TABLE
                .map(|i| self.cycle[i / 8].map_or(0, |f| f[i % 8]))
                .collect();
            self.table = Some((table, now_s));
        }
    }

    /// Move the clock on (a frame without a fragment).
    pub fn tick(&mut self, now_s: f64) {
        self.now = self.now.max(now_s);
    }

    /// Block bytes `at..at + n`, once every fragment holding them is in and
    /// recent.
    fn bytes(&self, at: usize, n: usize) -> Option<Vec<u8>> {
        (at..at + n)
            .map(|i| {
                let (f, t) = self.fragments.get(i / 8)?.as_ref()?;
                (self.now - t <= HOUSEKEEPING_MAX_AGE_S).then_some(f[i % 8])
            })
            .collect()
    }

    fn i16_at(&self, at: usize) -> Option<i16> {
        self.bytes(at, 2).map(|b| i16::from_le_bytes([b[0], b[1]]))
    }

    /// CPU temperature, °C.
    pub fn cpu_temp_c(&self) -> Option<f64> {
        Some(self.i16_at(14)? as f64 / 100.0).filter(|t| (-100.0..100.0).contains(t))
    }

    /// Battery voltage.
    pub fn battery_v(&self) -> Option<f64> {
        let b = self.bytes(16, 2)?;
        Some(u16::from_le_bytes([b[0], b[1]]) as f64 / 100.0).filter(|v| (0.5..20.0).contains(v))
    }

    /// Inner temperature (sensor boom, inside the housing), °C.
    pub fn inner_temp_c(&self) -> Option<f64> {
        Some(self.i16_at(18)? as f64 / 100.0).filter(|t| (-100.0..100.0).contains(t))
    }

    /// The satellites the receiver listed in the last cycle whose
    /// fragments 2 to 10 all came.
    pub fn satellites(&self) -> Option<Vec<Satellite>> {
        let (table, t) = self.table.as_ref()?;
        if self.now - t > SATELLITES_MAX_AGE_S {
            return None;
        }
        let listed = table[86 - SAT_TABLE.start] as usize;
        Some(
            table[..64]
                .chunks_exact(2)
                .take(listed.min(32))
                .filter(|e| e[0] != 0)
                .map(|e| Satellite {
                    prn: e[0],
                    cn0_db: e[1] & 0x3F,
                    used: e[1] & 0x80 != 0,
                })
                .collect(),
        )
    }

    /// Add what the block holds so far to a report.
    pub fn apply(&self, r: &mut SondeReport) {
        if let Some(v) = self.battery_v() {
            r.battery_v = Some(round(v, 2));
        }
        let mut add = |k: &str, v: serde_json::Value| {
            if let Some(serde_json::Value::Object(m)) = &mut r.extra {
                m.insert(k.into(), v);
            }
        };
        if let Some(t) = self.cpu_temp_c() {
            add("cpu_temp_c", json!(round(t, 2)));
        }
        if let Some(t) = self.inner_temp_c() {
            add("inner_temp_c", json!(round(t, 2)));
        }
        if let Some(sats) = self.satellites() {
            add("sats_visible", json!(sats.len()));
            add(
                "satellites",
                json!(sats
                    .iter()
                    .map(|s| json!({
                        "prn": s.prn,
                        "system": s.system(),
                        "cn0_db": s.cn0_db,
                        "used": s.used,
                    }))
                    .collect::<Vec<_>>()),
            );
        }
    }
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Frame bytes from the hard bits after the header (UART framing included).
/// Returns the bytes and the corrected-codeword count.
pub fn frame_from_bits(raw: &[u8]) -> Option<(Vec<u8>, u32)> {
    let soft: Vec<f32> = raw
        .iter()
        .map(|&b| if b == 1 { 1.0 } else { -1.0 })
        .collect();
    frame_from_soft(&soft)
}

/// Every codeword as sent (bit j = j-th bit), indexed by its nibble.
fn codebook() -> [u8; 16] {
    let mut book = [0u8; 16];
    for c in 0..=255u8 {
        if let Some((n, false)) = hamming_decode(c) {
            book[n as usize] = c;
        }
    }
    book
}

/// Frame bytes from soft bits after the header (positive = 1, magnitude =
/// confidence, UART framing included). Each codeword is decoded to the
/// nearest of the 16 (soft maximum likelihood), which also corrects the
/// double errors hard decoding cannot; the frame's CRC-32 catches a wrong
/// choice. Returns the bytes and the codewords that differ from the hard
/// decisions.
pub fn frame_from_soft(raw: &[f32]) -> Option<(Vec<u8>, u32)> {
    let data: Vec<f32> = raw
        .iter()
        .enumerate()
        .filter(|(n, _)| (1..=8).contains(&(n % 10)))
        .map(|(_, &b)| b)
        .collect();
    let data = data.get(SKIP_BITS..SKIP_BITS + BLOCKS * 64)?;
    let book = codebook();
    let mut nibbles = Vec::with_capacity(BLOCKS * 8);
    let mut fixed = 0;
    for block in data.chunks_exact(64) {
        for i in 0..8 {
            // Codeword i is column i of the 8x8 block.
            let soft: [f32; 8] = std::array::from_fn(|j| block[8 * j + i]);
            let hard = (0..8).fold(0u8, |c, j| c | (((soft[j] >= 0.0) as u8) << j));
            let (n, c) = crate::softfec::nearest(&soft, &book);
            fixed += (c != hard) as u32;
            nibbles.push(n as u8);
        }
    }
    let bytes = nibbles
        .chunks_exact(2)
        .map(|p| (p[0] << 4) | p[1])
        .collect();
    Some((bytes, fixed))
}

fn sensor(frame: &[u8], at: usize) -> Option<f64> {
    let v = be32(&frame[at..]);
    let f = f32::from_bits(v) as f64;
    (v != NO_SENSOR && f.is_finite()).then_some(f)
}

/// Saturation vapor pressure over water in Pa (Hyland and Wexler 1983).
fn sat_vapor_pa(t_c: f64) -> f64 {
    let t = t_c + 273.15;
    (-5800.2206 / t + 1.3914993 + 6.5459673 * t.ln() - 4.8640239e-2 * t + 4.1764768e-5 * t * t
        - 1.4452093e-8 * t * t * t)
        .exp()
}

/// `dddmm.mmmm` x 10^4 to degrees.
fn ddmm(v: i32) -> f64 {
    let x = v as f64 / 1e6;
    let deg = x.trunc();
    deg + (x - deg) * 100.0 / 60.0
}

fn round(v: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (v * p).round() / p
}

/// Decode a CRC-checked frame.
pub fn decode(frame: &[u8], date: Option<NaiveDate>, fec_corrected: u32) -> Option<SondeReport> {
    if !crc_ok(frame) {
        return None;
    }
    let serial = be32(frame);
    let ms = be32(&frame[4..]) as i32;
    if !(0..=235_959_999).contains(&ms) {
        return None;
    }
    let (h, m, s) = (ms / 10_000_000, ms / 100_000 % 100, ms % 100_000);
    let tod =
        NaiveTime::from_hms_milli_opt(h as u32, m as u32, (s / 1000) as u32, (s % 1000) as u32)?;
    let lat = ddmm(be32(&frame[8..]) as i32);
    let lon = ddmm(be32(&frame[12..]) as i32);
    let alt = be32(&frame[16..]) as i32 as f64 / 10.0;
    let gps_ok = (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
        && (-400.0..=60_000.0).contains(&alt)
        && (lat != 0.0 || lon != 0.0);

    let plausible = |t: &f64| (-120.0..80.0).contains(t);
    let temp = sensor(frame, 0x1C).filter(plausible);
    let raw_rh = sensor(frame, 0x20).map(|r| r.clamp(0.0, 100.0));
    // A reading pinned at 0 or 100 % is the sensor saturating (it reads 100 %
    // while it is heated on the ground): no humidity from it.
    let rh_in_range = sensor(frame, 0x20).filter(|r| *r > 0.0 && *r < 100.0);
    let rh_temp = sensor(frame, 0x24).filter(plausible);
    let humidity = match (temp, rh_in_range, rh_temp) {
        (Some(t), Some(rh), Some(trh)) => {
            Some((rh * sat_vapor_pa(trh) / sat_vapor_pa(t)).clamp(0.0, 100.0))
        }
        _ => None,
    };
    let status = u16::from_be_bytes([frame[0x2A], frame[0x2B]]);
    // Optional MS5607: zero when it is not fitted.
    let pressure = (be32(&frame[0x18..]) as i32 as f64 / 100.0).max(0.0);
    let pressure = (pressure > 0.0 && pressure < 1100.0).then_some(pressure);
    let p_sensor_temp = pressure
        .map(|_| be32(&frame[0x14..]) as i32 as f64 / 100.0)
        .filter(plausible);
    let sats_used = frame[0x29] as u32;
    let empty_ptu = [0x1C, 0x20, 0x24]
        .iter()
        .all(|&o| be32(&frame[o..]) == NO_SENSOR);
    // Short (56-byte) frames lack these bytes and count as iMet-54.
    let imet50 = empty_ptu
        && status & 0x0F0F == 0
        && frame
            .get(0x2C..0x52)
            .is_some_and(|b| b.iter().all(|&b| b == 0));

    let when = match date {
        Some(d) => Utc.from_utc_datetime(&d.and_time(tod)),
        None => nearest_day(tod, Utc::now()),
    };
    Some(SondeReport {
        kind: "imet54",
        serial: Some(serial.to_string()),
        subtype: Some(if imet50 { "iMet-50" } else { "iMet-54" }.into()),
        gps_pos: gps_ok.then(|| GpsFix {
            lat: round(lat, 6),
            lon: round(lon, 6),
            alt_m: alt,
            alt_ref: Some("msl"),
            num_sv: (sats_used > 0 && sats_used < 64).then_some(sats_used),
            ..Default::default()
        }),
        datetime: Some(when),
        temp_c: temp.map(|t| round(t, 2)),
        humidity_pct: humidity.map(|r| round(r, 1)),
        pressure_hpa: pressure.map(|p| round(p, 2)),
        extra: Some(json!({
            "status": status,
            "raw_humidity_pct": raw_rh.map(|r| round(r, 1)),
            "humidity_sensor_temp_c": rh_temp.map(|t| round(t, 2)),
            "pressure_sensor_temp_c": p_sensor_temp.map(|t| round(t, 2)),
        })),
        crc_ok: true,
        fec_corrected,
        raw: frame.to_vec(),
        ..Default::default()
    })
}

/// Streaming iMet-54 decoder on soft NRZ symbols.
pub struct Imet54Decoder {
    header: Vec<u8>,
    window: Vec<f32>,
    /// Symbols after a header, with the header's polarity.
    captures: Vec<(Vec<f32>, bool)>,
    seen: u64,
    hold_until: u64,
    last: Vec<u8>,
    /// Date used to complete the GPS time of day (normally today).
    pub date: Option<NaiveDate>,
    /// Every CRC-checked frame, when set (fixture dumps).
    pub tap: Option<Vec<Vec<u8>>>,
    /// Housekeeping blocks of the sondes heard last, most recent last.
    housekeeping: Vec<(String, Housekeeping)>,
}

impl Default for Imet54Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Imet54Decoder {
    pub fn new() -> Self {
        Self {
            header: bits_from_str(RAW_HEADER),
            window: Vec::new(),
            captures: Vec::new(),
            seen: 0,
            hold_until: 0,
            last: Vec::new(),
            date: None,
            tap: None,
            housekeeping: Vec::new(),
        }
    }

    /// The housekeeping block of `serial`, made the most recent.
    fn housekeeping(&mut self, serial: &str) -> &mut Housekeeping {
        const SONDES: usize = 4;
        match self.housekeeping.iter().position(|(s, _)| s == serial) {
            Some(i) => {
                let e = self.housekeeping.remove(i);
                self.housekeeping.push(e);
            }
            None => {
                if self.housekeeping.len() == SONDES {
                    self.housekeeping.remove(0);
                }
                self.housekeeping
                    .push((serial.to_string(), Housekeeping::default()));
            }
        }
        &mut self.housekeeping.last_mut().unwrap().1
    }

    /// Feed soft symbols (positive = high tone); returns a report per
    /// CRC-checked frame.
    pub fn process(&mut self, soft: &[f32]) -> Vec<SondeReport> {
        let mut out = Vec::new();
        let hl = self.header.len();
        for &s in soft {
            self.seen += 1;
            let mut done = Vec::new();
            self.captures.retain_mut(|(buf, inv)| {
                buf.push(s);
                if buf.len() == FRAME_CHARS * 10 {
                    done.push((std::mem::take(buf), *inv));
                    false
                } else {
                    true
                }
            });
            for (buf, inv) in done {
                let soft: Vec<f32> = buf.iter().map(|&x| if inv { -x } else { x }).collect();
                let Some((frame, fixed)) = frame_from_soft(&soft) else {
                    continue;
                };
                if frame == self.last || !crc_ok(&frame) {
                    continue;
                }
                self.last = frame.clone();
                if let Some(tap) = &mut self.tap {
                    tap.push(frame.clone());
                }
                let Some(mut r) = decode(&frame, self.date, fixed) else {
                    continue;
                };
                if let Some(serial) = r.serial.clone() {
                    let now = self.seen as f64 / BAUD;
                    let hk = self.housekeeping(&serial);
                    match housekeeping_fragment(&frame) {
                        Some((i, bytes)) => hk.add(i, bytes, now),
                        None => hk.tick(now),
                    }
                    hk.apply(&mut r);
                }
                out.push(r);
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
                self.captures
                    .push((Vec::with_capacity(FRAME_CHARS * 10), di < d));
                self.hold_until = self.seen + 4;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Codeword of a nibble (bit j = j-th bit sent).
    fn encode(n: u8) -> u8 {
        (0..=255u8)
            .find(|&c| hamming_decode(c) == Some((n, false)))
            .unwrap()
    }

    #[test]
    fn hamming_corrects_single_and_rejects_double_errors() {
        let mut codewords: Vec<u8> = (0..16).map(encode).collect();
        codewords.sort();
        codewords.dedup();
        assert_eq!(codewords.len(), 16);
        for n in 0..16 {
            let c = encode(n);
            for j in 0..8 {
                assert_eq!(hamming_decode(c ^ (1 << j)), Some((n, true)));
                for k in j + 1..8 {
                    assert_eq!(hamming_decode(c ^ (1 << j) ^ (1 << k)), None);
                }
            }
        }
    }

    /// UART bits for a frame: sync tail, interleaved codewords, padding.
    fn on_air(frame: &[u8]) -> Vec<u8> {
        let mut data: Vec<u8> = Vec::new();
        for b in [0x24u8, 0x24, 0x42] {
            data.extend((0..8).map(|j| (b >> j) & 1));
        }
        let cws: Vec<u8> = frame
            .iter()
            .flat_map(|b| [encode(b >> 4), encode(b & 0xF)])
            .collect();
        for block in cws.chunks_exact(8) {
            let mut bits = [0u8; 64];
            for (i, c) in block.iter().enumerate() {
                for j in 0..8 {
                    bits[8 * j + i] = (c >> j) & 1;
                }
            }
            data.extend(bits);
        }
        data.resize(FRAME_CHARS * 8, 0);
        data.chunks_exact(8)
            .flat_map(|c| std::iter::once(0).chain(c.iter().copied()).chain([1]))
            .collect()
    }

    fn fixture() -> Vec<u8> {
        let l = include_str!("../../tests/data/imet54_frames.txt")
            .lines()
            .next()
            .unwrap();
        (0..l.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&l[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn frames_survive_one_bad_bit_per_codeword() {
        let f = fixture();
        let mut bits = on_air(&f);
        assert_eq!(frame_from_bits(&bits), Some((f.clone(), 0)));
        // Flip the first data bit of every 10th character (UART bit 1).
        let mut flipped = 0;
        for ch in (3..3 + BLOCKS * 8).step_by(10) {
            bits[10 * ch + 1] ^= 1;
            flipped += 1;
        }
        assert_eq!(frame_from_bits(&bits), Some((f, flipped)));
    }

    #[test]
    fn ddmm_converts_degrees_and_minutes() {
        // 25°54.7788' S
        assert!((ddmm(-25_547_788) - -25.912980).abs() < 1e-6);
        assert!((ddmm(28_125_556) - 28.209260).abs() < 1e-6);
    }

    #[test]
    fn humidity_at_equal_temperatures_is_unchanged() {
        let r = sat_vapor_pa(20.0) / sat_vapor_pa(20.0);
        assert!((r - 1.0).abs() < 1e-12);
        // About 2339 Pa at 20 °C.
        assert!((sat_vapor_pa(20.0) - 2339.0).abs() < 5.0);
    }
}
