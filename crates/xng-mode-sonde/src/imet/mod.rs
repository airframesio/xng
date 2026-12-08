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

/// Peak FM deviation of the sonde's audio (Hz), measured on the
/// radiosonde_auto_rx sample (about ±3.2 kHz on both tones).
pub const DEV_HZ: f32 = 3_200.0;
/// Audio phases tried for each tone.
const IQ_PHASES: usize = 16;
/// Time constant (s) of the carrier frequency estimate.
const IQ_FREQ_TAU_S: f64 = 0.5;

/// Bell 202 tone detector on the complex channel, ahead of any FM
/// discriminator: per sample, how well the last bit matches each tone's
/// FM waveform `exp(j β sin(2π f t + φ))` (β = [`DEV_HZ`] / f, carrier
/// phase unknown, audio phase φ tried in [`IQ_PHASES`] steps), mark minus
/// space. Below the discriminator's FM threshold this keeps working, about
/// 2 dB further down on the sample recording. The channel is centered
/// first on the carrier estimated from the mean phase step between
/// samples. Same timing as [`ToneDemod`]: one-bit windows.
struct IqTones {
    /// Conjugated templates: mark phases, then space phases.
    tmpl: Vec<Vec<Complex<f32>>>,
    /// Doubled ring of the last bit of centered samples.
    ring: Vec<Complex<f32>>,
    pos: usize,
    prev: Complex<f32>,
    /// Leaky mean of `x[n] * conj(x[n-1])`: its angle is the carrier
    /// offset in radians per sample.
    lag: Complex<f32>,
    alpha: f32,
    nco: f32,
}

impl IqTones {
    fn new(rate: f64) -> Self {
        let len = ((rate / BAUD).round() as usize).max(2);
        let mut tmpl = Vec::with_capacity(2 * IQ_PHASES);
        for hz in [MARK_HZ, SPACE_HZ] {
            let beta = DEV_HZ / hz;
            for k in 0..IQ_PHASES {
                let ph = TAU * k as f32 / IQ_PHASES as f32;
                tmpl.push(
                    (0..len)
                        .map(|i| {
                            let a = TAU * hz * i as f32 / rate as f32 + ph;
                            Complex::from_polar(1.0, -beta * a.sin())
                        })
                        .collect(),
                );
            }
        }
        Self {
            tmpl,
            ring: vec![Complex::new(0.0, 0.0); 2 * len],
            pos: 0,
            prev: Complex::new(0.0, 0.0),
            lag: Complex::new(0.0, 0.0),
            alpha: (1.0 / (IQ_FREQ_TAU_S * rate)) as f32,
            nco: 0.0,
        }
    }

    fn step(&mut self, x: Complex<f32>) -> f32 {
        self.lag += (x * self.prev.conj() - self.lag) * self.alpha;
        self.prev = x;
        self.nco -= self.lag.arg();
        if self.nco.abs() > std::f32::consts::PI {
            self.nco -= TAU * self.nco.signum();
        }
        let y = x * Complex::from_polar(1.0, self.nco);
        let len = self.ring.len() / 2;
        self.ring[self.pos] = y;
        self.ring[self.pos + len] = y;
        self.pos += 1;
        if self.pos == len {
            self.pos = 0;
        }
        let w = &self.ring[self.pos..self.pos + len];
        let best = |ts: &[Vec<Complex<f32>>]| {
            ts.iter()
                .map(|t| {
                    w.iter()
                        .zip(t)
                        .fold(Complex::new(0f32, 0f32), |a, (v, c)| a + v * c)
                        .norm_sqr()
                })
                .fold(0f32, f32::max)
                .sqrt()
        };
        best(&self.tmpl[..IQ_PHASES]) - best(&self.tmpl[IQ_PHASES..])
    }
}

