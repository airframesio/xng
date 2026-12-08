//! Second-generation beacons (C/S T.018): DSSS OQPSK at 300 bps.
//!
//! Physical layer (T.018 section 2): each burst is 1 s long, 300 bits: a
//! preamble of 50 `0` bits, then the 250-bit message (202 information bits and
//! the 48-bit BCH parity). Bits alternate between the I and Q channels (the
//! first message bit on I), 150 bits per channel. Each bit is spread by 256
//! chips of that channel's PRN sequence at 38.4 kchip/s (a `1` inverts the
//! chips), and Q is delayed by half a chip (offset QPSK). The PRN is the 23-bit
//! LFSR x^23 + x^18 + 1, run from the start of the burst, with one initial
//! state per channel for normal bursts and another pair for self-test bursts
//! (T.018 Table 2.2; the first 64 chips of each are checked in the tests).
//!
//! Receiver ([`scan`]):
//!
//! 1. **Acquisition.** The channel IQ (4 samples per chip) is summed to 2
//!    samples per chip and multiplied by itself delayed one chip. That product
//!    keeps the code pattern but turns any carrier offset into a constant
//!    phase, so one FFT correlation against the same product of the known
//!    preamble finds the burst start whatever the frequency, and the phase of
//!    the peak gives a first frequency estimate.
//! 2. **Despreading.** At the full rate, each bit is correlated with its 256
//!    chips. The frequency is refined on the known preamble (a ±400 Hz search
//!    in 10 Hz steps, then a straight-line fit of the 25 preamble bit phases),
//!    and a decision-directed loop follows the carrier through the message.
//! 3. **FEC.** BCH(250,202) corrects up to 6 bit errors ([`crate::fec`]); a
//!    burst that does not correct is dropped.

use num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// SGB channel rate: 4 samples per chip.
pub const SGB_RATE: f64 = 153_600.0;
/// One-sided passband the DDC must keep for the DSSS signal.
pub const SGB_PASSBAND_HZ: f64 = 45_000.0;
/// Nominal SGB carrier, 406.050 MHz.
pub const SGB_CENTER_HZ: u64 = 406_050_000;
const CHIP_RATE: f64 = 38_400.0;
const SPS: usize = 4;
const CHIPS_PER_BIT: usize = 256;
const BITS_PER_CHANNEL: usize = 150;
const PREAMBLE_BITS: usize = 25;
const PREAMBLE_CHIPS: usize = PREAMBLE_BITS * CHIPS_PER_BIT;
/// Samples from the burst start to the end of the last Q chip.
pub const BURST_SAMPLES: usize = BITS_PER_CHANNEL * CHIPS_PER_BIT * SPS + SPS / 2;
/// Acquisition peak must exceed the mean correlation power by this factor.
const ACQ_RATIO: f32 = 40.0;

/// PRN initial states (T.018 Table 2.2): (I, Q).
const SEEDS_NORMAL: (u32, u32) = (0x000001, 0x1AC1FC);
const SEEDS_SELF_TEST: (u32, u32) = (0x52C9F0, 0x3CE928);

/// `n` chips of the T.018 PRN from `seed`, as ±1 (logic 0 = +1).
pub fn prn(seed: u32, n: usize) -> Vec<f32> {
    let mut s = seed & 0x7F_FFFF;
    (0..n)
        .map(|_| {
            let out = if s & 1 == 1 { -1.0 } else { 1.0 };
            let fb = (s ^ (s >> 18)) & 1;
            s = (s >> 1) | (fb << 22);
            out
        })
        .collect()
}

struct Code {
    pi: Vec<f32>,
    pq: Vec<f32>,
    /// conj(FFT) of the chip-delayed product of the preamble at 2 sps.
    ref_fft: Vec<Complex<f32>>,
    self_test: bool,
}

/// Acquisition + despreading state (FFT plans and reference spectra).
pub struct SgbReceiver {
    nfft: usize,
    fft: Arc<dyn Fft<f32>>,
    ifft: Arc<dyn Fft<f32>>,
    codes: [Code; 2],
}

