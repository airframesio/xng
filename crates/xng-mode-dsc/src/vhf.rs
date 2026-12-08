//! VHF DSC front end (ITU-R M.493 channel 70, 156.525 MHz).
//!
//! VHF DSC is 1200 Bd AFSK carried on an ordinary FM voice channel: the
//! receiver FM-demodulates the channel and the audio carries 1300 Hz for the
//! Y element (binary 1) and 2100 Hz for the B element (binary 0). Symbols,
//! DX/RX diversity and the message layer are the same as MF/HF, so this
//! module only turns audio into the aligned bit stream [`crate::decode_from_bits`]
//! expects.
//!
//! Chain: FM discriminator (IQ input only) → two quadrature tone correlators
//! integrated over one bit (a sliding boxcar) → soft value
//! `(|1300| − |2100|) / (|1300| + |2100|)`, which is independent of the audio
//! level and of most of the de-emphasis tilt. Calls are short (well under two
//! seconds), so instead of a timing loop the decoder keeps a window of soft
//! values and, every [`SCAN_SECONDS`], slices it at every sample phase of the
//! bit clock, hunts the phasing sequence in each and keeps the best complete
//! decode (ECC good first, then the fewest erased characters). A call is
//! reported once: its first sample is remembered and later scans that find the
//! same call are dropped.

use crate::{decode_from_bits, demod::DscBitSync, frame_is_complete, symbol, DscMessage, Format};
use num_complex::Complex;
use std::f64::consts::PI;
use xng_dsp::Ddc;

/// VHF DSC symbol rate.
pub const BAUD: f64 = 1200.0;
/// Y element (binary 1).
pub const Y_HZ: f64 = 1300.0;
/// B element (binary 0).
pub const B_HZ: f64 = 2100.0;
/// Channel 70.
pub const CHANNEL_70_HZ: u64 = 156_525_000;
/// Internal IQ channel rate: 20 samples per bit, and room for the ±5 kHz FM
/// deviation plus the 2.1 kHz tone.
pub const IQ_RATE: f64 = 24_000.0;
/// One-sided channel passband for the IQ path (a 25 kHz channel).
pub const PASSBAND_HZ: f64 = 8_000.0;
/// How often the window is searched for calls.
pub const SCAN_SECONDS: f64 = 0.25;
/// Longest window kept: a full call with dot pattern, phasing, the longest
/// message (distress relay with position and time) and its RX tail is under
/// 1 s at 1200 Bd; 2 s leaves room for a call that straddles a scan.
const WINDOW_SECONDS: f64 = 2.0;
/// Identical calls this close together are one call sent again.
const REPEAT_SECONDS: f64 = 5.0;

/// Sliding-window tone detector: audio sample in, soft bit out
/// (positive = Y = 1).
struct ToneDetector {
    n: usize,
    ring: Vec<(Complex<f32>, Complex<f32>)>,
    pos: usize,
    sum_y: Complex<f32>,
    sum_b: Complex<f32>,
    ph_y: f64,
    ph_b: f64,
    dy: f64,
    db: f64,
    /// Samples since the last exact recomputation of the sums (float drift).
    since_reset: usize,
}

impl ToneDetector {
    fn new(rate: f64) -> Self {
        let n = (rate / BAUD).round().max(2.0) as usize;
        Self {
            n,
            ring: vec![(Complex::default(), Complex::default()); n],
            pos: 0,
            sum_y: Complex::default(),
            sum_b: Complex::default(),
            ph_y: 0.0,
            ph_b: 0.0,
            dy: 2.0 * PI * Y_HZ / rate,
            db: 2.0 * PI * B_HZ / rate,
            since_reset: 0,
        }
    }

    fn push(&mut self, x: f32) -> f32 {
        let y = Complex::from_polar(x, -self.ph_y as f32);
        let b = Complex::from_polar(x, -self.ph_b as f32);
        self.ph_y = (self.ph_y + self.dy) % (2.0 * PI);
        self.ph_b = (self.ph_b + self.db) % (2.0 * PI);
        let (oy, ob) = std::mem::replace(&mut self.ring[self.pos], (y, b));
        self.pos = (self.pos + 1) % self.n;
        self.sum_y += y - oy;
        self.sum_b += b - ob;
        self.since_reset += 1;
        if self.since_reset >= 4096 {
            self.since_reset = 0;
            self.sum_y = self.ring.iter().map(|r| r.0).sum();
            self.sum_b = self.ring.iter().map(|r| r.1).sum();
        }
        let (ay, ab) = (self.sum_y.norm(), self.sum_b.norm());
        if ay + ab > 0.0 {
            (ay - ab) / (ay + ab)
        } else {
            0.0
        }
    }
}

/// A call found by a scan, with where it starts in the soft stream.
struct Found {
    start: u64,
    msg: DscMessage,
    erasures: usize,
}

/// Decodes VHF DSC from FM-demodulated audio ([`VhfDscDecoder::new_audio`])
/// or from channel IQ ([`VhfDscDecoder::new`]).
pub struct VhfDscDecoder {
    ddc: Option<Ddc>,
    channel_buf: Vec<Complex<f32>>,
    prev_iq: Complex<f32>,
    /// Audio DC (residual carrier offset after the discriminator).
    dc: f32,
    level: f32,
    tones: ToneDetector,
    rate: f64,
    /// Samples per bit (fractional).
    spb: f64,
    soft: Vec<f32>,
    /// Absolute index of `soft[0]`.
    base: u64,
    next_scan: u64,
    /// Calls starting before this absolute index were already reported.
    reported_until: u64,
    /// Calls reported in the last [`REPEAT_SECONDS`] (start, call without symbols).
    recent: Vec<(u64, DscMessage)>,
}

