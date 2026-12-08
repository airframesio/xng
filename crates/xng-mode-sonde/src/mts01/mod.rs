//! Meteosis MTS01 radiosondes.
//!
//! Air interface: 2-FSK at 1200 bit/s, NRZ, bytes MSB first. A frame is the
//! preamble `AA AA`, the sync `B4 2B`, one byte (`80`), 128 bytes of ASCII
//! text and a CRC-16 over the text: polynomial 0x8005, MSB first, initial
//! value 0xFFFF, the result bit-reversed and sent little-endian.
//!
//! The text is comma-separated: id, (unknown), frame counter,
//! `YYMMDDhhmmss` (UTC), battery mV, latitude, longitude, altitude (m above
//! mean sea level), heading (°), speed (m/s), satellites used, two
//! temperature readings (the sensor's resistance in kΩ; both carry the same
//! value) and a raw humidity reading, padded with NULs.
//!
//! The sonde sends no calibration, so temperature comes from the standard
//! NTC thermistor equation with the average parameters found from earlier
//! flights (B = 3000 K, 15 kΩ at 0 °C), as other receivers use.

use crate::fsk::{bits_from_str, hamming_to_pattern, SymbolSlicer};
use crate::report::{GpsFix, SondeReport};
use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};
use serde_json::json;

/// Symbols per second.
pub const BAUD: f64 = 1200.0;
/// `AA AA B4 2B`, one bit per character.
pub const RAW_HEADER: &str = "10101010101010101011010000101011";
const HEADER_TOL: u32 = 2;
/// Bytes after the header: the `80` byte, the text and the CRC.
pub const FRAME_LEN: usize = 1 + TEXT_LEN + 2;
const TEXT_LEN: usize = 128;

/// The frame's CRC-16 as sent (see the module docs).
pub fn crc16(bytes: &[u8]) -> u16 {
    let mut r = 0xFFFFu16;
    for &b in bytes {
        r ^= (b as u16) << 8;
        for _ in 0..8 {
            r = if r & 0x8000 != 0 {
                (r << 1) ^ 0x8005
            } else {
                r << 1
            };
        }
    }
    r.reverse_bits()
}

/// NTC thermistor B value (K).
const NTC_B: f64 = 3000.0;
/// NTC resistance at 0 °C (kΩ).
const NTC_R0: f64 = 15.0;

/// Air temperature (°C) from the thermistor's resistance in kΩ, or `None`
/// for a reading outside what a sonde can see.
pub fn temperature_c(r_kohm: f64) -> Option<f64> {
    if !(r_kohm > 0.0 && r_kohm.is_finite()) {
        return None;
    }
    let t0 = 273.15;
    let t = 1.0 / (1.0 / t0 + (r_kohm / NTC_R0).ln() / NTC_B) - t0;
    (-100.0..=60.0).contains(&t).then_some(t)
}

/// True when the frame (from the byte after the sync) passes the CRC.
pub fn frame_ok(f: &[u8]) -> bool {
    f.len() >= FRAME_LEN
        && crc16(&f[1..1 + TEXT_LEN]) == u16::from_le_bytes([f[1 + TEXT_LEN], f[2 + TEXT_LEN]])
}