impl SgbReceiver {
    /// `max_samples` is the longest block [`scan`] will be given (at 4 sps).
    pub fn new(max_samples: usize) -> Self {
        let ref_len = PREAMBLE_CHIPS * 2;
        let nfft = (max_samples / 2 + ref_len).next_power_of_two();
        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(nfft);
        let ifft = planner.plan_fft_inverse(nfft);
        let build = |seeds: (u32, u32), self_test: bool| {
            let pi = prn(seeds.0, BITS_PER_CHANNEL * CHIPS_PER_BIT);
            let pq = prn(seeds.1, BITS_PER_CHANNEL * CHIPS_PER_BIT);
            // Preamble waveform at 2 samples per chip, Q one sample late.
            let mut r = vec![Complex::new(0.0f32, 0.0); ref_len];
            for (n, v) in r.iter_mut().enumerate() {
                let i = pi[n / 2];
                let q = if n >= 1 { pq[(n - 1) / 2] } else { 0.0 };
                *v = Complex::new(i, q);
            }
            let mut d = vec![Complex::new(0.0f32, 0.0); nfft];
            for n in 2..ref_len {
                d[n - 2] = r[n] * r[n - 2].conj();
            }
            fft.process(&mut d);
            for v in d.iter_mut() {
                *v = v.conj();
            }
            Code { pi, pq, ref_fft: d, self_test }
        };
        let codes = [build(SEEDS_NORMAL, false), build(SEEDS_SELF_TEST, true)];
        Self { nfft, fft, ifft, codes }
    }

    /// Largest block (4 sps samples) this receiver can scan.
    pub fn max_samples(&self) -> usize {
        (self.nfft - PREAMBLE_CHIPS * 2) * 2
    }
}

/// One despread, FEC-corrected burst.
#[derive(Debug, Clone, PartialEq)]
pub struct SgbBurst {
    /// The 250 message bits (202 information + 48 parity), corrected.
    pub bits: Vec<u8>,
    pub corrected: u32,
    pub self_test: bool,
    /// Carrier offset from the channel center, Hz.
    pub freq_offset_hz: f32,
    /// Sample index just past the burst.
    pub end: usize,
}

/// Outcome of scanning a block.
pub enum SgbScan {
    Burst(SgbBurst),
    /// A preamble was found but the burst runs past the block: keep samples
    /// from `keep_from` on.
    Incomplete { keep_from: usize },
    /// A preamble was found but nothing decoded: skip to `skip_to`.
    Failed { skip_to: usize },
    None,
}

/// Scan channel IQ at [`SGB_RATE`] for one burst.
pub fn scan(rx: &SgbReceiver, y: &[Complex<f32>]) -> SgbScan {
    let n2 = (y.len() / 2).min(rx.nfft - PREAMBLE_CHIPS * 2);
    if n2 < PREAMBLE_CHIPS * 2 + 4 {
        return SgbScan::None;
    }
    // 2 samples per chip, delay-multiplied by one chip.
    let mut d = vec![Complex::new(0.0f32, 0.0); rx.nfft];
    let y2: Vec<Complex<f32>> = (0..n2).map(|i| y[2 * i] + y[2 * i + 1]).collect();
    for n in 2..n2 {
        d[n - 2] = y2[n] * y2[n - 2].conj();
    }
    rx.fft.process(&mut d);
    let lags = n2 - PREAMBLE_CHIPS * 2;
    let mut best: Option<(f32, usize, Complex<f32>, usize)> = None; // ratio, lag, value, code
    for (ci, code) in rx.codes.iter().enumerate() {
        let mut c: Vec<Complex<f32>> = d.iter().zip(&code.ref_fft).map(|(a, b)| a * b).collect();
        rx.ifft.process(&mut c);
        let mut mean = 0.0f64;
        let mut pk = (0.0f32, 0usize);
        for (k, v) in c.iter().take(lags).enumerate() {
            let p = v.norm_sqr();
            mean += p as f64;
            if p > pk.0 {
                pk = (p, k);
            }
        }
        let mean = (mean / lags as f64) as f32;
        if mean <= 0.0 {
            continue;
        }
        let ratio = pk.0 / mean;
        if ratio >= ACQ_RATIO && best.is_none_or(|b| ratio > b.0) {
            best = Some((ratio, pk.1, c[pk.1], ci));
        }
    }
    let Some((_, lag2, peak, ci)) = best else {
        return SgbScan::None;
    };
    let code = &rx.codes[ci];
    let start = lag2 * 2;
    if start + BURST_SAMPLES + 2 > y.len() {
        return SgbScan::Incomplete { keep_from: start.saturating_sub(SPS) };
    }
    // The delay of one chip turns the offset into phase 2*pi*f/CHIP_RATE.
    let coarse = peak.arg() as f64 * CHIP_RATE / (2.0 * std::f64::consts::PI);
    // Timing: the 2-sps peak leaves +-1 sample of doubt at 4 sps.
    let mut tries: Vec<(f32, usize, f64)> = Vec::new();
    for s in [start.saturating_sub(1), start, start + 1, start + 2] {
        if s + BURST_SAMPLES + 2 > y.len() {
            continue;
        }
        let (energy, f) = refine(code, y, s, coarse);
        tries.push((energy, s, f));
    }
    tries.sort_by(|a, b| b.0.total_cmp(&a.0));
    for &(_, s, f) in &tries {
        let mut bits = despread(code, y, s, f);
        if let Some(corrected) = crate::fec::correct_sgb(&mut bits) {
            return SgbScan::Burst(SgbBurst {
                bits,
                corrected,
                self_test: code.self_test,
                freq_offset_hz: f as f32,
                end: s + BURST_SAMPLES,
            });
        }
    }
    SgbScan::Failed { skip_to: start + PREAMBLE_CHIPS * SPS }
}

