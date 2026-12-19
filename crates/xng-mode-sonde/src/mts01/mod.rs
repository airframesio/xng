//! Meteosis MTS01 radiosondes.
//!
//! Air interface: 2-FSK at 1200 bit/s, NRZ, bytes MSB first. A frame is the
//! preamble `AA AA`, the sync `B4 2B`, one byte (`80`), 128 bytes of ASCII
//! text and a CRC-16 over the text: polynomial 0x8005, MSB first, initial
//! value 0xFFFF, the result bit-reversed and sent little-endian.
//!
//! The text is comma-separated, padded with NULs:
//!
//! | field | value |
//! |---|---|
//! | 0 | id |
//! | 1 | unknown (always 3 in the recording) |
//! | 2 | frame counter |
//! | 3 | `YYMMDDhhmmss` (UTC) |
//! | 4 | battery mV |
//! | 5, 6, 7 | latitude, longitude, altitude (m above mean sea level) |
//! | 8, 9 | heading (°), speed (m/s) |
//! | 10 | satellites used (ra-firmware) |
//! | 11, 12 | two raw temperature readings (thermistor kΩ) |
//! | 13 | raw humidity reading |
//! | 14, 15, 16 | satellites used per GNSS system: they add up to field 10 in every frame of the recording; which system is which is not known |
//! | 17 | "inner temperature" in ra-firmware; 0 throughout the recording |
//!
//! No decoder converts the humidity reading (auto_rx, rs1729 and ra-firmware
//! leave it raw), and the only recording is from the ground, so there is
//! nothing to calibrate it against: it is reported raw.

use crate::fsk::{bits_from_str, hamming_to_pattern, SymbolSlicer};
use crate::report::{GpsFix, SondeReport};
use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};
use serde_json::json;

/// Symbols per second.
pub const BAUD: f64 = 1200.0;
/// `AA AA B4 2B`, one bit per character.
pub const RAW_HEADER: &str = "10101010101010101011010000101011";
const HEADER_TOL: u32 = 2;
/// Normalized correlation with the header's waveform that starts a capture.
const HEADER_MATCH: f32 = 0.6;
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
    let sats = |i: usize| {
        fields
            .get(i)
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&n| n < 64)
    };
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
            num_sv: sats(10),
            alt_ref: Some("msl"),
            ..Default::default()
        }),
        datetime: Some(Utc.from_utc_datetime(&date.and_time(tod))),
        battery_v: num(4)
            .map(|mv| mv / 1000.0)
            .filter(|v| (0.5..20.0).contains(v)),
        temp_c: num(11).or(num(12)).and_then(thermistor_c),
        extra: Some(json!({
            "raw_temp": [num(11), num(12)],
            "raw_humidity": num(13),
            "sats_by_system": ([14, 15, 16].map(sats)),
        })),
        crc_ok: true,
        raw: f[..FRAME_LEN].to_vec(),
        ..Default::default()
    })
}

/// Air temperature (°C) from the raw thermistor reading, which is its
/// resistance in kΩ: the beta equation 1/T = 1/T0 + ln(R/R0)/B with
/// R0 = 15 kΩ at T0 = 0 °C and B = 3000 K, the constants auto_rx uses
/// (rs1729 `mts01mod.c`). The sonde's own calibration is not published,
/// so this is an estimate, like auto_rx's.
pub fn thermistor_c(r_kohm: f64) -> Option<f64> {
    const R0: f64 = 15.0;
    const T0: f64 = 273.15;
    const B: f64 = 3000.0;
    if !(r_kohm > 0.0 && r_kohm.is_finite()) {
        return None;
    }
    let t = 1.0 / (1.0 / T0 + (r_kohm / R0).ln() / B) - T0;
    (-100.0..=60.0).contains(&t).then_some(t)
}