/// Decode a CRC-checked frame.
pub fn decode(f: &[u8]) -> Option<SondeReport> {
    if !frame_ok(f) {
        return None;
    }
    let text = &f[1..1 + TEXT_LEN];
    let end = text.iter().position(|&b| b == 0).unwrap_or(TEXT_LEN);
    let text = std::str::from_utf8(&text[..end]).ok()?;
    let fields: Vec<&str> = text.split(',').map(str::trim).collect();
    let num = |i: usize| fields.get(i).and_then(|s| s.parse::<f64>().ok());
    let id = fields.first().filter(|s| !s.is_empty())?.to_string();
    let dt = fields
        .get(3)
        .filter(|s| s.len() == 12 && s.bytes().all(|b| b.is_ascii_digit()))?;
    let n = |a: usize| dt[a..a + 2].parse::<u32>().unwrap();
    let date = NaiveDate::from_ymd_opt(2000 + n(0) as i32, n(2), n(4))?;
    let tod = NaiveTime::from_hms_opt(n(6), n(8), n(10))?;
    let (lat, lon, alt) = (num(5)?, num(6)?, num(7)?);
    let gps_ok = (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
        && (lat != 0.0 || lon != 0.0)
        && (-500.0..=60_000.0).contains(&alt);
    Some(SondeReport {
        kind: "mts01",
        serial: Some(id),
        subtype: Some("MTS01".into()),
        frame_num: num(2).map(|v| v as u32),
        gps_pos: gps_ok.then(|| GpsFix {
            lat,
            lon,
            alt_m: alt,
            speed_ms: num(9),
            course_deg: num(8),
            num_sv: num(10)
                .filter(|n| (0.0..=64.0).contains(n))
                .map(|n| n as u32),
            alt_ref: Some("msl"),
            ..Default::default()
        }),
        datetime: Some(Utc.from_utc_datetime(&date.and_time(tod))),
        battery_v: num(4)
            .map(|mv| mv / 1000.0)
            .filter(|v| (0.5..20.0).contains(v)),
        temp_c: num(11).and_then(temperature_c),
        extra: Some(json!({
            "raw_temp": [num(11), num(12)],
            "raw_humidity": num(13),
        })),
        crc_ok: true,
        raw: f[..FRAME_LEN].to_vec(),
        ..Default::default()
    })
}

/// Streaming MTS01 decoder.
///
/// Headers are found on symbols from a [`SymbolSlicer`], but the frame is
/// sliced again from the samples: the text is padded with about 300 bits
/// of NULs, long enough for a tracking loop to lose the symbol phase (and
/// a running DC removal to drift) before the CRC. Each frame instead gets
/// its center level from its own samples and the symbol period and phase
/// from a fit to all of its transitions.
pub struct Mts01Decoder {
    slicer: SymbolSlicer,
    sps: f64,
    header: Vec<u8>,
    window: Vec<f32>,
    /// Recent raw samples, enough to reach back over a header.
    history: std::collections::VecDeque<f32>,
    soft: Vec<f32>,
    /// Raw samples from a header's start, with its polarity.
    captures: Vec<(Vec<f32>, bool)>,
    seen: u64,
    hold_until: u64,
    /// Every CRC-checked frame, when set (fixture dumps).
    pub tap: Option<Vec<Vec<u8>>>,
}

impl Mts01Decoder {
    pub fn new(rate: f64) -> Self {
        Self {
            slicer: SymbolSlicer::new(rate, BAUD),
            sps: rate / BAUD,
            header: bits_from_str(RAW_HEADER),
            window: Vec::new(),
            history: Default::default(),
            soft: Vec::new(),
            captures: Vec::new(),
            seen: 0,
            hold_until: 0,
            tap: None,
        }
    }

    /// Feed tone samples (positive = high tone, from a tone detector or a
    /// discriminator; an offset is fine); returns a report per CRC-checked
    /// frame.
    pub fn process(&mut self, samples: &[f32]) -> Vec<SondeReport> {
        let mut out = Vec::new();
        let hl = self.header.len();
        let head_samples = ((hl + 8) as f64 * self.sps) as usize + 256;
        // Room for the +0.5 % slow clock that `slice` searches.
        let need = ((hl + 8 * FRAME_LEN + 8) as f64 * self.sps * 1.01) as usize;
        for chunk in samples.chunks(256) {
            for &x in chunk {
                if self.history.len() == head_samples {
                    self.history.pop_front();
                }
                self.history.push_back(x);
                let mut done = Vec::new();
                self.captures.retain_mut(|(buf, inv)| {
                    buf.push(x);
                    if buf.len() == need {
                        done.push((std::mem::take(buf), *inv));
                        false
                    } else {
                        true
                    }
                });
                for (buf, inv) in done {
                    let Some(f) = self.slice(&buf, inv) else {
                        continue;
                    };
                    if let Some(tap) = &mut self.tap {
                        tap.push(f.clone());
                    }
                    out.extend(decode(&f));
                }
            }
            // Symbols for the header search. A header found here ended
            // within the last chunk; the capture starts from the history,
            // which ends at the chunk's end, so it covers the header.
            self.soft.clear();
            self.slicer.process(chunk, &mut self.soft);
            for i in 0..self.soft.len() {
                let s = self.soft[i];
                self.seen += 1;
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
                    // Start one header plus the symbols since back.
                    let back = ((hl + self.soft.len() - i + 4) as f64 * self.sps) as usize;
                    let n = self.history.len();
                    let from = n.saturating_sub(back.min(n));
                    let mut buf = Vec::with_capacity(need);
                    buf.extend(self.history.range(from..));
                    self.captures.push((buf, di < d));
                    self.hold_until = self.seen + hl as u64;
                }
            }
        }
        out
    }

    /// Slice one captured frame: find the header in the samples, then the
    /// symbol timing from the transitions, then the bytes.
    fn slice(&self, buf: &[f32], inv: bool) -> Option<Vec<u8>> {
        let sps = self.sps;
        // Light smoothing (quarter symbol) for the transition search.
        let w = ((sps / 4.0) as usize).max(1);
        let mut sm = Vec::with_capacity(buf.len());
        let mut acc = 0.0f32;
        for i in 0..buf.len() {
            acc += buf[i];
            if i >= w {
                acc -= buf[i - w];
            }
            sm.push(acc / w.min(i + 1) as f32);
        }
        // Center: the middle of the tone levels over the frame (the header
        // and text are close to balanced; percentiles ignore the NULs).
        let mut sorted = sm.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let lo = sorted[sorted.len() / 20];
        let hi = sorted[sorted.len() * 19 / 20];
        let center = (lo + hi) / 2.0;
        // Transition times (sample index, corrected for the smoothing delay).
        let delay = (w as f64 - 1.0) / 2.0;
        let mut trans = Vec::new();
        for i in 1..sm.len() {
            if (sm[i] >= center) != (sm[i - 1] >= center) {
                trans.push(i as f64 - 0.5 - delay);
            }
        }
        if trans.len() < 100 {
            return None;
        }
        // Symbol period and phase: maximize the transitions' agreement
        // with a grid, period within ±0.5 %.
        let mut best = (0.0, sps, 0.0);
        let steps = 200;
        for k in 0..=steps {
            let p = sps * (0.995 + 0.01 * k as f64 / steps as f64);
            let (mut re, mut im) = (0.0, 0.0);
            for &t in &trans {
                let a = std::f64::consts::TAU * t / p;
                re += a.cos();
                im += a.sin();
            }
            let m = re.hypot(im);
            if m > best.0 {
                best = (m, p, im.atan2(re));
            }
        }
        let (_, p, ph) = best;
        // Transitions sit at phase ph: symbol centers half a period later.
        let t0 = (ph / std::f64::consts::TAU) * p + p / 2.0;
        let t0 = t0.rem_euclid(p);
        let level = |t: f64| -> f32 {
            let a = (t - p * 0.3).max(0.0) as usize;
            let b = ((t + p * 0.3) as usize).min(buf.len() - 1);
            if a >= b {
                return 0.0;
            }
            buf[a..=b].iter().sum::<f32>() / (b - a + 1) as f32 - center
        };
        // Find the header among the first symbols.
        let nsym = ((buf.len() as f64 - t0) / p) as usize;
        let soft: Vec<f32> = (0..nsym)
            .map(|k| level(t0 + k as f64 * p) * if inv { -1.0 } else { 1.0 })
            .collect();
        let hl = self.header.len();
        let start = (0..soft.len().saturating_sub(hl).min(3 * hl))
            .min_by_key(|&s| hamming_to_pattern(&soft[s..s + hl], &self.header, false))?;
        if hamming_to_pattern(&soft[start..start + hl], &self.header, false) > HEADER_TOL {
            return None;
        }
        let bits = &soft[start + hl..];
        if bits.len() < 8 * FRAME_LEN {
            return None;
        }
        let f: Vec<u8> = bits[..8 * FRAME_LEN]
            .chunks_exact(8)
            .map(|c| c.iter().fold(0u8, |v, &x| (v << 1) | (x >= 0.0) as u8))
            .collect();
        frame_ok(&f).then_some(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_its_reflected_form() {
        // Bit-reversing the MSB-first register gives CRC-16/MODBUS on
        // bit-reversed input bytes.
        let data = b"123456789";
        let rev: Vec<u8> = data.iter().map(|b| b.reverse_bits()).collect();
        assert_eq!(crc16(&rev), 0x4B37);
    }

    /// A frame sent 0.2 % slow with a carrier offset still decodes: across
    /// the NUL padding a free-running symbol clock would slip half a bit
    /// (the carrier offset stays in the samples).
    #[test]
    fn frame_with_rate_error_and_offset_decodes() {
        let text = b"10010365,3,1251,221110201227,4800,40.923183,29.302128,125,0.0,0.0,9,7.25,7.25,242.93,5,3,1,0";
        let mut f = vec![0x80u8];
        f.extend_from_slice(text);
        f.resize(1 + TEXT_LEN, 0);
        let crc = crc16(&f[1..]);
        f.extend_from_slice(&crc.to_le_bytes());
        let mut bits: Vec<u8> = Vec::new();
        for b in [0xAAu8, 0xAA, 0xAA, 0xAA, 0xB4, 0x2B]
            .iter()
            .chain(&f)
            .chain(&[0u8; 8])
        {
            bits.extend((0..8).rev().map(|i| (b >> i) & 1));
        }
        let rate = 96_000.0;
        let sps = rate / (BAUD * 0.998);
        let n = (bits.len() as f64 * sps) as usize;
        // Quiet carrier, then the frame; tones ±0.04 rad/sample around 0.01.
        let mut raw = vec![0.01f32; 4000];
        raw.extend((0..n).map(|i| {
            let b = bits[((i as f64) / sps) as usize];
            0.01 + if b == 1 { 0.04 } else { -0.04 }
        }));
        raw.extend(vec![0.01f32; 4000]);
        let mut d = Mts01Decoder::new(rate);
        let rs = d.process(&raw);
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0].raw, f);
    }

    #[test]
    fn text_frame_decodes() {
        let text =
            b"M2010123,1,42,230115123456,4120,45.123456,9.654321,1234.5,270.0,6.5,0,1500,1500,800";
        let mut f = vec![0x80u8];
        f.extend_from_slice(text);
        f.resize(1 + TEXT_LEN, 0);
        let crc = crc16(&f[1..]);
        f.extend_from_slice(&crc.to_le_bytes());
        let r = decode(&f).unwrap();
        assert_eq!(r.serial.as_deref(), Some("M2010123"));
        assert_eq!(r.frame_num, Some(42));
        assert_eq!(
            r.datetime,
            Utc.with_ymd_and_hms(2023, 1, 15, 12, 34, 56).single()
        );
        let g = r.gps_pos.unwrap();
        assert_eq!((g.lat, g.lon, g.alt_m), (45.123456, 9.654321, 1234.5));
        assert_eq!((g.course_deg, g.speed_ms), (Some(270.0), Some(6.5)));
        assert_eq!(r.battery_v, Some(4.12));
        f[10] ^= 1;
        assert!(decode(&f).is_none());
    }

    /// A frame from the radiosonde_auto_rx sample (on the ground near
    /// Istanbul, November 2022 evening): 7.25 kΩ is about 19.4 °C, 1500 kΩ about -80.7 °C.
    #[test]
    fn real_frame_temperature_and_satellites() {
        let text = b"10010365,3,1251,221110201227,4800,40.923183,29.302128,125,0.0,0.0,9,7.25,7.25,242.93,5,3,1,0";
        let mut f = vec![0x80u8];
        f.extend_from_slice(text);
        f.resize(1 + TEXT_LEN, 0);
        let crc = crc16(&f[1..]);
        f.extend_from_slice(&crc.to_le_bytes());
        let r = decode(&f).unwrap();
        let t = r.temp_c.unwrap();
        assert!((t - 19.36).abs() < 0.05, "{t}");
        assert_eq!(r.gps_pos.unwrap().num_sv, Some(9));
        // 15 kΩ is 0 °C by definition; nonsense readings give none.
        assert!(temperature_c(15.0).unwrap().abs() < 1e-9);
        assert_eq!(temperature_c(0.0), None);
        assert!((temperature_c(1500.0).unwrap() + 80.70).abs() < 0.01);
        assert_eq!(temperature_c(1.0e7), None);
    }
}