/// Chip integrals for I (from `s`) and Q (half a chip later), derotated by
/// `f` Hz.
fn chips(y: &[Complex<f32>], s: usize, f: f64, nchips: usize) -> (Vec<Complex<f32>>, Vec<Complex<f32>>) {
    let w = -2.0 * std::f64::consts::PI * f / SGB_RATE;
    let mut zi = Vec::with_capacity(nchips);
    let mut zq = Vec::with_capacity(nchips);
    for c in 0..nchips {
        let mut a = Complex::new(0.0f32, 0.0);
        let mut b = Complex::new(0.0f32, 0.0);
        for k in 0..SPS {
            let n = s + c * SPS + k;
            let ri = Complex::from_polar(1.0, (w * n as f64) as f32);
            let rq = Complex::from_polar(1.0, (w * (n + SPS / 2) as f64) as f32);
            a += y[n] * ri;
            b += y[n + SPS / 2] * rq;
        }
        zi.push(a);
        zq.push(b);
    }
    (zi, zq)
}

/// Per-bit correlations of I and (-j)·Q at a residual offset `df` (Hz) applied
/// at chip level.
fn bit_corr(code: &Code, zi: &[Complex<f32>], zq: &[Complex<f32>], df: f64, nbits: usize) -> Vec<(Complex<f32>, Complex<f32>)> {
    let w = -2.0 * std::f64::consts::PI * df / CHIP_RATE;
    (0..nbits)
        .map(|k| {
            let mut a = Complex::new(0.0f32, 0.0);
            let mut b = Complex::new(0.0f32, 0.0);
            for c in k * CHIPS_PER_BIT..(k + 1) * CHIPS_PER_BIT {
                let r = Complex::from_polar(1.0, (w * c as f64) as f32);
                a += zi[c] * r * code.pi[c];
                b += zq[c] * r * code.pq[c];
            }
            (a, b * Complex::new(0.0, -1.0))
        })
        .collect()
}

/// Fine frequency on the preamble; returns (preamble energy, frequency).
fn refine(code: &Code, y: &[Complex<f32>], s: usize, coarse: f64) -> (f32, f64) {
    let (zi, zq) = chips(y, s, coarse, PREAMBLE_CHIPS);
    let mut best = (0.0f32, 0.0f64);
    let mut df = -400.0;
    while df <= 400.0 {
        let e: f32 = bit_corr(code, &zi, &zq, df, PREAMBLE_BITS).iter().map(|(a, b)| (a + b).norm()).sum();
        if e > best.0 {
            best = (e, df);
        }
        df += 10.0;
    }
    (best.0, coarse + best.1)
}

