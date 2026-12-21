//! Graw DFM-06 / DFM-09 / DFM-17 (and PS-15) radiosondes.
//!
//! Air interface: 2-FSK at 2500 symbols/s, Manchester coded (1250 bit/s).
//! A 280-bit frame starts with the header `0x45CF`; see [`frame`] for the
//! block layout and FEC. Each frame carries one configuration block (CFG:
//! a channel nibble plus 24 bits: sensor measurements, the serial number in
//! two halves, battery voltage) and two data blocks (DAT: 48 bits plus a
//! packet id 0..8). A position needs packets 0-4 and the date in packet 8,
//! so a full report builds up over several frames; [`DfmDecoder`] keeps that
//! state and emits a [`SondeReport`] when packet 8 completes a set.
//!
//! Protocol facts come from the public format notes in rs1729/RS
//! (`dfm/dfm06.txt`), checked against recordings; see PROVENANCE.md.

pub mod frame;

use crate::fsk::{bits_from_str, hamming_to_pattern};
use crate::report::{GpsFix, SondeReport};
use chrono::{Duration, TimeZone, Utc};
use frame::{Block, RawFrame, FRAME_BITS, HEADER};
use serde_json::json;

/// Symbol rate (Manchester half-bits per second).
pub const BAUD: f64 = 2500.0;
/// Header as transmitted, one entry per Manchester half-bit
/// (`0x45CF`, with 1 sent as `01` and 0 as `10`).
pub const RAW_HEADER: &str = "10011010100110010101101001010101";

/// Mismatched header half-bits still accepted.
const HEADER_TOL: u32 = 3;
/// A packet older than this many frames is stale for the current report.
const MAX_AGE_FRAMES: f64 = 6.0;
/// Codewords corrected in a data block above which it is not trusted.
const MAX_CORRECTED: u32 = 4;

/// One DAT packet as received.
#[derive(Debug, Clone)]
struct Packet {
    block: Block,
    frame: u64,
}

/// Serial number assembly from the CFG blocks.
#[derive(Debug, Default, Clone)]
struct SerialState {
    /// Channel whose CFG block is all zeros after its first byte.
    nul_ch: u8,
    /// Highest channel seen carrying a `xC` serial block.
    max_ch: u8,
    /// Last DFM-06 serial candidate (six BCD nibbles).
    sn6: u32,
    sn_ch: u8,
    halves: [Option<u16>; 2],
    last_sn: u32,
    /// Confirmed serial (decimal or DFM-06 hex digits) and channel.
    serial: Option<(String, u8)>,
}

/// Streaming DFM decoder for one channel (feed it soft symbols).
pub struct DfmDecoder {
    header: Vec<u8>,
    window: Vec<f32>,
    /// Open captures: polarity, symbols, symbol index of the header end.
    captures: Vec<(bool, Vec<f32>, u64)>,
    /// When set, every demodulated frame's bits are kept here.
    pub tap: Option<Vec<Vec<u8>>>,
    hold_until: u64,
    symbols_seen: u64,
    frames: u64,
    packets: [Option<Packet>; 9],
    meas: [Option<u32>; 9],
    inverted: bool,
    serial: SerialState,
    battery_v: Option<f64>,
    prev_cnt_diff: Option<u8>,
    /// Frames follow each other without a gap: after a good frame the next
    /// header ends exactly one frame later (polarity, symbol index), and
    /// that frame is read even when noise hides its header.
    next_header: Option<(bool, u64)>,
    /// Frames read on that prediction since the last good one.
    coasted: u32,
    /// Set by `handle_frame` when a data block passed.
    frame_good: bool,
    /// Last reported fix (time s, lat, lon, alt m), and a fix that did not
    /// fit it, waiting for a second one to confirm a real jump.
    last_fix: Option<Fix>,
    jump: Option<Fix>,
}

/// A reported position: time (s), lat, lon, alt (m), velocity east and
/// north (m/s), climb (m/s).
#[derive(Debug, Clone, Copy)]
struct Fix {
    t: f64,
    lat: f64,
    lon: f64,
    alt: f64,
    ve: f64,
    vn: f64,
    vu: f64,
}

