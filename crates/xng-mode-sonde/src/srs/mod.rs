//! Meteolabor SRS-C50 (and the older SRS-C34) radiosondes.
//!
//! Air interface: audio FSK on an FM carrier, 2400 bit/s, a 3000 Hz tone
//! for a 1 and 4800 Hz for a 0, sent as UART bytes (start bit, 8 data bits
//! LSB first, stop bit). The C34 adds two idle bits after every stop bit.
//!
//! Data comes in 9-byte packets: `00 FF`, a packet id, a 32-bit value
//! (big-endian) and a Fletcher-16 checksum over the id and value: the
//! first byte is the sum of the five bytes, the second the one's
//! complement of the running sum of sums.
//!
//! | id | value |
//! |---|---|
//! | 0x14 | date `DDMMYY` (decimal) |
//! | 0x15 | UTC time `hhmmss` (decimal) |
//! | 0x16 | latitude, NMEA `DDMM.mmmmm` scaled by 1e5 (C34: `DDMM.mmmm`, 1e4) |
//! | 0x17 | longitude, same scaling |
//! | 0x18 | altitude above mean sea level, decimeters |
//! | 0x03 | air temperature, °C (float32) |
//! | 0x10 | relative humidity, % (float32) |
//! | 0x64 | serial number (16 bits) |
//!
//! Since late 2024 some C50s scramble latitude, longitude and altitude:
//! each is XORed with a mask derived from the last time value (see
//! [`xor_mask`]). Both readings are tried and the one that makes sense
//! is kept.
//!
//! The other ids carry more floats (sensor temperatures and raw values,
//! not yet identified); they are passed on under `details.srsc50.values`.

use crate::imet::nearest_day;
use crate::report::{GpsFix, SondeReport};
use chrono::{DateTime, NaiveDate, NaiveTime, TimeZone, Utc};
use num_complex::Complex;
use serde_json::{json, Map, Value};
use std::f32::consts::TAU;

pub const BAUD: f64 = 2400.0;
/// Tone for a 1 bit.
pub const ONE_HZ: f32 = 3000.0;
/// Tone for a 0 bit.
pub const ZERO_HZ: f32 = 4800.0;
/// Packet length on air, header included.
pub const PACKET_LEN: usize = 9;
/// `00 FF` as UART characters (start bit, LSB first, stop bit).
pub const RAW_HEADER: &str = "00000000010111111111";

/// Seconds from the Unix epoch to the GPS epoch (1980-01-06).
const GPS_EPOCH_UNIX: i64 = 315_964_800;

/// Fletcher-16 checksum as sent (sum, then one's complement of the sum of
/// sums) over a packet's id and value.
pub fn check16(bytes: &[u8]) -> u16 {
    let (mut s1, mut s2) = (0u8, 0u8);
    for &b in bytes {
        s1 = s1.wrapping_add(b);
        s2 = s2.wrapping_add(s1);
    }
    ((s1 as u16) << 8) | (!s2) as u16
}

/// True when a 9-byte packet has the header and a good checksum.
pub fn packet_ok(p: &[u8]) -> bool {
    p.len() >= PACKET_LEN
        && p[0] == 0x00
        && p[1] == 0xFF
        && check16(&p[2..7]) == u16::from_be_bytes([p[7], p[8]])
}

/// The position scrambling mask, from the time value (id 0x15).
pub fn xor_mask(time_value: u32) -> u32 {
    (0x7CA0_0000 ^ 0x0002_EFCF) ^ time_value
}

/// NMEA-style `DDMM.mmm...` scaled by `10^frac_digits` to degrees.
fn nmea(v: i32, frac_digits: u32) -> f64 {
    let scale = 10f64.powi(frac_digits as i32 + 2);
    let deg = (v as f64 / scale).trunc();
    let min = (v as f64 - deg * scale) / 10f64.powi(frac_digits as i32);
    deg + min / 60.0
}

/// Which model sent a packet: the C34 leaves idle bits between bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    C50,
    C34,
}

