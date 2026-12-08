//! IEEE 802.11b DSSS receiver for SDR IQ (1 and 2 Mb/s Barker rates).
//!
//! Beacons on 2.4 GHz are sent at the lowest basic rate, which for nearly
//! every Remote ID module (ESP32-class radios) and most drones is DSSS
//! 1 Mb/s with the long preamble. That is simple enough to receive with
//! any SDR that captures the 22 MHz channel (11 MS/s complex and up;
//! 20 MS/s is the usual choice), so an SDR can stand in for a Wi-Fi
//! adapter on the beacon transport.
//!
//! ```text
//! IQ ─► Barker-11 matched filter ─► symbol timing (energy fold over 1 µs)
//!    ─► differential detect (DBPSK / DQPSK) with carrier-offset removal
//!    ─► self-synchronising descrambler (1 + z⁻⁴ + z⁻⁷)
//!    ─► SFD search ─► PLCP header (SIGNAL, SERVICE, LENGTH, CRC-16)
//!    ─► PSDU bytes ─► FCS check ─► WifiFrame
//! ```
//!
//! PHY facts (IEEE Std 802.11 DSSS and HR/DSSS PHY clauses):
//!
//! * 11 Mchip/s, one 11-chip Barker word `+ − + + − + + + − − −` per
//!   symbol, 1 Msymbol/s.
//! * 1 Mb/s DBPSK: bit 0 keeps the phase, bit 1 turns it by π. 2 Mb/s
//!   DQPSK: dibit 00 → 0, 01 → π/2, 11 → π, 10 → 3π/2 (first bit in time
//!   first).
//! * Long PLCP: 128 scrambled ones, SFD `0xF3A0`, then a 48-bit header,
//!   all at 1 Mb/s. Short PLCP: 56 scrambled zeros, the SFD bit-reversed,
//!   and the header at 2 Mb/s.
//! * Header: SIGNAL (rate in 100 kb/s units), SERVICE, LENGTH (PSDU
//!   duration in µs), all least-significant bit first, then CRC-16
//!   (x¹⁶+x¹²+x⁵+1, preset to ones, complemented, most significant bit
//!   first).
//!
//! The 5.5 and 11 Mb/s CCK rates are recognised from the header and
//! skipped; beacons are not sent at those rates.

use crate::{fcs_matches, WifiFrame};
use num_complex::Complex;

type C = Complex<f32>;

/// Barker word, first chip first.
pub const BARKER: [f32; 11] = [1.0, -1.0, 1.0, 1.0, -1.0, 1.0, 1.0, 1.0, -1.0, -1.0, -1.0];
/// Chip rate in chips per second.
pub const CHIP_RATE: f64 = 11_000_000.0;
/// Symbol rate in symbols per second.
pub const SYMBOL_RATE: f64 = 1_000_000.0;
/// Lowest usable complex sample rate: one sample per chip.
pub const MIN_SAMPLE_RATE: f64 = 11_000_000.0;
/// Suggested capture rate (what 20 MHz SDRs deliver).
pub const DEFAULT_SAMPLE_RATE: f64 = 20_000_000.0;

/// Long-preamble SFD 0xF3A0 in transmit order (least significant bit first).
const SFD_LONG: u16 = sfd_word(0xF3A0);
/// Short-preamble SFD: the same pattern time-reversed (0x05CF sent LSB first).
const SFD_SHORT: u16 = sfd_word(0x05CF);

/// Pack a 16-bit field sent LSB first into a word whose most significant
/// bit is the first bit on air, matching the receiver's shift register.
const fn sfd_word(v: u16) -> u16 {
    v.reverse_bits()
}

/// PLCP SIGNAL values (rate in units of 100 kb/s).
pub const SIGNAL_1M: u8 = 0x0A;
pub const SIGNAL_2M: u8 = 0x14;
pub const SIGNAL_5M5: u8 = 0x37;
pub const SIGNAL_11M: u8 = 0x6E;