/// UART receiver: 8N1, LSB first, idle = mark.
///
/// The sonde sends each burst of packets as back-to-back bytes, so after a
/// byte the next start edge is due exactly 10 bits after the last one.
/// While a burst lasts the receiver keeps that clock (a flywheel): an edge
/// near the expected time refines it, and when noise hides the edge the
/// byte is read at the expected time anyway. A clear mark where the start
/// bit is due ends the burst.
struct Uart {
    spb: f64,
    /// Where in a bit (from the detector's zero crossing) to sample it:
    /// half a bit for [`ToneDemod`], 0.4 for [`IqTones`] (its mark minus
    /// space crosses zero later in a tone change; measured on the sample
    /// recording, where 0.5 lost 4 % of the frames at 20 dB Eb/N0 and
    /// 0.3 broke the clean decode).
    at: f64,
    /// Samples since the start bit's leading edge, while receiving.
    t: Option<f64>,
    /// Samples since the last byte's start edge, between bytes of a burst.
    since: Option<f64>,
    bits: u16,
    nbits: u8,
    /// Tone decision at each data bit's sample point (positive = 1).
    soft: [f32; 8],
    /// Mean size of recent tone decisions.
    level: f32,
    prev: f32,
}

impl Uart {
    fn new(rate: f64) -> Self {
        Self {
            spb: rate / BAUD,
            at: 0.5,
            t: None,
            since: None,
            bits: 0,
            nbits: 0,
            soft: [0.0; 8],
            level: 0.0,
            prev: 1.0,
        }
    }

    fn start(&mut self, t: f64) {
        self.t = Some(t);
        self.since = None;
        self.bits = 0;
        self.nbits = 0;
    }

    /// One sample of tone decision; returns a byte and its data bits'
    /// tone decisions once its stop bit has been sampled. A space where
    /// the stop bit should be is usually noise on that one bit, so the
    /// byte is still returned (the packet CRC has the last word).
    fn step(&mut self, v: f32) -> Option<(u8, [f32; 8])> {
        let prev = self.prev;
        self.prev = v;
        let edge = prev > 0.0 && v <= 0.0;
        let Some(t) = self.t.as_mut() else {
            match self.since.as_mut() {
                Some(s) => {
                    *s += 1.0;
                    let late = *s - 10.0 * self.spb;
                    if edge && late >= -0.5 * self.spb {
                        // The edge is near where the clock puts it: split
                        // the difference.
                        self.start(0.5 * late);
                    } else if late >= 0.5 * self.spb {
                        // No edge: the start bit is due now. A space, or a
                        // mark too weak to trust, is read as the start bit.
                        if v <= 0.0 || v.abs() < 0.5 * self.level {
                            self.start(late);
                            self.nbits = 1;
                        } else {
                            self.since = None;
                        }
                    }
                }
                None if edge => self.start(0.0),
                None => {}
            }
            return None;
        };
        *t += 1.0;
        // Sample bit k (k = 0 the start bit, 1-8 data, 9 stop) at
        // (k + `at`) bit periods after the start edge.
        let k = self.nbits as f64;
        if *t >= (k + self.at) * self.spb {
            let t = *t;
            let bit = (v > 0.0) as u16;
            if self.nbits == 0 && bit == 1 {
                // Not a start bit after all.
                self.t = None;
                return None;
            }
            if (1..=8).contains(&self.nbits) {
                self.soft[self.nbits as usize - 1] = v;
                self.level += (v.abs() - self.level) * 0.02;
            }
            self.bits |= bit << self.nbits;
            self.nbits += 1;
            if self.nbits == 10 {
                self.t = None;
                self.since = Some(t);
                return Some((((self.bits >> 1) & 0xFF) as u8, self.soft));
            }
        }
        None
    }
}

/// Most bits [`repair`] flips.
const MAX_FLIPS: usize = 2;
/// How many of the least certain bits [`repair`] considers.
const REPAIR_BITS: usize = 12;