impl Fix {
    /// Whether `f` is where this fix's velocity says it would be.
    fn fits(&self, f: &Fix) -> bool {
        let dt = f.t - self.t;
        if !(0.0..=60.0).contains(&dt) {
            return false;
        }
        let m_per_deg = 111_195.0;
        let e = (f.lon - self.lon) * m_per_deg * self.lat.to_radians().cos() - self.ve * dt;
        let n = (f.lat - self.lat) * m_per_deg - self.vn * dt;
        let u = f.alt - self.alt - self.vu * dt;
        (e * e + n * n).sqrt() <= 100.0 + 25.0 * dt && u.abs() <= 100.0 + 15.0 * dt
    }
}

/// Frames read on the frame clock alone after the last good one.
const COAST_FRAMES: u32 = 8;

impl Default for DfmDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl DfmDecoder {
    pub fn new() -> Self {
        Self {
            header: bits_from_str(RAW_HEADER),
            window: Vec::new(),
            captures: Vec::new(),
            tap: None,
            hold_until: 0,
            symbols_seen: 0,
            frames: 0,
            packets: Default::default(),
            meas: [None; 9],
            inverted: false,
            serial: SerialState::default(),
            battery_v: None,
            prev_cnt_diff: None,
            next_header: None,
            coasted: 0,
            frame_good: false,
            last_fix: None,
            jump: None,
        }
    }

    /// Feed soft symbols at [`BAUD`]; returns completed reports.
    pub fn process(&mut self, soft: &[f32]) -> Vec<SondeReport> {
        let mut out = Vec::new();
        let hl = self.header.len();
        let body = 2 * (FRAME_BITS - HEADER.len());
        for &s in soft {
            self.symbols_seen += 1;
            // Captures in flight (a header can be found again inside a
            // frame body when timing slips, so several may be open).
            let mut done = Vec::new();
            self.captures.retain_mut(|(inv, buf, at)| {
                buf.push(s);
                if buf.len() == body {
                    done.push((*inv, std::mem::take(buf), *at));
                    false
                } else {
                    true
                }
            });
            for (inv, buf, at) in done {
                self.frame_good = false;
                if let Some(r) = self.frame_from_symbols(&buf, inv) {
                    out.push(r);
                }
                let frame_syms = 2 * FRAME_BITS as u64;
                if self.frame_good {
                    self.coasted = 0;
                    self.next_header = Some((inv, at + frame_syms));
                } else if self.next_header.is_some_and(|(_, n)| n == at) {
                    // A predicted frame that failed: keep the clock for a
                    // few more frames.
                    self.coasted += 1;
                    self.next_header =
                        (self.coasted < COAST_FRAMES).then_some((inv, at + frame_syms));
                }
            }
            // Read the predicted frame unless a header was found near it.
            if let Some((inv, n)) = self.next_header {
                if self.symbols_seen == n && !self.captures.iter().any(|c| c.2.abs_diff(n) <= 4) {
                    self.captures.push((inv, Vec::with_capacity(body), n));
                }
            }
            if self.window.len() == hl {
                self.window.remove(0);
            }
            self.window.push(s);
            if self.window.len() < hl || self.symbols_seen < self.hold_until {
                continue;
            }
            let d = hamming_to_pattern(&self.window, &self.header, false);
            let di = hamming_to_pattern(&self.window, &self.header, true);
            if (d <= HEADER_TOL || di <= HEADER_TOL)
                && !self
                    .captures
                    .iter()
                    .any(|c| c.2.abs_diff(self.symbols_seen) <= 4)
            {
                self.captures
                    .push((di < d, Vec::with_capacity(body), self.symbols_seen));
                // Do not re-trigger on the same header.
                self.hold_until = self.symbols_seen + 8;
            }
        }
        out
    }