/// Largest PSDU accepted (802.11 MPDU maximum plus FCS).
const MAX_PSDU: usize = 2346 + 4;
/// Symbols folded for preamble detection.
const DETECT_SYMBOLS: usize = 16;
/// Peak-to-mean ratio of the folded energy that starts a decode attempt.
/// Noise alone folds to about 1.0–1.8 over 16 symbols; a Barker signal at
/// 0 dB SNR per sample folds to well over 5.
const DETECT_RATIO: f32 = 3.0;
/// Symbols searched for an SFD after detection (long SYNC is 128).
const SFD_SEARCH_SYMBOLS: usize = 220;

/// A frame recovered from IQ.
#[derive(Debug, Clone, PartialEq)]
pub struct DsssFrame {
    /// The MPDU and its metadata (`fcs_ok` is always `Some`).
    pub frame: WifiFrame,
    /// Mean power over the frame in dB relative to full scale.
    pub level_dbfs: f32,
    /// Carrier frequency offset of the transmitter in Hz.
    pub cfo_hz: f32,
    /// True when the frame used the short PLCP preamble.
    pub short_preamble: bool,
    /// Absolute index of the first PSDU sample since the receiver started.
    pub sample_index: u64,
}

/// Running counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DsssStats {
    /// Preamble candidates (folded-energy detections).
    pub detections: u64,
    /// SFDs found.
    pub sfd: u64,
    /// PLCP headers with a valid CRC-16.
    pub headers: u64,
    /// Headers announcing a CCK rate (not demodulated).
    pub cck_skipped: u64,
    /// PSDUs demodulated.
    pub frames: u64,
    /// PSDUs whose FCS matched.
    pub fcs_ok: u64,
}

/// Streaming DSSS receiver. Feed it complex baseband centred on the Wi-Fi
/// channel; it returns frames as they complete.
pub struct DsssReceiver {
    sample_rate: f64,
    /// Samples per symbol.
    sps: f64,
    /// Whole samples spanned by one Barker word.
    span: usize,
    /// Barker sign for each sample offset within a symbol.
    template: Vec<f32>,
    buf: Vec<C>,
    /// Absolute sample index of `buf[0]`.
    base: u64,
    /// Search position within `buf`.
    pos: usize,
    frequency_hz: Option<u64>,
    stats: DsssStats,
    /// Runs of equal sign in `template` as (start, end, sign).
    runs: Vec<(usize, usize, f32)>,
    /// Scratch for [`Self::detect`].
    prefix: Vec<C>,
    fold: Vec<f32>,
    level_acc: f64,
    level_n: u64,
}

/// What stopped a decode attempt.
enum Attempt {
    /// Not enough samples buffered yet; retry when more arrive.
    NeedMore,
    /// Nothing decodable here; resume the search at this buffer index.
    Resume(usize),
    /// A frame, and the buffer index just past it.
    Frame(Box<DsssFrame>, usize),
}

impl DsssReceiver {
    /// `sample_rate` is the complex sample rate in Hz, at least 11 MS/s.
    pub fn new(sample_rate: f64) -> Result<Self, String> {
        if !sample_rate.is_finite() || sample_rate < MIN_SAMPLE_RATE {
            return Err(format!(
                "802.11b DSSS needs at least {} MS/s of complex bandwidth (got {:.3} MS/s); \
                 use 20 MS/s",
                MIN_SAMPLE_RATE / 1e6,
                sample_rate / 1e6
            ));
        }
        if sample_rate > 100_000_000.0 {
            return Err("sample rate above 100 MS/s is not supported".into());
        }
        let sps = sample_rate / SYMBOL_RATE;
        let span = sps.floor() as usize;
        let template: Vec<f32> =
            (0..span).map(|m| BARKER[((m as f64 * 11.0 / sps) as usize).min(10)]).collect();
        let mut runs: Vec<(usize, usize, f32)> = Vec::new();
        for (m, &v) in template.iter().enumerate() {
            match runs.last_mut() {
                Some(r) if r.2 == v => r.1 = m + 1,
                _ => runs.push((m, m + 1, v)),
            }
        }
        Ok(Self {
            sample_rate,
            sps,
            span,
            template,
            buf: Vec::new(),
            base: 0,
            pos: 0,
            frequency_hz: None,
            stats: DsssStats::default(),
            runs,
            prefix: Vec::new(),
            fold: Vec::new(),
            level_acc: 0.0,
            level_n: 0,
        })
    }