/// Despread the 250 message bits from a burst starting at sample `s`.
fn despread(code: &Code, y: &[Complex<f32>], s: usize, f: f64) -> Vec<u8> {
    let nchips = BITS_PER_CHANNEL * CHIPS_PER_BIT;
    let (zi, zq) = chips(y, s, f, nchips);
    let corr = bit_corr(code, &zi, &zq, 0.0, BITS_PER_CHANNEL);
    // Straight-line phase fit over the preamble (all bits 0).
    let mut ph = Vec::with_capacity(PREAMBLE_BITS);
    let mut prev = 0.0f64;
    for (k, (a, b)) in corr.iter().take(PREAMBLE_BITS).enumerate() {
        let mut p = (a + b).arg() as f64;
        if k > 0 {
            while p - prev > std::f64::consts::PI {
                p -= 2.0 * std::f64::consts::PI;
            }
            while p - prev < -std::f64::consts::PI {
                p += 2.0 * std::f64::consts::PI;
            }
        }
        ph.push(p);
        prev = p;
    }
    let n = PREAMBLE_BITS as f64;
    let mx = (n - 1.0) / 2.0;
    let my = ph.iter().sum::<f64>() / n;
    let sxy: f64 = ph.iter().enumerate().map(|(k, p)| (k as f64 - mx) * (p - my)).sum();
    let sxx: f64 = (0..PREAMBLE_BITS).map(|k| (k as f64 - mx).powi(2)).sum();
    let mut slope = sxy / sxx;
    let mut phase = my + slope * (n - mx);
    let mut bits = Vec::with_capacity(250);
    for (a, b) in corr.iter().skip(PREAMBLE_BITS) {
        let rot = Complex::from_polar(1.0f32, -phase as f32);
        let u = a * rot;
        let v = b * rot;
        let di = (u.re < 0.0) as u8;
        let dq = (v.re < 0.0) as u8;
        bits.push(di);
        bits.push(dq);
        let p = a * (1.0 - 2.0 * di as f32) + b * (1.0 - 2.0 * dq as f32);
        let err = (p * rot).arg() as f64;
        phase += slope + 0.3 * err;
        slope += 0.02 * err;
    }
    bits.truncate(250);
    bits
}

/// Test-signal source: a burst at [`SGB_RATE`] (rectangular chips, unit
/// amplitude per channel) for a 250-bit message, carrier offset `freq_hz`.
/// Not a spec-compliance modulator.
pub fn modulate(message: &[u8], self_test: bool, freq_hz: f64) -> Vec<Complex<f32>> {
    let seeds = if self_test { SEEDS_SELF_TEST } else { SEEDS_NORMAL };
    let n = BITS_PER_CHANNEL * CHIPS_PER_BIT;
    let pi = prn(seeds.0, n);
    let pq = prn(seeds.1, n);
    let mut bits_i = vec![0u8; PREAMBLE_BITS];
    let mut bits_q = vec![0u8; PREAMBLE_BITS];
    for (k, &b) in message.iter().take(250).enumerate() {
        if k % 2 == 0 {
            bits_i.push(b);
        } else {
            bits_q.push(b);
        }
    }
    let total = BURST_SAMPLES;
    let w = 2.0 * std::f64::consts::PI * freq_hz / SGB_RATE;
    (0..total)
        .map(|s| {
            let ci = (s / SPS).min(n - 1);
            let i = pi[ci] * if bits_i[ci / CHIPS_PER_BIT] == 1 { -1.0 } else { 1.0 };
            let q = if s >= SPS / 2 {
                let cq = ((s - SPS / 2) / SPS).min(n - 1);
                pq[cq] * if bits_q[cq / CHIPS_PER_BIT] == 1 { -1.0 } else { 1.0 }
            } else {
                0.0
            };
            Complex::new(i, q) * Complex::from_polar(1.0, (w * s as f64) as f32)
        })
        .collect()
}

// --------------------------------------------------------------------------
// Message fields (T.018 section 3)
// --------------------------------------------------------------------------