impl VhfDscDecoder {
    /// Channel IQ at `input_rate`, channel 70 at `freq_offset_hz` from the
    /// capture center.
    pub fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        let mut d = Self::new_audio(IQ_RATE);
        d.ddc = Some(Ddc::new(input_rate, IQ_RATE, freq_offset_hz, PASSBAND_HZ)?);
        Ok(d)
    }

    /// FM-demodulated audio at `rate` (8 kHz or more).
    pub fn new_audio(rate: f64) -> Self {
        Self {
            ddc: None,
            channel_buf: Vec::new(),
            prev_iq: Complex::default(),
            dc: 0.0,
            level: 0.0,
            tones: ToneDetector::new(rate),
            rate,
            spb: rate / BAUD,
            soft: Vec::new(),
            base: 0,
            next_scan: (SCAN_SECONDS * rate) as u64,
            reported_until: 0,
            recent: Vec::new(),
        }
    }

    /// Feed channel IQ (decoders made with [`VhfDscDecoder::new`]).
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<DscMessage> {
        let mut buf = std::mem::take(&mut self.channel_buf);
        buf.clear();
        match &mut self.ddc {
            Some(ddc) => ddc.process(input, &mut buf),
            None => buf.extend_from_slice(input),
        }
        let mut audio = Vec::with_capacity(buf.len());
        for &x in &buf {
            self.level += 0.0005 * (x.norm_sqr() - self.level);
            let f = (x * self.prev_iq.conj()).arg();
            self.prev_iq = x;
            self.dc += 0.0005 * (f - self.dc);
            audio.push(f - self.dc);
        }
        self.channel_buf = buf;
        self.process_audio(&audio)
    }

    /// Feed FM-demodulated audio.
    pub fn process_audio(&mut self, audio: &[f32]) -> Vec<DscMessage> {
        let mut out = Vec::new();
        for &a in audio {
            let s = self.tones.push(a);
            self.soft.push(s);
            let now = self.base + self.soft.len() as u64;
            if now >= self.next_scan {
                self.next_scan = now + (SCAN_SECONDS * self.rate) as u64;
                out.extend(self.scan());
                self.trim();
            }
        }
        out
    }

    /// Search any calls still in the window (end of input).
    pub fn flush(&mut self) -> Vec<DscMessage> {
        let out = self.scan();
        self.soft.clear();
        out
    }

    /// Smoothed channel power in dBFS (IQ input only).
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }

    fn trim(&mut self) {
        let keep = (WINDOW_SECONDS * self.rate) as usize;
        if self.soft.len() > keep {
            let drop = self.soft.len() - keep;
            self.soft.drain(..drop);
            self.base += drop as u64;
        }
    }

    fn scan(&mut self) -> Vec<DscMessage> {
        let mut found: Vec<Found> = Vec::new();
        // The boxcar output for a bit is fullest one bit after the bit starts,
        // so bit k of phase p is read at p + (k + 1)·spb − 1.
        let phases = self.spb.ceil() as usize;
        for p in 0..phases {
            let nbits = ((self.soft.len() as f64 - p as f64) / self.spb).floor() as usize;
            if nbits < 2 {
                continue;
            }
            let at = |k: usize| (p as f64 + (k + 1) as f64 * self.spb - 1.0).round() as usize;
            let bits: Vec<u8> = (0..nbits - 1)
                .map(|k| (self.soft[at(k).min(self.soft.len() - 1)] > 0.0) as u8)
                .collect();
            let mut from = 0;
            while let Some(off) = DscBitSync::find_phasing(&bits[from..]) {
                let start = from + off;
                from = start + symbol::SYMBOL_BITS;
                let abs = self.base + at(start).saturating_sub(self.spb as usize) as u64;
                if abs < self.reported_until {
                    continue;
                }
                let msg = decode_from_bits(&bits[start..]);
                if msg.format == Format::Unknown || !frame_is_complete(&msg) {
                    continue;
                }
                let erasures = msg.symbols.iter().filter(|&&s| s == symbol::ERASURE).count();
                found.push(Found { start: abs, msg, erasures });
            }
        }
        // Several phases (and several phasing characters of one call) find the
        // same call: group by start (within one call length) and keep the best.
        found.sort_by_key(|f| f.start);
        let call_len = (0.5 * self.rate) as u64;
        let mut out = Vec::new();
        let mut i = 0;
        while i < found.len() {
            let mut j = i + 1;
            while j < found.len() && found[j].start < found[i].start + call_len {
                j += 1;
            }
            let best = found[i..j]
                .iter()
                .min_by_key(|f| ((f.msg.status != "OK") as usize, f.erasures))
                .expect("non-empty group");
            if best.msg.status == "OK" || best.erasures == 0 {
                self.reported_until = found[j - 1].start + call_len;
                // Stations often send a call two or more times back to back:
                // report a repeat of the same call once.
                let mut key = best.msg.clone();
                key.symbols.clear();
                let repeat = self.recent.iter().any(|(at, k)| {
                    best.start.saturating_sub(*at) < (REPEAT_SECONDS * self.rate) as u64 && *k == key
                });
                self.recent.retain(|(at, _)| best.start.saturating_sub(*at) < (REPEAT_SECONDS * self.rate) as u64);
                self.recent.push((best.start, key));
                if !repeat {
                    out.push(best.msg.clone());
                }
            }
            i = j;
        }
        out
    }
}