    fn frame_from_symbols(&mut self, sym: &[f32], inverted: bool) -> Option<SondeReport> {
        let mut soft: Vec<f32> = HEADER
            .iter()
            .map(|&b| if b == 1 { 1.0 } else { -1.0 })
            .collect();
        for pair in sym.chunks_exact(2) {
            let v = pair[1] - pair[0];
            soft.push(if inverted { -v } else { v });
        }
        if let Some(tap) = &mut self.tap {
            tap.push(soft.iter().map(|&v| (v > 0.0) as u8).collect());
        }
        let index = self.symbols_seen / (2 * FRAME_BITS as u64);
        let raw = frame::decode_soft(&soft)?;
        self.frames = index;
        self.handle_with_polarity(&raw, inverted)
    }

    /// Decode one 280-bit frame (header included). `index` is the frame's
    /// position in time (frame periods since start), used to age packets.
    pub fn feed_frame_bits(&mut self, bits: &[u8], index: u64) -> Option<SondeReport> {
        let raw = frame::decode_bits(bits)?;
        self.frames = index;
        self.handle_frame(&raw)
    }

    /// Process one deinterleaved, FEC-corrected frame.
    pub fn handle_frame(&mut self, raw: &RawFrame) -> Option<SondeReport> {
        self.handle_with_polarity(raw, false)
    }

    fn handle_with_polarity(&mut self, raw: &RawFrame, inverted: bool) -> Option<SondeReport> {
        // A random bit pattern passes one 7-codeword block's Hamming check
        // about 2% of the time, but a 13-codeword data block with at most
        // MAX_CORRECTED corrections almost never. Each data block counts on
        // its own (one bad block must not cost the other, and a report
        // needs about five frames in a row); the configuration block only
        // alongside a good data block.
        let dat_ok = |b: &Block| b.ok() && b.corrected <= MAX_CORRECTED;
        if !(dat_ok(&raw.dat1) || dat_ok(&raw.dat2)) {
            return None;
        }
        self.frame_good = true;
        self.inverted = inverted;
        if raw.conf.ok() {
            self.handle_conf(&raw.conf);
        }
        let mut report = None;
        for dat in [&raw.dat1, &raw.dat2] {
            if !dat_ok(dat) {
                continue;
            }
            let id = dat.val(48, 4) as usize;
            if id > 8 {
                continue;
            }
            self.packets[id] = Some(Packet {
                block: dat.clone(),
                frame: self.frames,
            });
            if id == 8 {
                report = self.build_report();
            }
        }
        report
    }

    fn handle_conf(&mut self, conf: &Block) {
        let id = conf.val(0, 4) as u8;
        let first = conf.val(0, 8) as u8;
        let s = &mut self.serial;
        if id > 4 && conf.val(8, 20) == 0 {
            s.nul_ch = first;
        }
        if id <= 8 {
            self.meas[id as usize] = Some(conf.val(4, 24));
        }
        if id > 5 && id > s.max_ch && (first & 0xF) == 0xC {
            s.max_ch = id;
        }
        // The serial rides on the channel after the empty one, or the
        // highest serial channel.
        if id > 5 && (id == (s.nul_ch >> 4) + 1 || id == s.max_ch) {
            if s.nul_ch & 0x58 == 0x58 {
                // DFM-06: the serial is six decimal digits sent as nibbles.
                let sn6 = conf.val(4, 24);
                if sn6 != 0 && sn6 == s.sn6 {
                    s.serial = Some((format!("{sn6:X}"), id));
                }
                s.sn6 = sn6;
            } else if first & 0xF == 0xC || first & 0xF == 0x0 {
                // DFM-09/17 and PS-15: 32-bit serial in two 16-bit halves,
                // the last nibble says which half.
                let val = conf.val(8, 20);
                let half = (val & 0xF) as usize;
                if half < 2 {
                    if s.sn_ch != id {
                        s.halves = [None, None];
                        s.sn_ch = id;
                    }
                    s.halves[half] = Some((val >> 4) as u16);
                    if let [Some(hi), Some(lo)] = s.halves {
                        let sn = ((hi as u32) << 16) | lo as u32;
                        if sn == s.last_sn {
                            s.serial = Some((sn.to_string(), id));
                        }
                        s.last_sn = sn;
                        s.halves = [None, None];
                    }
                }
            }
        }
        // STM32 sondes (DFM-09 and newer) send the battery voltage in mV.
        if let Some((_, ch)) = &self.serial.serial {
            if *ch >= 0xA {
                let ofs = if self.pressure_sensor() { 2 } else { 0 };
                if id == 5 + ofs {
                    self.battery_v = Some(conf.val(8, 16) as f64 / 1000.0);
                }
            }
        }
    }