/// A decoded second-generation beacon message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SgbBeacon {
    pub generation: u8,
    /// 23-hex beacon ID (T.018 section 3.2).
    pub hex_id: String,
    /// The 250-bit message as 63 hex (two leading 0 pad bits).
    pub message_hex: String,
    pub self_test: bool,
    pub tac_number: u32,
    pub serial_number: u32,
    pub country_code: u16,
    pub homing: bool,
    pub rls_enabled: bool,
    pub test_protocol: bool,
    pub beacon_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<crate::Position>,
    pub vessel_id_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mmsi: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_sign: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aircraft_registration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aircraft_24bit_address_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aircraft_operator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aircraft_serial_number: Option<u32>,
    pub rotating_field: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hours_since_activation: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minutes_since_last_location: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub altitude_m: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gnss_status: Option<String>,
    pub bch_ok: bool,
    pub bch_corrected: u32,
}

fn get(bits: &[u8], start: usize, len: usize) -> u64 {
    bits[start..start + len].iter().fold(0u64, |v, &b| (v << 1) | b as u64)
}

fn to_hex(bits: &[u8]) -> String {
    let pad = (4 - bits.len() % 4) % 4;
    let all: Vec<u8> = std::iter::repeat_n(0u8, pad).chain(bits.iter().copied()).collect();
    all.chunks(4)
        .map(|c| {
            let v = c.iter().fold(0u32, |v, &b| (v << 1) | b as u32);
            std::char::from_digit(v, 16).unwrap().to_ascii_uppercase()
        })
        .collect()
}

fn baudot6(bits: &[u8], chars: usize) -> String {
    (0..chars)
        .map(|i| crate::baudot6_letter(get(bits, i * 6, 6) as u8))
        .collect::<String>()
        .trim()
        .to_string()
}