/// Make a packet's CRC hold by flipping at most [`MAX_FLIPS`] of its
/// [`REPAIR_BITS`] least certain bits after the id byte (the SOH and id
/// set the length, so they are taken as received). Returns the repaired
/// packet.
fn repair(p: &[u8], soft: &[[f32; 8]]) -> Option<Vec<u8>> {
    let len = p.len();
    let check = |q: &[u8]| crc16(&q[..len - 2]) == u16::from_be_bytes([q[len - 2], q[len - 1]]);
    // Byte 2 of an extra-data packet is its length: keep it too.
    let first = if p[1] == 0x03 { 3 } else { 2 };
    let mut weak: Vec<(f32, usize, u8)> = (first..len)
        .flat_map(|i| (0..8u8).map(move |b| (i, b)))
        .map(|(i, b)| (soft[i][b as usize].abs(), i, b))
        .collect();
    weak.sort_by(|a, b| a.0.total_cmp(&b.0));
    weak.truncate(REPAIR_BITS);
    let mut q = p.to_vec();
    for (a, &(_, i, b)) in weak.iter().enumerate() {
        q[i] ^= 1 << b;
        if check(&q) {
            return Some(q);
        }
        if MAX_FLIPS >= 2 {
            for &(_, j, c) in &weak[a + 1..] {
                q[j] ^= 1 << c;
                if check(&q) {
                    return Some(q);
                }
                q[j] ^= 1 << c;
            }
        }
        q[i] ^= 1 << b;
    }
    None
}

/// Find CRC-checked packets in a byte stream.
#[derive(Default)]
struct Packetizer {
    buf: Vec<u8>,
    soft: Vec<[f32; 8]>,
    /// Packets that needed [`repair`].
    repaired: u64,
}