impl Model {
    fn kind(self) -> &'static str {
        match self {
            Model::C50 => "srsc50",
            Model::C34 => "srsc34",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Model::C50 => "SRS-C50",
            Model::C34 => "SRS-C34",
        }
    }
    /// Fraction digits of the NMEA minutes.
    fn frac(self) -> u32 {
        match self {
            Model::C50 => 5,
            Model::C34 => 4,
        }
    }
}

/// Two-tone detector on FM audio: over the last bit, the 1 tone's
/// magnitude minus the 0 tone's.
struct Tones {
    one: Vec<Complex<f32>>,
    zero: Vec<Complex<f32>>,
    ring: Vec<f32>,
    pos: usize,
}

impl Tones {
    fn new(rate: f64) -> Self {
        let len = ((rate / BAUD).round() as usize).max(2);
        let tone = |hz: f32| -> Vec<Complex<f32>> {
            (0..len)
                .map(|k| Complex::from_polar(1.0, -TAU * hz * k as f32 / rate as f32))
                .collect()
        };
        Self {
            one: tone(ONE_HZ),
            zero: tone(ZERO_HZ),
            ring: vec![0.0; 2 * len],
            pos: 0,
        }
    }

    fn step(&mut self, x: f32) -> f32 {
        let len = self.one.len();
        self.ring[self.pos] = x;
        self.ring[self.pos + len] = x;
        self.pos += 1;
        if self.pos == len {
            self.pos = 0;
        }
        let w = &self.ring[self.pos..self.pos + len];
        let (mut a, mut b) = (Complex::new(0f32, 0f32), Complex::new(0f32, 0f32));
        for ((&v, p), q) in w.iter().zip(&self.one).zip(&self.zero) {
            a += p * v;
            b += q * v;
        }
        a.norm() - b.norm()
    }
}

/// Where in each bit the decision window sits (bits after the start
/// edge, center and half width): the tone detector's output crosses zero a
/// little later than half a bit after a tone change, because the two tones
/// are not the same number of cycles per bit. Tuned on the SRS-C50 sample.
const BIT_CENTER: f64 = 0.4;
const BIT_HALF_WIDTH: f64 = 0.25;

/// UART receiver (8N1, LSB first, idle = 1) that also measures the idle
/// time before each start bit. Each bit is the sign of the tone detector
/// summed over the middle of the bit.
struct Uart {
    spb: f64,
    /// Detector output since the start edge, while receiving.
    rx: Option<Vec<f32>>,
    prev: f32,
    /// Samples since the last byte ended.
    since_stop: f64,
}

impl Uart {
    fn new(rate: f64) -> Self {
        Self {
            spb: rate / BAUD,
            rx: None,
            prev: 1.0,
            since_stop: f64::MAX / 4.0,
        }
    }

    /// Returns a byte and the idle bits before its start bit.
    fn step(&mut self, v: f32) -> Option<(u8, f64)> {
        let prev = self.prev;
        self.prev = v;
        let spb = self.spb;
        let Some(rx) = self.rx.as_mut() else {
            self.since_stop += 1.0;
            if prev > 0.0 && v <= 0.0 {
                let mut rx = Vec::with_capacity((11.0 * spb) as usize);
                rx.push(v);
                self.rx = Some(rx);
            }
            return None;
        };
        rx.push(v);
        let need = ((9.0 + BIT_CENTER + BIT_HALF_WIDTH) * spb) as usize + 2;
        if rx.len() < need {
            return None;
        }
        let rx = self.rx.take().unwrap();
        let bit = |k: usize| -> bool {
            let a = ((k as f64 + BIT_CENTER - BIT_HALF_WIDTH) * spb) as usize;
            let b = ((k as f64 + BIT_CENTER + BIT_HALF_WIDTH) * spb) as usize + 1;
            rx[a..b.min(rx.len())].iter().sum::<f32>() > 0.0
        };
        // The byte took about 9.65 bits since the edge; the idle time before
        // it is what passed since the last byte ended, less the half bit
        // of the last stop bit left after its decision window.
        let gap = self.since_stop / spb - (1.0 - BIT_CENTER - BIT_HALF_WIDTH);
        self.since_stop = 0.0;
        if bit(0) || !bit(9) {
            // Not a byte: look for the next edge from here.
            self.since_stop = f64::MAX / 4.0;
            return None;
        }
        let b = (1..9).fold(0u8, |acc, k| acc | ((bit(k) as u8) << (k - 1)));
        Some((b, gap))
    }
}