/// Decode the 202 information bits (+ parity, for the hex) of a corrected
/// SGB message. Bit indexes below are T.018 bit numbers minus one.
pub fn decode_message(bits: &[u8], self_test: bool, corrected: u32) -> SgbBeacon {
    let tac = get(bits, 0, 16) as u32;
    let serial = get(bits, 16, 14) as u32;
    let country = get(bits, 30, 10) as u16;
    let vtype = get(bits, 90, 3) as u8;
    let btype = get(bits, 137, 3);

    // 23-hex ID: 1, country, 101, TAC, serial, test protocol, vessel ID
    // type and the 44 vessel ID bits (ICAO address: last 20 forced to 0).
    let mut id = Vec::with_capacity(92);
    id.push(1u8);
    id.extend_from_slice(&bits[30..40]);
    id.extend_from_slice(&[1, 0, 1]);
    id.extend_from_slice(&bits[0..30]);
    id.push(bits[42]);
    id.extend_from_slice(&bits[90..93]);
    for i in 0..44 {
        id.push(if vtype == 4 && i >= 24 { 0 } else { bits[93 + i] });
    }

    let position = {
        let lat_sign = bits[43];
        let lat_deg = get(bits, 44, 7);
        let lat_frac = get(bits, 51, 15);
        let lon_sign = bits[66];
        let lon_deg = get(bits, 67, 8);
        let lon_frac = get(bits, 75, 15);
        let no_fix = lat_sign == 1 && lat_deg == 0x7F && lat_frac == 0x3E0
            || lon_sign == 1 && lon_deg == 0xFF && lon_frac == 0x7C1F;
        if no_fix || lat_deg > 90 || lon_deg > 180 {
            None
        } else {
            let lat = lat_deg as f64 + lat_frac as f64 / 32768.0;
            let lon = lon_deg as f64 + lon_frac as f64 / 32768.0;
            Some(crate::Position {
                latitude: if lat_sign == 1 { -lat } else { lat },
                longitude: if lon_sign == 1 { -lon } else { lon },
            })
        }
    };

    let v = &bits[93..137];
    let mut b = SgbBeacon {
        generation: 2,
        hex_id: to_hex(&id),
        message_hex: to_hex(&bits[..250.min(bits.len())]),
        self_test,
        tac_number: tac,
        serial_number: serial,
        country_code: country,
        homing: bits[40] == 1,
        rls_enabled: bits[41] == 1,
        test_protocol: bits[42] == 1,
        beacon_type: match btype {
            0 => "ELT",
            1 => "EPIRB",
            2 => "PLB",
            3 => "ELT(DT)",
            7 => "System beacon",
            _ => "Spare",
        }
        .to_string(),
        position,
        vessel_id_type: match vtype {
            0 => "None",
            1 => "MMSI",
            2 => "Radio call sign",
            3 => "Aircraft registration",
            4 => "Aircraft 24-bit address",
            5 => "Aircraft operator and serial",
            _ => "Spare",
        }
        .to_string(),
        mmsi: None,
        call_sign: None,
        aircraft_registration: None,
        aircraft_24bit_address_hex: None,
        aircraft_operator: None,
        aircraft_serial_number: None,
        rotating_field: String::new(),
        hours_since_activation: None,
        minutes_since_last_location: None,
        altitude_m: None,
        activation: None,
        battery: None,
        gnss_status: None,
        bch_ok: true,
        bch_corrected: corrected,
    };
    match vtype {
        1 => {
            let m = get(v, 0, 30) as u32;
            if m != 111_111 {
                b.mmsi = Some(m);
            }
        }
        2 => b.call_sign = Some(baudot6(v, 7)),
        3 => b.aircraft_registration = Some(baudot6(v, 7)),
        4 => b.aircraft_24bit_address_hex = Some(format!("{:06X}", get(v, 0, 24))),
        5 => {
            let op: String = (0..3)
                .map(|i| crate::baudot6_letter(0b10_0000 | get(v, i * 5, 5) as u8))
                .collect();
            b.aircraft_operator = Some(op);
            b.aircraft_serial_number = Some(get(v, 15, 12) as u32);
        }
        _ => {}
    }

    let r = &bits[154..202];
    let rid = get(r, 0, 4);
    b.rotating_field = match rid {
        0 => "C/S G.008 objective requirements",
        1 => "In-flight emergency",
        2 => "RLS",
        3 => "National use",
        4 => "Two-way communication",
        15 => "Cancellation",
        _ => "Spare",
    }
    .to_string();
    if rid == 0 {
        let h = get(r, 4, 6) as u32;
        let m = get(r, 10, 11) as u32;
        let alt = get(r, 21, 10) as i32;
        b.hours_since_activation = (h != 63).then_some(h);
        b.minutes_since_last_location = (m != 2047).then_some(m);
        b.altitude_m = (alt != 0x3FF).then_some(alt * 16 - 400);
        b.activation = Some(
            match get(r, 39, 2) {
                0 => "Manual",
                1 => "Automatic by the beacon",
                2 => "Automatic by external means",
                _ => "Spare",
            }
            .to_string(),
        );
        b.battery = Some(
            match get(r, 41, 3) {
                0 => "<=5%",
                1 => "5-10%",
                2 => "10-25%",
                3 => "25-50%",
                4 => "50-75%",
                5 => "75-100%",
                _ => "Not available",
            }
            .to_string(),
        );
        b.gnss_status = Some(
            match get(r, 44, 2) {
                0 => "No fix",
                1 => "2D",
                2 => "3D",
                _ => "Spare",
            }
            .to_string(),
        );
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex64(seed: u32) -> String {
        let p = prn(seed, 64);
        let bits: Vec<u8> = p.iter().map(|&c| (c < 0.0) as u8).collect();
        to_hex(&bits)
    }

    #[test]
    fn prn_matches_table_2_2() {
        assert_eq!(hex64(SEEDS_NORMAL.0), "80000108421284A1");
        assert_eq!(hex64(SEEDS_NORMAL.1), "3F8358BAD030F231");
        assert_eq!(hex64(SEEDS_SELF_TEST.0), "0F934A4D4CF3028D");
        assert_eq!(hex64(SEEDS_SELF_TEST.1), "14973DC716CDE124");
    }

    #[test]
    fn appendix_b1_fields() {
        let hex = "00E608F4C986196188A047C000000000000FFFC0100C1A00960";
        let mut bits: Vec<u8> = hex
            .chars()
            .flat_map(|c| {
                let d = c.to_digit(16).unwrap() as u8;
                (0..4).rev().map(move |k| (d >> k) & 1)
            })
            .collect();
        bits.truncate(202);
        bits.extend(crate::fec::sgb_parity(&bits.clone()));
        let b = decode_message(&bits, false, 0);
        assert_eq!(b.hex_id, "9934039823D000000000000");
        assert_eq!(b.tac_number, 230);
        assert_eq!(b.serial_number, 573);
        assert_eq!(b.country_code, 201);
    }
}