    /// Channel centre frequency to stamp on decoded frames.
    pub fn set_frequency(&mut self, hz: u64) {
        self.frequency_hz = Some(hz);
    }

    pub fn stats(&self) -> DsssStats {
        self.stats
    }

    /// Mean input power since the last call, dBFS.
    pub fn take_level_dbfs(&mut self) -> f32 {
        let l = if self.level_n == 0 {
            f32::NEG_INFINITY
        } else {
            (10.0 * (self.level_acc / self.level_n as f64).max(1e-20).log10()) as f32
        };
        self.level_acc = 0.0;
        self.level_n = 0;
        l
    }

    /// Barker correlation of the symbol starting at buffer index `i`.
    #[inline]
    fn corr(&self, i: usize) -> C {
        let s = &self.buf[i..i + self.span];
        let mut acc = C::new(0.0, 0.0);
        for (x, h) in s.iter().zip(&self.template) {
            acc += x * *h;
        }
        acc
    }

    /// Feed samples; returns every frame completed by them.
    pub fn process(&mut self, iq: &[C]) -> Vec<DsssFrame> {
        self.level_acc += iq.iter().map(|x| x.norm_sqr() as f64).sum::<f64>();
        self.level_n += iq.len() as u64;
        self.buf.extend_from_slice(iq);
        let mut out = Vec::new();
        let hop = (self.sps * DETECT_SYMBOLS as f64) as usize;
        // A detection window needs DETECT_SYMBOLS symbols past every phase.
        let window = (self.sps * (DETECT_SYMBOLS + 2) as f64) as usize + self.span;
        while self.pos + window <= self.buf.len() {
            let Some(phase) = self.detect(self.pos) else {
                self.pos += hop;
                continue;
            };
            match self.attempt(self.pos + phase) {
                Attempt::NeedMore => break,
                Attempt::Resume(next) => self.pos = next.max(self.pos + hop),
                Attempt::Frame(f, next) => {
                    out.push(*f);
                    self.pos = next.max(self.pos + hop);
                }
            }
        }
        // Drop consumed samples, keeping the search position at the front.
        if self.pos > 0 && (self.pos > self.buf.len() / 2 || self.buf.len() > 4_000_000) {
            let cut = self.pos.min(self.buf.len());
            self.buf.drain(..cut);
            self.base += cut as u64;
            self.pos -= cut;
        }
        out
    }

    /// Fold Barker-correlation energy over one symbol period. Returns the
    /// best symbol phase when a DSSS signal is present at `pos`.
    ///
    /// The correlation at every sample of the window comes from a running
    /// sum (the Barker word is six runs of equal sign), so the search costs
    /// a handful of operations per input sample.
    fn detect(&mut self, pos: usize) -> Option<usize> {
        let n = (self.sps * DETECT_SYMBOLS as f64) as usize;
        let win = &self.buf[pos..pos + n + self.span];
        self.prefix.clear();
        self.prefix.push(C::new(0.0, 0.0));
        let mut acc = C::new(0.0, 0.0);
        for x in win {
            acc += x;
            self.prefix.push(acc);
        }
        let phases = self.sps.ceil() as usize;
        self.fold.clear();
        self.fold.resize(phases, 0.0);
        let mut total = 0.0f32;
        for i in 0..n {
            let mut c = C::new(0.0, 0.0);
            for &(a, b, sign) in &self.runs {
                c += (self.prefix[i + b] - self.prefix[i + a]) * sign;
            }
            let e = c.norm_sqr();
            total += e;
            let phase = ((i as f64) % self.sps) as usize;
            self.fold[phase.min(phases - 1)] += e;
        }
        let mean = total / phases as f32;
        let (best, e) = self
            .fold
            .iter()
            .copied()
            .enumerate()
            .fold((0, 0.0f32), |m, (p, e)| if e > m.1 { (p, e) } else { m });
        (mean > 0.0 && e > DETECT_RATIO * mean).then_some(best)
    }

