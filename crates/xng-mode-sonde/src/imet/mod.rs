//! InterMet iMet-1-RS / iMet-4 radiosondes.
//!
//! Air interface: Bell 202 audio FSK (1200 Hz mark, 2200 Hz space, 1200
//! bit/s) on an FM carrier, sent as UART bytes (8N1, LSB first). Packets
//! follow InterMet's "Binary Radiosonde Packet Definition": SOH (0x01), a
//! packet id, the fields (little-endian; floats IEEE 754) and a big-endian
//! CRC-16 (CCITT polynomial 0x1021, initial value 0x1D0F) over everything
//! before it.
//!
//! | id | packet | length |
//! |---|---|---|
//! | 0x01 | PTU: number, pressure, temperature, humidity, battery | 14 |
//! | 0x02 | GPS: lat, lon (float), altitude + 5000 m, sats, hh mm ss | 18 |
//! | 0x03 | extra data (N bytes) | N + 5 |
//! | 0x04 | PTU enhanced (+ internal, pressure sensor, humidity sensor temps) | 20 |
//! | 0x05 | GPS enhanced (+ E/N/U velocity floats) | 30 |
//!
//! The sonde sends no serial number; reports carry none.

use crate::report::{GpsFix, SondeReport};
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use num_complex::Complex;
use serde_json::json;
use std::f32::consts::TAU;

pub const BAUD: f64 = 1200.0;
pub const MARK_HZ: f32 = 1200.0;
pub const SPACE_HZ: f32 = 2200.0;