/// Streaming MTS01 decoder.
///
/// Headers are found on symbols from a [`SymbolSlicer`] and by matching
/// the header's waveform against the samples (which still finds it when
/// the slicer's clock has drifted over the gap between bursts), but the frame is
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
    /// The header as ±1 per sample, for the waveform match.
    template: Vec<f32>,
    /// Samples fed so far, and where the last capture started.
    fed: u64,
    last_capture: Option<u64>,
    /// Best waveform match so far (correlation, sample), started when one
    /// passes [`HEADER_MATCH`] and taken a header length after its peak.
    peak: Option<(f32, u64)>,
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
            template: {
                let sps = rate / BAUD;
                let bits = bits_from_str(RAW_HEADER);
                let n = (bits.len() as f64 * sps).round() as usize;
                (0..n)
                    .map(|j| {
                        if bits[((j as f64 / sps) as usize).min(bits.len() - 1)] == 1 {
                            1.0
                        } else {
                            -1.0
                        }
                    })
                    .collect()
            },
            fed: 0,
            last_capture: None,
            peak: None,
            tap: None,
        }
    }

    /// Normalized correlation of the newest samples with the header's
    /// waveform (−1 to 1; negative for the inverted header).
    fn header_match(&self) -> f32 {
        let n = self.template.len();
        let h = self.history.len();
        if h < n {
            return 0.0;
        }
        let (mut sx, mut sxx, mut stx, mut st) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for (j, &x) in self.history.range(h - n..).enumerate() {
            let t = self.template[j];
            sx += x;
            sxx += x * x;
            stx += t * x;
            st += t;
        }
        let nf = n as f32;
        let m = sx / nf;
        let vx = sxx - nf * m * m;
        let vt = nf - st * st / nf;
        if vx <= 0.0 || vt <= 0.0 {
            return 0.0;
        }
        (stx - m * st) / (vx * vt).sqrt()
    }

    /// Start a capture `back` samples before the newest, unless one
    /// started within a header of it.
    fn start_capture(&mut self, back: usize, inv: bool, need: usize) {
        let n = self.history.len();
        let back = back.min(n);
        let start = self.fed - back as u64;
        let gap = self.template.len() as u64;
        if self.last_capture.is_some_and(|l| start.abs_diff(l) < gap) {
            return;
        }
        self.last_capture = Some(start);
        let mut buf = Vec::with_capacity(need);
        buf.extend(self.history.range(n - back..));
        self.captures.push((buf, inv));
    }

    /// Feed tone samples (positive = high tone, from a tone detector or a
    /// discriminator; an offset is fine); returns a report per CRC-checked
    /// frame.
    pub fn process(&mut self, samples: &[f32]) -> Vec<SondeReport> {
        let mut out = Vec::new();
        let hl = self.header.len();
        // Two headers and a margin: the waveform match starts its capture
        // a header after the header's end.
        let head_samples = ((2 * hl + 8) as f64 * self.sps) as usize + 256;
        // Room for the +0.5 % slow clock that `slice` searches.
        let need = ((hl + 8 * FRAME_LEN + 8) as f64 * self.sps * 1.01) as usize;
        for chunk in samples.chunks(256) {
            for &x in chunk {
                if self.history.len() == head_samples {
                    self.history.pop_front();
                }
                self.history.push_back(x);
                self.fed += 1;
                // The waveform match peaks where the header ends (the
                // preamble's alternation also matches it, less well, a few
                // symbols early): the capture waits a header past the peak.
                let r = self.header_match();
                if r.abs() >= HEADER_MATCH && self.peak.is_none_or(|(p, _)| r.abs() > p.abs()) {
                    self.peak = Some((r, self.fed));
                }
                if let Some((p, at)) = self.peak {
                    let len = self.template.len() as u64;
                    if self.fed - at >= len {
                        self.peak = None;
                        let back = (self.fed - at + len) as usize + (4.0 * self.sps) as usize;
                        self.start_capture(back, p < 0.0, need);
                    }
                }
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
                    self.start_capture(back, di < d, need);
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
        let bits = &bits[..8 * FRAME_LEN];
        let mut f = pack(bits.iter().map(|&x| x >= 0.0));
        if !frame_ok(&f) {
            f = repair(bits)?;
        }
        // The CRC leaves out the first byte, which is always 0x80: report
        // it as sent, so a frame read twice is the same frame.
        f[0] = 0x80;
        Some(f)
    }
}

/// Bytes from MSB-first bits.
fn pack(bits: impl Iterator<Item = bool>) -> Vec<u8> {
    let bits: Vec<bool> = bits.collect();
    bits.chunks(8)
        .map(|c| c.iter().fold(0u8, |v, &b| (v << 1) | b as u8))
        .collect()
}

/// Weakest free bits tried, one and two at a time, after the known bits
/// are set.
const REPAIR_BITS: usize = 10;

/// Repair a frame that fails its CRC from what is known about it: the
/// first byte is 0x80, the text is ASCII (top bit clear), and after it the
/// frame is padded with NULs to the CRC (the samples also carry a stray
/// `0` there). Past the text a byte that reads as a NUL with a few weak
/// one bits is set to NUL; then the weakest of the other bits are flipped,
/// one or two at a time, until the CRC checks with a printable text. A few
/// ends of the text are tried, where the hard bytes turn from text to
/// (noisy) NULs.
fn repair(soft: &[f32]) -> Option<Vec<u8>> {
    let hard = pack(soft.iter().map(|&x| x >= 0.0));
    let ones = |i: usize| hard.get(1 + i).map_or(0, |b| (b & 0x7f).count_ones());
    let ends: Vec<usize> = (16..TEXT_LEN)
        .filter(|&l| {
            ones(l - 1) >= 2 && ones(l) <= 1 && (l..TEXT_LEN).filter(|&i| ones(i) >= 2).count() <= 4
        })
        .take(3)
        .collect();
    // A typical bit's strength; a NUL whose one bits are weaker than this
    // in sum is taken as a NUL.
    let mut mags: Vec<f32> = soft.iter().map(|x| x.abs()).collect();
    mags.sort_by(|a, b| a.total_cmp(b));
    let typical = mags[mags.len() / 2];
    for len in ends {
        // Known bits forced; `free` lists the others by index.
        let mut bits: Vec<bool> = soft.iter().map(|&x| x >= 0.0).collect();
        let mut free = Vec::new();
        for byte in 0..FRAME_LEN {
            let r = byte * 8..byte * 8 + 8;
            if byte == 0 {
                for (k, i) in r.enumerate() {
                    bits[i] = k == 0;
                }
                continue;
            }
            if byte > TEXT_LEN {
                free.extend(r);
                continue;
            }
            bits[r.start] = false;
            let padding = byte > len;
            let to_nul: f32 = r
                .clone()
                .skip(1)
                .filter(|&i| bits[i])
                .map(|i| soft[i].abs())
                .sum();
            if padding && to_nul < 0.8 * typical {
                for i in r {
                    bits[i] = false;
                }
            } else {
                free.extend(r.skip(1));
            }
        }
        free.sort_by(|&a, &b| soft[a].abs().total_cmp(&soft[b].abs()));
        free.truncate(REPAIR_BITS);
        let printable = |c: u8| (0x20..0x7f).contains(&c);
        let ok = |f: &[u8]| {
            frame_ok(f)
                && f[1..=len].iter().all(|&c| printable(c))
                && f[len + 1..=TEXT_LEN]
                    .iter()
                    .all(|&c| c == 0 || printable(c))
        };
        let mut best: Option<(f32, Vec<u8>)> = None;
        let mut consider = |flips: &[usize], bits: &mut Vec<bool>| {
            for &i in flips {
                bits[i] = !bits[i];
            }
            let f = pack(bits.iter().copied());
            for &i in flips {
                bits[i] = !bits[i];
            }
            if ok(&f) {
                let cost: f32 = flips.iter().map(|&i| soft[i].abs()).sum();
                if best.as_ref().is_none_or(|(c, _)| cost < *c) {
                    best = Some((cost, f));
                }
            }
        };
        consider(&[], &mut bits);
        for a in 0..free.len() {
            consider(&[free[a]], &mut bits);
            for b in a + 1..free.len() {
                consider(&[free[a], free[b]], &mut bits);
            }
        }
        if let Some((_, f)) = best {
            return Some(f);
        }
    }
    None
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
    fn thermistor_matches_auto_rx() {
        // auto_rx reports 19.4 C for the raw 7.25 of its MTS01 sample.
        let t = thermistor_c(7.25).unwrap();
        assert!((t - 19.4).abs() < 0.05, "{t}");
        assert!((thermistor_c(15.0).unwrap()).abs() < 1e-9);
        assert_eq!(thermistor_c(0.0), None);
        assert_eq!(thermistor_c(-3.0), None);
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
        let t = r.temp_c.unwrap();
        assert!((t - -80.7).abs() < 0.05, "{t}");
        f[10] ^= 1;
        assert!(decode(&f).is_none());
    }

    /// A frame as the sample sends it: text, a NUL, a stray `0`, NULs.
    fn sample_frame() -> Vec<u8> {
        let text = b"10010365,3,1251,221110201227,4800,40.923183,29.302128,125,0.0,0.0,9,7.25,7.25,242.93,5,3,1,0\x000";
        let mut f = vec![0x80u8];
        f.extend_from_slice(text);
        f.resize(1 + TEXT_LEN, 0);
        let crc = crc16(&f[1..]);
        f.extend_from_slice(&crc.to_le_bytes());
        f
    }

    fn soft_of(f: &[u8]) -> Vec<f32> {
        f.iter()
            .flat_map(|b| {
                (0..8)
                    .rev()
                    .map(move |k| if b >> k & 1 == 1 { 1.0 } else { -1.0 })
            })
            .collect()
    }

    #[test]
    fn repair_uses_the_known_bits_and_the_weakest_others() {
        let f = sample_frame();
        assert!(frame_ok(&f));
        let mut soft = soft_of(&f);
        // Wrong, weakly: a NUL's bit, a text byte's top bit, the first
        // byte, a text bit and a CRC bit.
        for i in [8 * 110 + 3, 8 * 20, 2, 8 * 30 + 5, 8 * 129 + 1] {
            soft[i] *= -0.2;
        }
        let hard = pack(soft.iter().map(|&x| x >= 0.0));
        assert!(!frame_ok(&hard));
        let mut r = repair(&soft).unwrap();
        r[0] = 0x80;
        assert_eq!(r, f);
        // Three wrong free bits are past what it tries.
        let mut soft = soft_of(&f);
        for i in [8 * 30 + 5, 8 * 60 + 6, 8 * 129 + 1] {
            soft[i] *= -0.2;
        }
        assert!(repair(&soft).is_none_or(|r| r[1..] == f[1..]));
    }
}