/// One checked packet's id and value, with the sample it ended on.
#[derive(Debug, Clone, Copy)]
struct Value32 {
    v: u32,
    at: u64,
}

/// Streaming SRS-C50 / C34 decoder.
pub struct SrsDecoder {
    tones: Tones,
    uart: Uart,
    rate: f64,
    buf: Vec<(u8, f64)>,
    samples: u64,
    latest: [Option<Value32>; 256],
    serial: Option<u32>,
    model: Model,
    /// Date used when no date packet has been heard (tests).
    pub date: Option<NaiveDate>,
    /// Every checked packet, when set (fixture dumps).
    pub tap: Option<Vec<Vec<u8>>>,
}

impl SrsDecoder {
    pub fn new(rate: f64) -> Self {
        Self {
            tones: Tones::new(rate),
            uart: Uart::new(rate),
            rate,
            buf: Vec::new(),
            samples: 0,
            latest: [None; 256],
            serial: None,
            model: Model::C50,
            date: None,
            tap: None,
        }
    }

    /// Feed FM discriminator samples; returns a report per position.
    pub fn process(&mut self, audio: &[f32]) -> Vec<SondeReport> {
        let mut out = Vec::new();
        for &x in audio {
            self.samples += 1;
            let v = self.tones.step(x);
            let Some(b) = self.uart.step(v) else {
                continue;
            };
            self.buf.push(b);
            if self.buf.len() > PACKET_LEN {
                self.buf.remove(0);
            }
            if self.buf.len() < PACKET_LEN {
                continue;
            }
            let p: Vec<u8> = self.buf.iter().map(|b| b.0).collect();
            if !packet_ok(&p) {
                continue;
            }
            // Mean idle time between the packet's bytes: about 0 bits on a
            // C50, 2 on a C34.
            let gap = self.buf[1..].iter().map(|b| b.1).sum::<f64>() / (PACKET_LEN - 1) as f64;
            self.model = if gap > 1.0 { Model::C34 } else { Model::C50 };
            self.buf.clear();
            if let Some(tap) = &mut self.tap {
                tap.push(p.clone());
            }
            out.extend(self.handle_packet(&p));
        }
        out
    }

    /// Handle one checked packet; the altitude packet completes a report.
    pub fn handle_packet(&mut self, p: &[u8]) -> Option<SondeReport> {
        let id = p[2];
        let v = u32::from_be_bytes([p[3], p[4], p[5], p[6]]);
        // After 30 s of silence another sonde may be on the channel: its
        // identity and values must come from its own packets.
        let last = self.latest.iter().flatten().map(|x| x.at).max();
        if last.is_some_and(|at| (self.samples - at) as f64 > 30.0 * self.rate) {
            self.latest = [None; 256];
            self.serial = None;
        }
        if id == 0x64 {
            let serial = v & 0xFFFF;
            if self.serial.is_some_and(|s| s != serial) {
                self.latest = [None; 256];
            }
            self.serial = Some(serial);
        }
        self.latest[id as usize] = Some(Value32 {
            v,
            at: self.samples,
        });
        (id == 0x18).then(|| self.report()).flatten()
    }

    /// The latest value of `id` if heard within `secs` seconds.
    fn recent(&self, id: u8, secs: f64) -> Option<u32> {
        self.latest[id as usize]
            .filter(|x| (self.samples - x.at) as f64 <= secs * self.rate)
            .map(|x| x.v)
    }