    /// Try to decode a frame whose symbols start at buffer index `start`
    /// (somewhere inside, or shortly before, a preamble).
    fn attempt(&mut self, start: usize) -> Attempt {
        self.stats.detections += 1;
        let give_up = start + (self.sps * DETECT_SYMBOLS as f64) as usize;
        // Enough for preamble search plus a long header before deciding.
        let need = start + (self.sps * (SFD_SEARCH_SYMBOLS + 60) as f64) as usize + self.span + 4;
        if self.buf.len() < need {
            return Attempt::NeedMore;
        }

        let mut rx = SymbolTracker::new(start);
        let mut prev = rx.next(self);
        let mut descr = Descrambler::default();
        let mut window: u16 = 0;
        let mut cfo_acc = C::new(0.0, 0.0);
        let mut rot = C::new(1.0, 0.0);
        let mut short = None;
        for n in 0..SFD_SEARCH_SYMBOLS {
            let cur = rx.next(self);
            let d = cur * prev.conj();
            prev = cur;
            // Squaring removes the BPSK data; the angle is twice the
            // per-symbol carrier rotation.
            cfo_acc += d * d;
            if n >= 8 {
                let half = 0.5 * cfo_acc.arg();
                rot = C::new(half.cos(), -half.sin());
            }
            let bit = ((d * rot).re < 0.0) as u8;
            window = (window << 1) | descr.push(bit) as u16;
            if n >= 16 {
                if window == SFD_LONG {
                    short = Some(false);
                    break;
                }
                if window == SFD_SHORT {
                    short = Some(true);
                    break;
                }
            }
        }
        let Some(short) = short else {
            return Attempt::Resume(give_up);
        };
        self.stats.sfd += 1;

        // PLCP header: 48 bits, DBPSK (long) or DQPSK (short).
        let mut bits = Vec::with_capacity(48);
        while bits.len() < 48 {
            let cur = rx.next(self);
            let d = cur * prev.conj() * rot;
            prev = cur;
            if short {
                let (b0, b1) = dqpsk(d);
                bits.push(descr.push(b0));
                bits.push(descr.push(b1));
            } else {
                bits.push(descr.push((d.re < 0.0) as u8));
            }
        }
        let Some(hdr) = PlcpHeader::from_bits(&bits) else {
            return Attempt::Resume(give_up);
        };
        self.stats.headers += 1;

        let after_header = rx.index();
        let bits_per_symbol = match hdr.signal {
            SIGNAL_1M => 1,
            SIGNAL_2M => 2,
            SIGNAL_5M5 | SIGNAL_11M => {
                // CCK payload: step over its airtime.
                self.stats.cck_skipped += 1;
                let skip = (hdr.length_us as f64 * self.sample_rate / 1e6) as usize;
                return Attempt::Resume(after_header + skip);
            }
            _ => return Attempt::Resume(give_up),
        };
        let symbols = hdr.length_us as usize;
        let psdu_len = symbols * bits_per_symbol / 8;
        if !(14..=MAX_PSDU).contains(&psdu_len) {
            return Attempt::Resume(after_header);
        }
        let end = after_header + (self.sps * (symbols + 1) as f64) as usize + self.span + 4;
        if self.buf.len() < end {
            return Attempt::NeedMore;
        }

        let psdu_start = after_header;
        let mut psdu = vec![0u8; psdu_len];
        let mut nbit = 0usize;
        let mut put = |bit: u8, psdu: &mut [u8]| {
            if nbit < psdu_len * 8 {
                psdu[nbit / 8] |= bit << (nbit % 8);
                nbit += 1;
            }
        };
        for _ in 0..symbols {
            let cur = rx.next(self);
            let d = cur * prev.conj() * rot;
            prev = cur;
            if bits_per_symbol == 1 {
                put(descr.push((d.re < 0.0) as u8), &mut psdu);
            } else {
                let (b0, b1) = dqpsk(d);
                put(descr.push(b0), &mut psdu);
                put(descr.push(b1), &mut psdu);
            }
        }
        self.stats.frames += 1;
        let ok = fcs_matches(&psdu);
        if ok {
            self.stats.fcs_ok += 1;
        }
        psdu.truncate(psdu_len - 4);

        let body = &self.buf[psdu_start..rx.index().min(self.buf.len())];
        let amp2 = body.iter().step_by(4).map(|x| x.norm_sqr() as f64).sum::<f64>()
            / body.len().div_ceil(4).max(1) as f64;
        let cfo_hz = (-rot.arg() as f64 * SYMBOL_RATE / std::f64::consts::TAU) as f32;
        let sample_index = self.base + psdu_start as u64;
        let mut frame = WifiFrame::bare(psdu);
        frame.frequency_hz = self.frequency_hz;
        frame.channel = self
            .frequency_hz
            .and_then(|hz| crate::channels::mhz_to_channel((hz / 1_000_000) as u32));
        frame.rate_kbps = Some(hdr.signal as u32 * 100);
        frame.fcs_ok = Some(ok);
        Attempt::Frame(
            Box::new(DsssFrame {
                frame,
                level_dbfs: (10.0 * amp2.max(1e-20).log10()) as f32,
                cfo_hz,
                short_preamble: short,
                sample_index,
            }),
            rx.index(),
        )
    }
}