impl Packetizer {
    fn push(&mut self, b: u8, soft: [f32; 8], out: &mut Vec<(Vec<u8>, bool)>) {
        self.buf.push(b);
        self.soft.push(soft);
        loop {
            let Some(start) = self.buf.iter().position(|&x| x == 0x01) else {
                self.buf.clear();
                self.soft.clear();
                return;
            };
            if start > 0 {
                self.buf.drain(..start);
                self.soft.drain(..start);
            }
            if self.buf.len() < 3 {
                return;
            }
            let Some(len) = packet_len(self.buf[1], self.buf[2]) else {
                self.buf.remove(0);
                self.soft.remove(0);
                continue;
            };
            if self.buf.len() < len {
                return;
            }
            let p = &self.buf[..len];
            let want = u16::from_be_bytes([p[len - 2], p[len - 1]]);
            let good = if crc16(&p[..len - 2]) == want {
                Some(p.to_vec())
            } else {
                repair(p, &self.soft[..len])
            };
            if let Some(g) = good {
                let repaired = g != self.buf[..len];
                if repaired {
                    self.repaired += 1;
                }
                out.push((g, repaired));
                self.buf.drain(..len);
                self.soft.drain(..len);
            } else {
                self.buf.remove(0);
                self.soft.remove(0);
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

/// Whether GPS packet `p` can follow GPS packet `l`: 1 to 60 s later by
/// its time of day and, when both have a fix, no further than a balloon
/// moves in that time (without a fix the receiver sends a stale or
/// garbage position).
fn gps_follows(l: &[u8], p: &[u8]) -> bool {
    let fix = |p: &[u8]| {
        let tpos = if p[1] == 0x05 { 25 } else { 13 };
        let tod = p[tpos] as i64 * 3600 + p[tpos + 1] as i64 * 60 + p[tpos + 2] as i64;
        let alt = u16::from_le_bytes([p[10], p[11]]) as f64;
        (f32_le(&p[2..]), f32_le(&p[6..]), alt, tod, p[12] > 0)
    };
    let (la, oa, aa, ta, fa) = fix(l);
    let (lb, ob, ab, tb, fb) = fix(p);
    let dt = (tb - ta).rem_euclid(86_400) as f64;
    if !(1.0..=60.0).contains(&dt) {
        return false;
    }
    if !(fa && fb) {
        return true;
    }
    let north = (lb - la) * 111_320.0;
    let east = (ob - oa) * 111_320.0 * la.to_radians().cos();
    north.hypot(east) <= 100.0 + 150.0 * dt && (ab - aa).abs() <= 100.0 + 50.0 * dt
}

/// Decoder state for one channel.
pub struct ImetDecoder {
    tone: ToneDemod,
    iq: IqTones,
    uart: Uart,
    packets: Packetizer,
    ptu: Option<(Ptu, u64)>,
    /// The last GPS packet used, which a repaired one must agree with.
    last_gps: Option<Vec<u8>>,
    /// A repaired GPS packet nothing confirmed yet.
    held_gps: Option<Vec<u8>>,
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
            iq: IqTones::new(rate),
            uart: Uart::new(rate),
            packets: Packetizer::default(),
            ptu: None,
            last_gps: None,
            held_gps: None,
            xdata: Vec::new(),
            samples: 0,
            rate,
            date: None,
            tap: None,
        }
    }

    /// Feed FM discriminator samples (FM audio); returns a report per GPS
    /// packet.
    pub fn process(&mut self, freq: &[f32]) -> Vec<SondeReport> {
        let mut out = Vec::new();
        self.uart.at = 0.5;
        for &x in freq {
            let v = self.tone.step(x);
            self.step(v, &mut out);
        }
        out
    }

    /// Feed the complex channel (about ±6 kHz around the carrier; 12 kS/s
    /// is plenty); returns a report per GPS packet. Better than
    /// [`Self::process`] on weak signals.
    pub fn process_iq(&mut self, iq: &[Complex<f32>]) -> Vec<SondeReport> {
        let mut out = Vec::new();
        self.uart.at = 0.4;
        for &x in iq {
            let v = self.iq.step(x);
            self.step(v, &mut out);
        }
        out
    }

    /// Packets that passed their CRC only after a weak-bit repair.
    pub fn repaired(&self) -> u64 {
        self.packets.repaired
    }

    fn step(&mut self, v: f32, out: &mut Vec<SondeReport>) {
        self.samples += 1;
        let Some((b, soft)) = self.uart.step(v) else {
            return;
        };
        let mut pk = Vec::new();
        self.packets.push(b, soft, &mut pk);
        for (p, repaired) in pk {
            for p in self.vet(p, repaired) {
                if let Some(tap) = &mut self.tap {
                    tap.push(p.clone());
                }
                out.extend(self.handle_packet(&p));
            }
        }
    }

    /// The packets to use for a CRC-checked one. A CRC made to hold by
    /// flipping bits is a weak check on its own, so a repaired packet must
    /// agree with what came before: a PTU packet's number continues the
    /// last one's, a GPS packet's time and position follow the last fix
    /// (or else it is held until the next GPS packet agrees with it).
    /// Repaired extra-data packets are dropped.
    fn vet(&mut self, p: Vec<u8>, repaired: bool) -> Vec<Vec<u8>> {
        match p[1] {
            0x01 | 0x04 => {
                let ok = !repaired
                    || self.ptu.as_ref().is_some_and(|(last, _)| {
                        let dn = parse_ptu(&p).number.wrapping_sub(last.number);
                        (1..=60).contains(&dn)
                    });
                if ok {
                    vec![p]
                } else {
                    Vec::new()
                }
            }
            0x02 | 0x05 => {
                let follows_last = self.last_gps.as_ref().is_some_and(|l| gps_follows(l, &p));
                let follows_held = self.held_gps.as_ref().is_some_and(|h| gps_follows(h, &p));
                if repaired && !follows_last && !follows_held {
                    self.held_gps = Some(p);
                    return Vec::new();
                }
                let mut out = Vec::new();
                if let Some(h) = self.held_gps.take() {
                    if follows_held {
                        out.push(h);
                    }
                }
                self.last_gps = Some(p.clone());
                out.push(p);
                out
            }
            _ if repaired => Vec::new(),
            _ => vec![p],
        }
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

    /// The same packet as FM-modulated IQ, a few hundred hertz off the
    /// carrier, with one data bit flipped on air: the IQ detector, the
    /// byte flywheel and the weak-bit repair bring it back.
    #[test]
    fn iq_path_decodes_and_repairs() {
        let rate = 12_000.0;
        let mut body = vec![
            0x01, 0x01, 0x34, 0x12, 0x10, 0x27, 0x00, 0xD0, 0x07, 0x88, 0x13, 0x3C,
        ];
        let c = crc16(&body);
        body.extend_from_slice(&c.to_be_bytes());
        let mut bits = vec![1u8; 60];
        for &b in &body {
            bits.push(0);
            bits.extend((0..8).map(|i| (b >> i) & 1));
            bits.push(1);
        }
        bits.extend([1u8; 60]);
        let spb = rate / BAUD;
        let n = (bits.len() as f64 * spb) as usize;
        // Bit 3 of byte 6 sent as its opposite, but only for a third of a
        // bit (a weak error the detector gets wrong or nearly so).
        let flip_at = (60 + 6 * 10 + 1 + 3) as f64 * spb;
        let (mut audio_ph, mut rf_ph) = (0f32, 0f32);
        let iq: Vec<Complex<f32>> = (0..n)
            .map(|i| {
                let mut bit = bits[(i as f64 / spb) as usize];
                let t = i as f64 - flip_at;
                if (0.0..spb / 3.0).contains(&t) {
                    bit ^= 1;
                }
                let hz = if bit == 1 { MARK_HZ } else { SPACE_HZ };
                audio_ph += TAU * hz / rate as f32;
                let inst = 300.0 + DEV_HZ * audio_ph.sin();
                rf_ph += TAU * inst / rate as f32;
                Complex::from_polar(0.5, rf_ph)
            })
            .collect();
        let mut d = ImetDecoder::new(rate);
        d.tap = Some(Vec::new());
        d.process_iq(&iq);
        assert_eq!(d.tap.unwrap(), vec![body]);
    }

    #[test]
    fn repair_flips_the_weakest_bits_only() {
        let mut p = vec![
            0x01, 0x01, 0x34, 0x12, 0x10, 0x27, 0x00, 0xD0, 0x07, 0x88, 0x13, 0x3C,
        ];
        let c = crc16(&p);
        p.extend_from_slice(&c.to_be_bytes());
        let mut soft = vec![[1.0f32; 8]; p.len()];
        let mut bad = p.clone();
        bad[4] ^= 1 << 2;
        bad[9] ^= 1 << 7;
        soft[4][2] = 0.1;
        soft[9][7] = 0.05;
        assert_eq!(repair(&bad, &soft), Some(p.clone()));
        // The same errors on confident bits stay unrepaired.
        let soft = vec![[1.0f32; 8]; p.len()];
        assert_eq!(repair(&bad, &soft), None);
    }

    #[test]
    fn repaired_gps_packets_must_follow_the_last_fix() {
        let gps = |lat: f32, lon: f32, alt: u16, s: u8| {
            let mut p = vec![0x01, 0x02];
            p.extend(lat.to_le_bytes());
            p.extend(lon.to_le_bytes());
            p.extend(alt.to_le_bytes());
            p.extend([9, 5, 37, s]);
            let c = crc16(&p);
            p.extend(c.to_be_bytes());
            p
        };
        let a = gps(-34.7208, 138.6928, 5050, 46);
        let b = gps(-34.7209, 138.6928, 5052, 47);
        assert!(gps_follows(&a, &b));
        assert!(!gps_follows(&a, &gps(-34.7209, 138.6928, 5052, 46)));
        assert!(!gps_follows(&a, &gps(-33.7209, 138.6928, 5052, 47)));
        let mut d = ImetDecoder::new(12_000.0);
        // A repaired fix with nothing before it waits for the next one.
        assert!(d.vet(a.clone(), true).is_empty());
        assert_eq!(d.vet(b.clone(), false), vec![a.clone(), b.clone()]);
        // A repaired fix that jumps away is held, then dropped.
        assert!(d.vet(gps(-30.0, 138.6928, 5052, 48), true).is_empty());
        let c = gps(-34.7209, 138.6928, 5054, 49);
        assert_eq!(d.vet(c.clone(), false), vec![c]);
    }
}