    /// Sondes with a pressure sensor move the temperature channels up.
    fn pressure_sensor(&self) -> bool {
        match &self.serial.serial {
            Some((_, 0xD)) => true,
            Some((_, 0xC)) => self.meas[6].map(fl24).is_some_and(|v| v < 220e3),
            _ => false,
        }
    }

    fn subtype(&self) -> Option<&'static str> {
        let (sn, ch) = self.serial.serial.as_ref()?;
        Some(match ch {
            0x6 => "DFM06",
            0x7 | 0x8 if self.serial.sn6 != 0 => "DFM06P",
            0x7 | 0x8 => "PS15",
            // rs1729 dfm09mod: channel A is shared. Polarity alone depends on the SDR.
            0xA if self.inverted && sn.parse::<u32>().is_ok_and(|n| n >= 23_000_000) => "DFM17",
            0xA => "DFM09",
            0xB => "DFM17",
            0xC if self.pressure_sensor() => "DFM09P",
            0xC => "DFM17",
            0xD => "DFM17P",
            _ => return None,
        })
    }

    fn fresh(&self, id: usize) -> Option<&Block> {
        let p = self.packets[id].as_ref()?;
        let now = self.packets[8].as_ref()?.frame;
        ((now as f64 - p.frame as f64) < MAX_AGE_FRAMES).then_some(&p.block)
    }

    fn build_report(&mut self) -> Option<SondeReport> {
        let p0 = self.fresh(0)?;
        let mode = p0.val(16, 8);
        let counter = p0.val(24, 8);
        let p8 = self.fresh(8)?;
        let (year, month, day) = (p8.val(0, 12), p8.val(12, 4), p8.val(16, 5));
        let (hour, minute) = (p8.val(21, 5), p8.val(26, 6));
        let sats = p8.val(32, 8);

        // Two layouts: SiRF-style (mode 2) and the newer one (modes 3 and 4).
        let (ms, lat, speed, lon, course, alt, climb);
        if mode <= 2 {
            let (p1, p2, p3, p4) = (
                self.fresh(1)?,
                self.fresh(2)?,
                self.fresh(3)?,
                self.fresh(4)?,
            );
            ms = p1.val(32, 16);
            lat = p2.val(0, 32) as i32;
            speed = p2.val(32, 16) as i16 as f64;
            lon = p3.val(0, 32) as i32;
            course = p3.val(32, 16) as f64;
            alt = p4.val(0, 32) as i32;
            climb = p4.val(32, 16) as i16 as f64;
        } else {
            let (p1, p2, p3) = (self.fresh(1)?, self.fresh(2)?, self.fresh(3)?);
            ms = p0.val(0, 16);
            speed = p0.val(32, 16) as i16 as f64;
            lat = p1.val(0, 32) as i32;
            course = p1.val(32, 16) as f64;
            lon = p2.val(0, 32) as i32;
            climb = p2.val(32, 16) as i16 as f64;
            alt = p3.val(0, 32) as i32;
        }
        let sec = ms as f64 / 1000.0;
        if !(1..=12).contains(&month)
            || !(1..=31).contains(&day)
            || hour > 23
            || minute > 59
            || sec >= 60.0
        {
            return None;
        }
        let base = Utc
            .with_ymd_and_hms(year as i32, month, day, hour, minute, 0)
            .single()?;
        let when = base + Duration::milliseconds(ms as i64);

        // The 8-bit frame counter runs with GPS seconds: their difference
        // stays fixed. A change means a bad decode, a new sonde or a step in
        // the sonde's GPS time, so the first report after one is held back
        // unless every packet it is built from decoded without a single
        // corrected codeword (a Hamming block that clean is not noise).
        let cnt_diff = ((when.timestamp() as u64 & 0xFF) as u8).wrapping_sub(counter as u8);
        let consistent = self.prev_cnt_diff == Some(cnt_diff);
        self.prev_cnt_diff = Some(cnt_diff);
        let used: &[usize] = if mode <= 2 {
            &[0, 1, 2, 3, 4, 8]
        } else {
            &[0, 1, 2, 3, 8]
        };
        let clean = used.iter().all(|&i| {
            self.packets[i]
                .as_ref()
                .is_some_and(|p| p.block.corrected == 0)
        });
        if !consistent && !clean {
            return None;
        }

        let lat = lat as f64 / 1e7;
        let lon = lon as f64 / 1e7;
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            return None;
        }
        // DFM has no checksum: a packet the Hamming code mis-corrected must
        // not pass as a position (a sonde flies below 50 km and 400 m/s).
        let alt_m = alt as f64 / 100.0;
        if !(-500.0..=50_000.0).contains(&alt_m)
            || speed.abs() / 100.0 > 400.0
            || climb.abs() / 100.0 > 200.0
        {
            return None;
        }
        // A nibble the Hamming code mis-corrected moves the position by
        // kilometers but stays plausible: a fix must fit the last one (or
        // a second fix must fit the jump) before it is reported.
        let (cs, cc) = (course / 100.0).to_radians().sin_cos();
        let fix = Fix {
            t: when.timestamp_millis() as f64 / 1000.0,
            lat,
            lon,
            alt: alt_m,
            ve: speed / 100.0 * cs,
            vn: speed / 100.0 * cc,
            vu: climb / 100.0,
        };
        let accept = match (&self.last_fix, &self.jump) {
            (None, _) => true,
            (Some(l), _) if l.fits(&fix) || fix.t - l.t > 60.0 || fix.t < l.t => true,
            (_, Some(j)) if j.fits(&fix) => true,
            _ => false,
        };
        if !accept {
            self.jump = Some(fix);
            return None;
        }
        self.last_fix = Some(fix);
        self.jump = None;
        let gps = GpsFix {
            lat,
            lon,
            alt_m,
            speed_ms: Some(speed / 100.0),
            course_deg: Some(course / 100.0),
            climb_ms: Some(climb / 100.0),
            num_sv: Some(sats),
            alt_ref: Some(if mode <= 2 { "ellipsoid" } else { "msl" }),
        };
        let temp_c = self.temperature();
        let corrected: u32 = self
            .packets
            .iter()
            .flatten()
            .map(|p| p.block.corrected)
            .sum();
        Some(SondeReport {
            kind: "dfm",
            serial: self.serial.serial.as_ref().map(|(s, _)| s.clone()),
            subtype: self.subtype().map(str::to_string),
            frame_num: Some(counter),
            gps_pos: Some(gps),
            datetime: Some(when),
            battery_v: self.battery_v,
            temp_c,
            extra: Some(json!({
                "posmode": mode,
                "sn_channel": self.serial.serial.as_ref().map(|(_, c)| c),
                "packets": (0..9).filter_map(|i| self.packets[i].as_ref().map(|p| p.block.hex())).collect::<Vec<_>>(),
            })),
            crc_ok: true,
            fec_corrected: corrected,
            ..Default::default()
        })
    }

    /// Air temperature from the NTC thermistor channels: the three
    /// measurements are proportional to (R + Rs), Rs and the reference
    /// resistor Rf, so R = (f0 - f1) / (f2 / Rf). The resistance converts to
    /// temperature with a Steinhart-Hart fit of the EPCOS B57540G0502
    /// (R25 = 5 kOhm) datasheet R/T table.
    fn temperature(&self) -> Option<f64> {
        let ch = self.serial.serial.as_ref()?.1;
        if ch < 0xA {
            return None;
        }
        let p = self.pressure_sensor();
        let (i0, i1, i2) = if p { (1, 5, 6) } else { (0, 3, 4) };
        let (f0, f1, f2) = (
            fl24(self.meas[i0]?),
            fl24(self.meas[i1]?),
            fl24(self.meas[i2]?),
        );
        if f0 * f1 * f2 == 0.0 {
            return None;
        }
        // DFM-17 uses a 332 kOhm reference, DFM-09 220 kOhm.
        let rf = if matches!(self.subtype(), Some("DFM17" | "DFM17P")) {
            332e3
        } else {
            220e3
        };
        let r = (f0 - f1) / (f2 / rf);
        if r <= 0.0 {
            return None;
        }
        let l = r.ln();
        let t = 1.0 / (STEIN[0] + STEIN[1] * l + STEIN[2] * l * l + STEIN[3] * l * l * l) - 273.15;
        (-100.0..60.0)
            .contains(&t)
            .then_some((t * 100.0).round() / 100.0)
    }
}