/// Steps through symbols, keeping the sampling instant on the Barker
/// correlation peak with an early/late energy comparison. A 40 ppm clock
/// difference moves the peak by about one chip over a full-length beacon,
/// so the instant has to follow it.
struct SymbolTracker {
    t: f64,
    early: f32,
    on: f32,
    late: f32,
    n: u32,
}

impl SymbolTracker {
    fn new(start: usize) -> Self {
        Self { t: start.max(1) as f64, early: 0.0, on: 0.0, late: 0.0, n: 0 }
    }

    /// Buffer index of the next symbol.
    fn index(&self) -> usize {
        self.t.round() as usize
    }

    fn next(&mut self, rx: &DsssReceiver) -> C {
        let i = (self.t.floor() as usize).max(1);
        if i + rx.span + 2 >= rx.buf.len() {
            // Callers check the buffer before decoding; this is only a
            // guard against running off the end.
            self.t += rx.sps;
            return C::new(0.0, 0.0);
        }
        // The timing estimate is fractional (the early/late energies are
        // interpolated around it) so the loop settles on the true peak
        // rather than hunting between two sample alignments; the decision
        // itself uses the nearest whole-sample alignment.
        let f = (self.t - i as f64).clamp(0.0, 1.0) as f32;
        let (c0, c1, c2, c3) = (rx.corr(i - 1), rx.corr(i), rx.corr(i + 1), rx.corr(i + 2));
        let c = if f < 0.5 { c1 } else { c2 };
        self.early += (c0 * (1.0 - f) + c1 * f).norm_sqr();
        self.late += (c2 * (1.0 - f) + c3 * f).norm_sqr();
        self.on += c.norm_sqr();
        self.n += 1;
        if self.n == 16 {
            let sum = self.early + self.on + self.late;
            if sum > 0.0 {
                self.t += (0.8 * (self.late - self.early) / sum).clamp(-0.3, 0.3) as f64;
            }
            (self.early, self.on, self.late, self.n) = (0.0, 0.0, 0.0, 0);
        }
        self.t += rx.sps;
        c
    }
}

/// DQPSK decision: nearest of 0, π/2, π, 3π/2 → dibit (first bit first).
#[inline]
fn dqpsk(d: C) -> (u8, u8) {
    let q = (d.arg() / std::f32::consts::FRAC_PI_2).round().rem_euclid(4.0) as u8;
    match q {
        0 => (0, 0),
        1 => (0, 1),
        2 => (1, 1),
        _ => (1, 0),
    }
}