/// CRC-16, polynomial 0x1021, initial value 0x1D0F, no reflection.
pub fn crc16(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0x1D0F;
    for &b in bytes {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Packet length for a packet id, given the byte after it (the extra-data
/// length).
fn packet_len(id: u8, n: u8) -> Option<usize> {
    match id {
        0x01 => Some(14),
        0x02 => Some(18),
        0x03 if n <= 50 => Some(n as usize + 5),
        0x04 => Some(20),
        0x05 => Some(30),
        _ => None,
    }
}

/// Bell 202 tone detector on FM-demodulated audio: per sample, the mark
/// tone's magnitude over the last bit minus the space tone's (positive =
/// mark = 1). A one-bit window is the matched filter for each tone; its
/// output crosses zero half a bit after a tone change and peaks a whole
/// bit after it, which is where [`Uart`] samples.
struct ToneDemod {
    mark: Vec<Complex<f32>>,
    space: Vec<Complex<f32>>,
    /// Doubled ring of the last bit's audio.
    ring: Vec<f32>,
    pos: usize,
}

impl ToneDemod {
    fn new(rate: f64) -> Self {
        let len = ((rate / BAUD).round() as usize).max(2);
        let tone = |hz: f32| -> Vec<Complex<f32>> {
            (0..len)
                .map(|k| Complex::from_polar(1.0, -TAU * hz * k as f32 / rate as f32))
                .collect()
        };
        Self {
            mark: tone(MARK_HZ),
            space: tone(SPACE_HZ),
            ring: vec![0.0; 2 * len],
            pos: 0,
        }
    }

    fn step(&mut self, x: f32) -> f32 {
        let len = self.mark.len();
        self.ring[self.pos] = x;
        self.ring[self.pos + len] = x;
        self.pos += 1;
        if self.pos == len {
            self.pos = 0;
        }
        let w = &self.ring[self.pos..self.pos + len];
        let (mut m, mut s) = (Complex::new(0f32, 0f32), Complex::new(0f32, 0f32));
        for ((&v, a), b) in w.iter().zip(&self.mark).zip(&self.space) {
            m += a * v;
            s += b * v;
        }
        m.norm() - s.norm()
    }
}

/// UART receiver: 8N1, LSB first, idle = mark.
struct Uart {
    spb: f64,
    /// Samples since the start bit's leading edge, while receiving.
    t: Option<f64>,
    bits: u16,
    nbits: u8,
    prev: f32,
}

impl Uart {
    fn new(rate: f64) -> Self {
        Self {
            spb: rate / BAUD,
            t: None,
            bits: 0,
            nbits: 0,
            prev: 1.0,
        }
    }

    /// One sample of tone decision; returns a byte when its stop bit is
    /// a mark.
    fn step(&mut self, v: f32) -> Option<u8> {
        let prev = self.prev;
        self.prev = v;
        let Some(t) = self.t.as_mut() else {
            if prev > 0.0 && v <= 0.0 {
                self.t = Some(0.0);
                self.bits = 0;
                self.nbits = 0;
            }
            return None;
        };
        *t += 1.0;
        // Sample at the middle of bit k: (k + 0.5) bit periods after the
        // start edge; k = 0 is the start bit, 1-8 data, 9 stop.
        let k = self.nbits as f64;
        if *t >= (k + 0.5) * self.spb {
            let bit = (v > 0.0) as u16;
            if self.nbits == 0 && bit == 1 {
                // Not a start bit after all.
                self.t = None;
                return None;
            }
            self.bits |= bit << self.nbits;
            self.nbits += 1;
            if self.nbits == 10 {
                self.t = None;
                if bit == 1 {
                    return Some(((self.bits >> 1) & 0xFF) as u8);
                }
            }
        }
        None
    }
}

/// Find CRC-checked packets in a byte stream.
#[derive(Default)]
struct Packetizer {
    buf: Vec<u8>,
}

impl Packetizer {
    fn push(&mut self, b: u8, out: &mut Vec<Vec<u8>>) {
        self.buf.push(b);
        loop {
            let Some(start) = self.buf.iter().position(|&x| x == 0x01) else {
                self.buf.clear();
                return;
            };
            if start > 0 {
                self.buf.drain(..start);
            }
            if self.buf.len() < 3 {
                return;
            }
            let Some(len) = packet_len(self.buf[1], self.buf[2]) else {
                self.buf.remove(0);
                continue;
            };
            if self.buf.len() < len {
                return;
            }
            let p = &self.buf[..len];
            let want = u16::from_be_bytes([p[len - 2], p[len - 1]]);
            if crc16(&p[..len - 2]) == want {
                out.push(p.to_vec());
                self.buf.drain(..len);
            } else {
                self.buf.remove(0);
            }
        }
    }
}

fn f32_le(b: &[u8]) -> f64 {
    f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64
}

/// The latest PTU readings.
#[derive(Debug, Clone, Default)]
struct Ptu {
    number: u16,
    pressure_hpa: f64,
    temp_c: f64,
    humidity_pct: f64,
    battery_v: f64,
    internal_temps: Option<[f64; 3]>,
}

fn parse_ptu(p: &[u8]) -> Ptu {
    let i16le = |o: usize| i16::from_le_bytes([p[o], p[o + 1]]) as f64 / 100.0;
    let pressure = u32::from_le_bytes([p[4], p[5], p[6], 0]) as f64 / 100.0;
    Ptu {
        number: u16::from_le_bytes([p[2], p[3]]),
        pressure_hpa: pressure,
        temp_c: i16le(7),
        humidity_pct: i16le(9),
        battery_v: p[11] as f64 / 10.0,
        internal_temps: (p[1] == 0x04).then(|| [i16le(12), i16le(14), i16le(16)]),
    }
}

/// UTC time on the day nearest `now` for a time of day.
pub(crate) fn nearest_day(t: NaiveTime, now: DateTime<Utc>) -> DateTime<Utc> {
    let today = Utc.from_utc_datetime(&now.date_naive().and_time(t));
    [today - Duration::days(1), today, today + Duration::days(1)]
        .into_iter()
        .min_by_key(|c| (*c - now).num_seconds().abs())
        .unwrap()
}

/// Decoder state for one channel.
pub struct ImetDecoder {
    tone: ToneDemod,
    uart: Uart,
    packets: Packetizer,
    ptu: Option<(Ptu, u64)>,
    /// XDATA packets since the last GPS report.
    xdata: Vec<crate::xdata::XdataPacket>,
    samples: u64,
    rate: f64,
    /// Date used to complete the GPS time of day (normally today).
    pub date: Option<NaiveDate>,
    /// Every CRC-checked packet, when set (fixture dumps).
    pub tap: Option<Vec<Vec<u8>>>,
}

impl ImetDecoder {
    pub fn new(rate: f64) -> Self {
        Self {
            tone: ToneDemod::new(rate),
            uart: Uart::new(rate),
            packets: Packetizer::default(),
            ptu: None,
            xdata: Vec::new(),
            samples: 0,
            rate,
            date: None,
            tap: None,
        }
    }

    /// Feed FM discriminator samples; returns a report per GPS packet.
    pub fn process(&mut self, freq: &[f32]) -> Vec<SondeReport> {
        let mut pk = Vec::new();
        let mut out = Vec::new();
        for &x in freq {
            self.samples += 1;
            let v = self.tone.step(x);
            if let Some(b) = self.uart.step(v) {
                self.packets.push(b, &mut pk);
            }
            for p in pk.drain(..) {
                if let Some(tap) = &mut self.tap {
                    tap.push(p.clone());
                }
                out.extend(self.handle_packet(&p));
            }
        }
        out
    }

    /// Handle one CRC-checked packet.
    pub fn handle_packet(&mut self, p: &[u8]) -> Option<SondeReport> {
        match p[1] {
            0x01 | 0x04 => {
                self.ptu = Some((parse_ptu(p), self.samples));
                None
            }
            0x02 | 0x05 => {
                // Keep buffered XDATA for the next good fix if this one fails.
                let r = self.gps_report(p)?;
                let mut x = std::mem::take(&mut self.xdata);
                for o in x.iter_mut().filter_map(|p| p.ozone.as_mut()) {
                    o.mixing_ratio_ppbv = r
                        .pressure_hpa
                        .and_then(|hpa| {
                            crate::xdata::ozone_mixing_ratio_ppbv(o.partial_pressure_mpa, hpa)
                        })
                        .map(|v| (v * 100.0).round() / 100.0);
                }
                Some(SondeReport { xdata: x, ..r })
            }
            0x03 => {
                if let Some(x) = xdata_packet(p) {
                    if self.xdata.len() < 8 {
                        self.xdata.push(x);
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn gps_report(&self, p: &[u8]) -> Option<SondeReport> {
        let lat = f32_le(&p[2..]);
        let lon = f32_le(&p[6..]);
        let alt = u16::from_le_bytes([p[10], p[11]]) as f64 - 5000.0;
        let sats = p[12] as u32;
        let enhanced = p[1] == 0x05;
        let tpos = if enhanced { 25 } else { 13 };
        let tod = NaiveTime::from_hms_opt(p[tpos] as u32, p[tpos + 1] as u32, p[tpos + 2] as u32)?;
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            return None;
        }
        let (speed, course, climb) = if enhanced {
            let (ve, vn, vu) = (f32_le(&p[13..]), f32_le(&p[17..]), f32_le(&p[21..]));
            let mut c = ve.atan2(vn).to_degrees();
            if c < 0.0 {
                c += 360.0;
            }
            (Some(ve.hypot(vn)), Some(c), Some(vu))
        } else {
            (None, None, None)
        };
        let when = match self.date {
            Some(d) => Utc.from_utc_datetime(&d.and_time(tod)),
            None => nearest_day(tod, Utc::now()),
        };
        // PTU from the last few seconds goes with this position.
        let ptu = self
            .ptu
            .as_ref()
            .filter(|(_, at)| (self.samples - at) as f64 <= 3.0 * self.rate)
            .map(|(p, _)| p);
        Some(SondeReport {
            kind: "imet4",
            subtype: Some("iMet-4".into()),
            frame_num: ptu.map(|p| p.number as u32),
            gps_pos: (sats > 0).then_some(GpsFix {
                lat,
                lon,
                alt_m: alt,
                speed_ms: speed,
                course_deg: course,
                climb_ms: climb,
                num_sv: Some(sats),
                alt_ref: Some("msl"),
            }),
            datetime: Some(when),
            battery_v: ptu.map(|p| p.battery_v),
            temp_c: ptu.map(|p| p.temp_c),
            humidity_pct: ptu.map(|p| p.humidity_pct),
            pressure_hpa: ptu.map(|p| p.pressure_hpa).filter(|p| *p > 0.0),
            extra: Some(json!({
                "time_of_day": tod.format("%H:%M:%S").to_string(),
                "internal_temps_c": ptu.and_then(|p| p.internal_temps),
            })),
            crc_ok: true,
            raw: p.to_vec(),
            ..Default::default()
        })
    }
}

/// An extra-data packet (`01 03 N <instrument type> <number> <fields> CRC`)
/// as the shared XDATA packet, with the fields as hex (auto_rx's form).
pub fn xdata_packet(p: &[u8]) -> Option<crate::xdata::XdataPacket> {
    let n = *p.get(2)? as usize;
    let body = p.get(3..3 + n)?;
    let (&id, rest) = body.split_first()?;
    let (&number, fields) = rest.split_first()?;
    let raw: String = fields.iter().map(|b| format!("{b:02X}")).collect();
    let ozone = (id == 0x01)
        .then(|| crate::xdata::ecc_from_bytes(fields))
        .flatten();
    Some(crate::xdata::XdataPacket {
        instrument_id: id,
        instrument: crate::xdata::instrument_name(id).map(str::to_string),
        chain: number,
        raw,
        ozone,
        oif411_id: None,
        cfh: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdata_ecc_packet() {
        // 01 03 08 | ECC #1: 2.500 uA, 21.30 C, 85 mA, 14.0 V | CRC
        let mut p = vec![
            0x01, 0x03, 0x08, 0x01, 0x01, 0x09, 0xC4, 0x08, 0x52, 0x55, 0x8C,
        ];
        let c = crc16(&p);
        p.extend(c.to_be_bytes());
        let x = xdata_packet(&p).unwrap();
        assert_eq!(x.instrument.as_deref(), Some("ECC"));
        assert_eq!(x.raw, "09C40852558C");
        let o = x.ozone.unwrap();
        assert!((o.cell_current_ua - 2.5).abs() < 1e-9 && (o.pump_temp_c - 21.3).abs() < 1e-9);
        let mut d = ImetDecoder::new(48_000.0);
        assert!(d.handle_packet(&p).is_none());
        assert_eq!(d.xdata.len(), 1);
    }

    #[test]
    fn crc_matches_aug_ccitt_check_value() {
        // CRC-16/AUG-CCITT (poly 0x1021, init 0x1D0F): check value 0xE5CC.
        assert_eq!(crc16(b"123456789"), 0xE5CC);
    }

    #[test]
    fn uart_and_tones_roundtrip_a_packet() {
        // Bell 202 AFSK of a PTU packet, as FM audio (the discriminator
        // output is the audio scaled by the deviation).
        let rate = 48_000.0;
        let mut body = vec![
            0x01, 0x01, 0x34, 0x12, 0x10, 0x27, 0x00, 0xD0, 0x07, 0x88, 0x13, 0x3C,
        ];
        let c = crc16(&body);
        body.extend_from_slice(&c.to_be_bytes());
        let mut bits = vec![1u8; 30];
        for &b in &body {
            bits.push(0);
            bits.extend((0..8).map(|i| (b >> i) & 1));
            bits.push(1);
        }
        bits.extend([1u8; 30]);
        let spb = rate / BAUD;
        let mut phase = 0f32;
        let mut audio = Vec::new();
        for i in 0..(bits.len() as f64 * spb) as usize {
            let bit = bits[(i as f64 / spb) as usize];
            let hz = if bit == 1 { MARK_HZ } else { SPACE_HZ };
            phase += TAU * hz / rate as f32;
            audio.push(0.3 * phase.sin());
        }
        let mut d = ImetDecoder::new(rate);
        d.tap = Some(Vec::new());
        d.process(&audio);
        assert_eq!(d.tap.unwrap(), vec![body.clone()]);
        let ptu = parse_ptu(&body);
        assert_eq!(ptu.number, 0x1234);
        assert_eq!(ptu.pressure_hpa, 100.0);
        assert_eq!(ptu.temp_c, 20.0);
        assert_eq!(ptu.humidity_pct, 50.0);
        assert_eq!(ptu.battery_v, 6.0);
    }
}