/// Steinhart-Hart coefficients for the EPCOS B57540G0502 thermistor
/// (1/T = a + b ln R + c ln^2 R + d ln^3 R), fitted to its datasheet R/T
/// table from -55 to +40 C.
const STEIN: [f64; 4] = [
    1.096_984_17e-3,
    2.395_646_29e-4,
    2.488_214_37e-6,
    5.843_549_21e-8,
];

/// 24-bit float: 4-bit exponent, 20-bit mantissa, value = m / 2^e.
fn fl24(v: u32) -> f64 {
    let e = (v >> 20) & 0xF;
    (v & 0xFFFFF) as f64 / (1u32 << e) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use frame::encode_block;

    fn frame_with(conf: &[u8], dat1: &[u8], dat2: &[u8]) -> RawFrame {
        let mut bits = HEADER.to_vec();
        bits.extend(encode_block(conf));
        bits.extend(encode_block(dat1));
        bits.extend(encode_block(dat2));
        frame::decode_bits(&bits).unwrap()
    }

    fn nibbles(hex: &str) -> Vec<u8> {
        hex.chars().map(|c| c.to_digit(16).unwrap() as u8).collect()
    }

    #[test]
    fn channel_a_requires_both_serial_and_polarity_for_dfm17() {
        let dat = encode_block(&[0; 13]);
        for (sn, inverted, expected) in [
            (22_999_999u32, true, "DFM09"),
            (23_000_000, true, "DFM17"),
            (23_000_000, false, "DFM09"),
        ] {
            let mut d = DfmDecoder::new();
            for half in [0, 1, 0, 1] {
                let value = if half == 0 { sn >> 16 } else { sn & 0xffff };
                let conf = nibbles(&format!("AC{value:04X}{half}"));
                let mut bits = HEADER.to_vec();
                bits.extend(encode_block(&conf));
                bits.extend_from_slice(&dat);
                bits.extend_from_slice(&dat);
                let symbols: Vec<_> = bits
                    .into_iter()
                    .flat_map(|bit| {
                        let v = if (bit == 1) ^ inverted { 1.0 } else { -1.0 };
                        [-v, v]
                    })
                    .collect();
                d.process(&symbols);
            }
            assert_eq!(d.serial.serial, Some((sn.to_string(), 0xA)));
            assert_eq!(d.subtype(), Some(expected));
        }
    }

    #[test]
    fn dfm09_serial_from_two_halves() {
        // dfm06.txt example: AC00070 + ACDB131 -> 0x0007DB13 = 514835.
        let mut d = DfmDecoder::new();
        let dat = nibbles("0000000000000F");
        for _ in 0..2 {
            d.handle_frame(&frame_with(&nibbles("AC00070"), &dat[..13], &dat[..13]));
            d.handle_frame(&frame_with(&nibbles("ACDB131"), &dat[..13], &dat[..13]));
        }
        assert_eq!(d.serial.serial, Some(("514835".to_string(), 0xA)));
        assert_eq!(d.subtype(), Some("DFM09"));
    }

    #[test]
    fn fl24_scales_by_exponent() {
        assert_eq!(fl24(0x2_00010), 4.0);
    }
}