/// Self-synchronising descrambler for the polynomial 1 + z⁻⁴ + z⁻⁷.
#[derive(Default, Clone, Copy)]
struct Descrambler(u8);

impl Descrambler {
    #[inline]
    fn push(&mut self, bit: u8) -> u8 {
        let out = bit ^ ((self.0 >> 3) & 1) ^ ((self.0 >> 6) & 1);
        self.0 = (self.0 << 1) | bit;
        out
    }
}

/// The matching scrambler (for the test modulator).
#[derive(Clone, Copy)]
pub struct Scrambler(u8);

impl Scrambler {
    /// Any seed works; the descrambler synchronises itself.
    pub fn new(seed: u8) -> Self {
        Self(seed & 0x7f)
    }
    #[inline]
    pub fn push(&mut self, bit: u8) -> u8 {
        let out = bit ^ ((self.0 >> 3) & 1) ^ ((self.0 >> 6) & 1);
        self.0 = (self.0 << 1) | out;
        out
    }
}

/// Decoded PLCP header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlcpHeader {
    pub signal: u8,
    pub service: u8,
    /// PSDU duration in microseconds.
    pub length_us: u16,
}

impl PlcpHeader {
    /// Parse 48 header bits in transmit order; `None` when the CRC fails.
    pub fn from_bits(bits: &[u8]) -> Option<Self> {
        if bits.len() < 48 {
            return None;
        }
        let lsb = |r: std::ops::Range<usize>| -> u16 {
            bits[r].iter().enumerate().fold(0, |a, (i, b)| a | ((*b as u16) << i))
        };
        let crc_rx = bits[32..48].iter().fold(0u16, |a, b| (a << 1) | *b as u16);
        if plcp_crc(&bits[..32]) != crc_rx {
            return None;
        }
        Some(Self { signal: lsb(0..8) as u8, service: lsb(8..16) as u8, length_us: lsb(16..32) })
    }

    /// The 48 header bits in transmit order.
    pub fn to_bits(&self) -> Vec<u8> {
        let mut bits = Vec::with_capacity(48);
        bits.extend((0..8).map(|i| (self.signal >> i) & 1));
        bits.extend((0..8).map(|i| (self.service >> i) & 1));
        bits.extend((0..16).map(|i| ((self.length_us >> i) & 1) as u8));
        let crc = plcp_crc(&bits);
        bits.extend((0..16).rev().map(|i| ((crc >> i) & 1) as u8));
        bits
    }
}

/// CCITT CRC-16 of the header bits in transmit order: generator
/// x¹⁶+x¹²+x⁵+1, register preset to ones, result complemented.
pub fn plcp_crc(bits: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &b in bits {
        let fb = ((crc >> 15) as u8 ^ b) & 1;
        crc <<= 1;
        if fb != 0 {
            crc ^= 0x1021;
        }
    }
    !crc
}