    fn report(&self) -> Option<SondeReport> {
        let model = self.model;
        // The time packet is sent about once a second but can be missed:
        // a recent one is carried forward by the seconds since.
        let t = self.latest[0x15].filter(|x| (self.samples - x.at) as f64 <= 10.0 * self.rate)?;
        let time_v = t.v;
        let since = ((self.samples - t.at) as f64 / self.rate).round() as i64;
        let (lat_v, lon_v, alt_v) = (
            self.recent(0x16, 2.0)?,
            self.recent(0x17, 2.0)?,
            self.recent(0x18, 0.1)?,
        );
        let tod = NaiveTime::from_hms_opt(time_v / 10000, time_v / 100 % 100, time_v % 100)?;
        let date = self.recent(0x14, 60.0).and_then(|d| {
            NaiveDate::from_ymd_opt(2000 + (d % 100) as i32, d / 100 % 100, d / 10000)
        });
        let when: DateTime<Utc> = match date.or(self.date) {
            Some(d) => Utc.from_utc_datetime(&d.and_time(tod)),
            None => nearest_day(tod, Utc::now()),
        } + chrono::Duration::seconds(since);
        // Plain, else scrambled.
        let read = |mask: u32| -> Option<(f64, f64, f64)> {
            let lat = nmea((lat_v ^ mask) as i32, model.frac());
            let lon = nmea((lon_v ^ mask) as i32, model.frac());
            let alt = ((alt_v ^ mask) as i32) as f64 / 10.0;
            ((-90.0..=90.0).contains(&lat)
                && (-180.0..=180.0).contains(&lon)
                && (-100.0..=50_000.0).contains(&alt))
            .then_some((lat, lon, alt))
        };
        // The mask is the time of the position's own cycle: a time carried
        // forward from an earlier second would unscramble to a plausible
        // wrong position, so scrambled positions need this second's time.
        let fresh_time = since == 0 && (self.samples - t.at) as f64 <= 1.0 * self.rate;
        let (pos, scrambled) = match read(0) {
            Some(p) => (Some(p), false),
            None if fresh_time => (read(xor_mask(time_v)), true),
            None => (None, true),
        };
        let float = |id: u8| {
            self.recent(id, 2.0)
                .map(|v| f32::from_bits(v) as f64)
                .filter(|x| x.is_finite())
        };
        let temp = float(0x03).filter(|t| (-100.0..=60.0).contains(t));
        let rh = float(0x10).filter(|h| (-0.4..=110.0).contains(h));
        // Every other value heard in the last few seconds, by id.
        let mut values = Map::new();
        for id in 0u8..=0x7F {
            if matches!(id, 0x03 | 0x10 | 0x14..=0x18 | 0x64) {
                continue;
            }
            if let Some(v) = self.recent(id, 5.0) {
                let f = f32::from_bits(v);
                let val = if id < 0x14 && f.is_finite() {
                    json!(f)
                } else {
                    json!(v)
                };
                values.insert(format!("{id:02x}"), val);
            }
        }
        let mut extra = json!({ "values": Value::Object(values) });
        if scrambled && pos.is_some() {
            extra["scrambled"] = json!(true);
        }
        let (lat, lon, alt) = pos?;
        let gps_secs = when.timestamp() - GPS_EPOCH_UNIX;
        Some(SondeReport {
            kind: model.kind(),
            serial: self.serial.map(|s| s.to_string()),
            subtype: Some(model.name().into()),
            frame_num: u32::try_from(gps_secs).ok(),
            gps_pos: Some(GpsFix {
                lat,
                lon,
                alt_m: alt,
                alt_ref: Some("msl"),
                ..Default::default()
            }),
            datetime: Some(when),
            temp_c: temp,
            humidity_pct: rh.map(|h| h.clamp(0.0, 100.0)),
            extra: Some(extra),
            crc_ok: true,
            ..Default::default()
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn packet(id: u8, v: u32) -> Vec<u8> {
        let mut p = vec![0x00, 0xFF, id];
        p.extend_from_slice(&v.to_be_bytes());
        let c = check16(&p[2..7]);
        p.extend_from_slice(&c.to_be_bytes());
        p
    }

    /// FM audio of packets: UART bits as 3000/4800 Hz tones, `idle` extra
    /// 1 bits after each byte.
    pub fn afsk(packets: &[Vec<u8>], rate: f64, idle: usize) -> Vec<f32> {
        let mut bits = vec![1u8; 40];
        for p in packets {
            for &b in p {
                bits.push(0);
                bits.extend((0..8).map(|i| (b >> i) & 1));
                bits.push(1);
                bits.extend(std::iter::repeat_n(1, idle));
            }
            bits.extend([1u8; 12]);
        }
        bits.extend([1u8; 40]);
        let spb = rate / BAUD;
        let mut ph = 0f32;
        (0..(bits.len() as f64 * spb) as usize)
            .map(|i| {
                let hz = if bits[(i as f64 / spb) as usize] == 1 {
                    ONE_HZ
                } else {
                    ZERO_HZ
                };
                ph = (ph + TAU * hz / rate as f32) % TAU;
                0.3 * ph.sin()
            })
            .collect()
    }

    #[test]
    fn checksum_matches_published_examples() {
        // Time packets from the C34 notes: 00FF 15 0001E5FE F9CB, ...
        assert_eq!(check16(&[0x15, 0x00, 0x01, 0xE5, 0xFE]), 0xF9CB);
        assert_eq!(check16(&[0x15, 0x00, 0x01, 0xE6, 0x00]), 0xFCC7);
        assert_eq!(check16(&[0x15, 0x00, 0x01, 0xE6, 0x06]), 0x02C1);
    }

    #[test]
    fn nmea_scaling_matches_published_examples() {
        // C50: 0x1BC1678B = 465659787 -> 46.943298
        assert!((nmea(0x1BC1678B, 5) - 46.943298).abs() < 1e-6);
        // C34: 0x02D39C9B = 47422619 -> 47.704365
        assert!((nmea(0x02D39C9B, 4) - 47.704365).abs() < 1e-6);
    }

    fn flight(time_v: u32) -> Vec<Vec<u8>> {
        vec![
            packet(0x64, 4321),
            packet(0x14, 260117),
            packet(0x15, time_v),
            packet(0x03, (-48.25f32).to_bits()),
            packet(0x10, 12.5f32.to_bits()),
            packet(0x16, 465659787),
            packet(0x17, 64311199),
            packet(0x18, 206126),
        ]
    }

    #[test]
    fn c50_packets_make_a_report() {
        let rate = 48_000.0;
        let mut d = SrsDecoder::new(rate);
        let rs = d.process(&afsk(&flight(124735), rate, 0));
        assert_eq!(rs.len(), 1);
        let r = &rs[0];
        assert_eq!(r.kind, "srsc50");
        assert_eq!(r.serial.as_deref(), Some("4321"));
        assert_eq!(
            r.datetime,
            Utc.with_ymd_and_hms(2017, 1, 26, 12, 47, 35).single()
        );
        let g = r.gps_pos.as_ref().unwrap();
        assert!((g.lat - 46.943298).abs() < 1e-6);
        assert!((g.lon - 6.7185332).abs() < 1e-6);
        assert!((g.alt_m - 20612.6).abs() < 1e-6);
        assert_eq!(r.temp_c, Some(-48.25));
        assert_eq!(r.humidity_pct, Some(12.5));
        // GPS seconds, as auto_rx numbers C50 frames.
        assert_eq!(
            r.frame_num,
            Some((r.datetime.unwrap().timestamp() - GPS_EPOCH_UNIX) as u32)
        );
    }

    #[test]
    fn c34_byte_gaps_are_detected() {
        let rate = 48_000.0;
        let mut ps = flight(124735);
        ps[5] = packet(0x16, 47422619);
        ps[6] = packet(0x17, 7124483);
        let mut d = SrsDecoder::new(rate);
        let rs = d.process(&afsk(&ps, rate, 2));
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0].kind, "srsc34");
        assert!((rs[0].gps_pos.as_ref().unwrap().lat - 47.704365).abs() < 1e-6);
    }

    #[test]
    fn scrambled_position_is_unscrambled() {
        let mut d = SrsDecoder::new(48_000.0);
        let t = 124735;
        let m = xor_mask(t);
        for p in [
            packet(0x14, 260117),
            packet(0x15, t),
            packet(0x16, 465659787 ^ m),
            packet(0x17, 64311199 ^ m),
        ] {
            assert!(d.handle_packet(&p).is_none());
        }
        let r = d.handle_packet(&packet(0x18, 206126 ^ m)).unwrap();
        let g = r.gps_pos.unwrap();
        assert!((g.lat - 46.943298).abs() < 1e-6);
        assert_eq!(r.extra.unwrap()["scrambled"], json!(true));
    }
}