/// Modulate one MPDU (without FCS; it is appended) as an 802.11b DSSS
/// PPDU at `sample_rate`, for loopback tests and signal generation in
/// benches. `rate` is [`SIGNAL_1M`] or [`SIGNAL_2M`]. The output is a
/// rectangular-chip waveform of unit amplitude.
pub fn modulate(mpdu: &[u8], rate: u8, short_preamble: bool, sample_rate: f64) -> Vec<C> {
    let mut psdu = mpdu.to_vec();
    psdu.extend_from_slice(&crate::fcs(mpdu).to_le_bytes());
    let bps = if rate == SIGNAL_2M { 2 } else { 1 };
    let hdr = PlcpHeader {
        signal: if bps == 2 { SIGNAL_2M } else { SIGNAL_1M },
        service: 0x04, // locked clocks
        length_us: (psdu.len() * 8 / bps) as u16,
    };

    // (bits, bits per symbol) sections.
    let mut sections: Vec<(Vec<u8>, usize)> = Vec::new();
    let sfd = |w: u16| (0..16).rev().map(move |i| ((w >> i) & 1) as u8);
    if short_preamble {
        let mut pre = vec![0u8; 56];
        pre.extend(sfd(SFD_SHORT));
        sections.push((pre, 1));
        sections.push((hdr.to_bits(), 2));
    } else {
        let mut pre = vec![1u8; 128];
        pre.extend(sfd(SFD_LONG));
        pre.extend(hdr.to_bits());
        sections.push((pre, 1));
    }
    let data: Vec<u8> = psdu.iter().flat_map(|b| (0..8).map(move |i| (b >> i) & 1)).collect();
    sections.push((data, bps));

    let mut scr = Scrambler::new(if short_preamble { 0x1B } else { 0x6C });
    let mut phase = 0u8; // quarter turns
    let mut symbols: Vec<u8> = vec![0];
    for (bits, bps) in sections {
        for chunk in bits.chunks(bps) {
            let step = if bps == 1 {
                2 * scr.push(chunk[0])
            } else {
                match (scr.push(chunk[0]), scr.push(*chunk.get(1).unwrap_or(&0))) {
                    (0, 0) => 0,
                    (0, 1) => 1,
                    (1, 1) => 2,
                    _ => 3,
                }
            };
            phase = (phase + step) % 4;
            symbols.push(phase);
        }
    }

    let sps = sample_rate / SYMBOL_RATE;
    let n = (symbols.len() as f64 * sps).ceil() as usize;
    (0..n)
        .map(|i| {
            let t = i as f64 / sps;
            let sym = (t as usize).min(symbols.len() - 1);
            let chip = ((t.fract() * 11.0) as usize).min(10);
            let v = BARKER[chip];
            match symbols[sym] {
                0 => C::new(v, 0.0),
                1 => C::new(0.0, v),
                2 => C::new(-v, 0.0),
                _ => C::new(0.0, -v),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plcp_crc_matches_the_standard_example() {
        // The standard's PLCP CRC worked example: SIGNAL 0x0A, SERVICE
        // 0x00, LENGTH 192 µs → CRC bits 0101 1011 0101 0111 on air.
        let h = PlcpHeader { signal: 0x0A, service: 0x00, length_us: 192 };
        let bits = h.to_bits();
        let s: String = bits.iter().map(|b| char::from(b'0' + b)).collect();
        assert_eq!(&s[..32], "01010000000000000000001100000000");
        assert_eq!(&s[32..], "0101101101010111");
        assert_eq!(PlcpHeader::from_bits(&bits), Some(h));
        let mut bad = bits.clone();
        bad[20] ^= 1;
        assert_eq!(PlcpHeader::from_bits(&bad), None);
    }

    #[test]
    fn scrambler_round_trip_and_self_sync() {
        let data: Vec<u8> = (0..200).map(|i| ((i * 7 + i / 3) & 1) as u8).collect();
        let mut s = Scrambler::new(0x5a);
        let tx: Vec<u8> = data.iter().map(|b| s.push(*b)).collect();
        // Descrambler starts from the wrong state and locks after 7 bits.
        let mut d = Descrambler(0x11);
        let rx: Vec<u8> = tx.iter().map(|b| d.push(*b)).collect();
        assert_eq!(rx[7..], data[7..]);
        // Scrambled ones are not all ones (the preamble has transitions).
        let mut s = Scrambler::new(0x6c);
        let ones: Vec<u8> = (0..128).map(|_| s.push(1)).collect();
        assert!(ones.iter().any(|b| *b == 0) && ones.iter().any(|b| *b == 1));
    }

    #[test]
    fn sfd_words_are_time_reverses() {
        assert_eq!(SFD_LONG, 0x05CF);
        assert_eq!(SFD_SHORT, SFD_LONG.reverse_bits());
    }

    #[test]
    fn rejects_narrow_sample_rates() {
        assert!(DsssReceiver::new(2_000_000.0).is_err());
        assert!(DsssReceiver::new(f64::NAN).is_err());
        assert!(DsssReceiver::new(20_000_000.0).is_ok());
    }
}
