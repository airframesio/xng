//! RS41 soft-decision demodulator: channel IQ -> soft bits per frame.
//!
//! Replaces the discriminator + hard slicer ([`crate::demod`] +
//! [`crate::framer`]) on the live path. At low SNR a frequency
//! discriminator breaks down (FM threshold "clicks") long before the bits
//! are lost, and hard decisions throw away how sure each bit is. This
//! demodulator instead:
//!
//! 1. **Estimates the carrier** from an averaged spectrum: RS41 GFSK with
//!    modulation index ~1 puts strong lines at the two tones (carrier
//!    +/- 2.4 kHz), so the center is where both tone bins are strong. Once
//!    locked it follows the carrier within +/- 500 Hz. The channel is mixed
//!    down by that estimate, so drifting sondes and receivers do not shift
//!    the detector.
//! 2. **Correlates against both tones** over one symbol every sample. The
//!    difference of the two tone amplitudes feeds the sync search and the
//!    timing tracker. It is not divided by a running power estimate: one
//!    that lags a burst's start blows the first values up and they swamp
//!    the sync correlator.
//! 3. **Finds the frame by soft correlation** with the 64-bit on-air sync
//!    header at every sample. The correlation peak gives the frame start,
//!    the polarity and the symbol timing (refined to a fraction of a sample
//!    by fitting a parabola to the peak).
//! 4. **Detects each bit against its neighbors**: the three-symbol window
//!    around the bit is correlated (non-coherently) with the waveform of
//!    every pattern of the bit and its two neighbors, and the bit's soft
//!    value is the best match with it set minus the best with it clear.
//!    Gaussian filtering (BT 0.5) spills each tone into the next symbol;
//!    modelling that instead of treating it as noise is where most of the
//!    gain over a one-symbol tone detector comes from. An early-late loop
//!    on the tone correlator follows the symbol clock through the frame
//!    (sonde and receiver clocks differ by tens of ppm, a few samples over
//!    a 2500-bit frame).
//!
//! Standard (320-byte) and extended (518-byte) frames are told apart by
//! the frame-type byte. The soft frames go to [`crate::softdec`].

use crate::frame::{MAX_FRAME_LEN, STD_FRAME_LEN};
use crate::framer::SYNC_BYTES;
use crate::whitening;
use num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

/// Samples per symbol at [`crate::CHANNEL_RATE`] (48 kS/s / 4800 bd).
pub const SPS: usize = 10;
/// Tone offset from the carrier (modulation index ~1 at 4800 bd).
const DEV_HZ: f64 = 2_400.0;
/// Spectrum block for the carrier estimate: 960 points = 50 Hz bins at
/// 48 kS/s, so the tone offset is exactly 48 bins.
const FFT_N: usize = 960;
const TONE_BINS: i64 = (DEV_HZ / 50.0) as i64;
/// Spectrum averaging per 20 ms block (~0.7 s memory, longer than the gap
/// between bursts so the estimate holds through them).
const SPEC_ALPHA: f32 = 0.03;
/// Tracking window around the locked carrier (+/- 500 Hz per block).
const TRACK_BINS: i64 = 10;
/// Blocks a much stronger peak elsewhere must persist before re-locking
/// (1 s).
const RELOCK_BLOCKS: u32 = 50;
/// A carrier peak must be this many times the median score to lock.
const LOCK_RATIO: f32 = 4.0;
/// Carrier search range (the channel passband must hold both tones).
const MAX_OFFSET_BINS: i64 = 80; // +/- 4 kHz
/// History of soft values kept for the sync correlator and captures.
const HIST: usize = 4096;
const SYNC_BITS: usize = 64;
/// Bits per detection pattern: the bit and one neighbor each side, whose
/// Gaussian-filtered tones spill into its window. (Five bits, or a
/// five-symbol window, gained under 0.1 dB for four to eight times the
/// work.)
const PATTERN_BITS: usize = 3;
/// Detection window in symbols, centered on the bit.
const WINDOW_SYMS: usize = 3;
const WINDOW: usize = WINDOW_SYMS * SPS;
/// Early-late probe offset (samples) and loop gains for timing tracking.
const TIMING_PROBE: f64 = 3.0;
const TIMING_KP: f64 = 0.05;
const TIMING_KI: f64 = 0.0005;
/// Mixed IQ kept for the detector.
const ZRING: usize = 256;
/// Frames are sent once a second, so the frame before the first sync
/// heard started one second earlier.
const FRAME_PERIOD: f64 = crate::CHANNEL_RATE;
/// Raw IQ kept from the start of the stream (1.6 s) until the first sync,
/// so the frame whose start was cut off can still be read
/// ([`Rs41SoftDemod::look_back`]).
const HEAD: usize = (1.6 * crate::CHANNEL_RATE) as usize;
/// How far (samples) the cut frame's start is searched around one second
/// before the first sync: 15 ms.
const LOOK_BACK_SLACK: usize = 720;
/// STATUS block id 0x79, its length and position.
const POS_STATUS: usize = 0x39;
const STATUS_LEN: usize = 0x28;
/// Sync correlation (cosine similarity) needed to start a capture. Noise
/// alone scores about 0.125 RMS over 64 bits (a capture or two a minute
/// at this level); frames that still decode at the weakest signal score
/// 0.75 or more.
const SYNC_THRESHOLD: f32 = 0.55;
/// Minimum spacing between two captures (samples): one frame of the same
/// burst must not start twice.
const RETRIGGER_GAP: u64 = (SPS * 8 * 200) as u64;
/// Frame type byte (de-whitened): 0x0F standard, 0xF0 extended.
const POS_FRAME_TYPE: usize = 0x38;

/// One captured frame as soft bits.
#[derive(Debug, Clone)]
pub struct SoftFrame {
    /// One value per on-air bit (LSB-first per byte), sync header
    /// included, polarity corrected: positive means 1, magnitude is the
    /// confidence (about 1.0 for a clean bit).
    pub soft: Vec<f32>,
    /// Channel sample index of the end of the sync header.
    pub sample_index: u64,
    /// Sync correlation (0..1), a signal quality hint.
    pub sync_score: f32,
}

impl SoftFrame {
    /// Hard decisions packed into on-air (whitened) bytes.
    pub fn hard_bytes(&self) -> Vec<u8> {
        self.soft
            .chunks_exact(8)
            .map(|c| {
                c.iter()
                    .enumerate()
                    .fold(0u8, |b, (i, &v)| b | (((v > 0.0) as u8) << i))
            })
            .collect()
    }

    /// Per-byte confidence: the weakest bit of each byte.
    pub fn byte_confidence(&self) -> Vec<f32> {
        self.soft
            .chunks_exact(8)
            .map(|c| c.iter().fold(f32::INFINITY, |m, v| m.min(v.abs())))
            .collect()
    }
}

struct Capture {
    /// Time (fractional sample index) of the last sync bit.
    t0: f64,
    sign: f32,
    score: f32,
    sample_index: u64,
    bits: Vec<f32>,
    want: usize,
    type_checked: bool,
    /// Timing correction (samples) and its drift per bit: the sonde's
    /// symbol clock and the receiver's sample clock differ by tens of ppm,
    /// a few samples over a 2500-bit frame.
    adj: f64,
    drift: f64,
}

struct Peak {
    n: u64,
    score: f32,
    sign: f32,
}

/// Streaming RS41 soft demodulator at [`crate::CHANNEL_RATE`].
pub struct Rs41SoftDemod {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    block: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    spectrum: Vec<f32>,
    spectrum_ready: bool,
    /// Carrier estimate in Hz relative to the channel center.
    carrier_hz: f64,
    locked_bin: Option<i64>,
    relock_blocks: u32,
    /// Mixer phasor and its per-sample step (-carrier).
    rot: Complex<f64>,
    rot_step: Complex<f64>,
    /// Tone references, period 20 samples (2400 Hz at 48 kS/s).
    tone: [Complex<f32>; 20],
    ring_hi: [Complex<f32>; SPS],
    ring_lo: [Complex<f32>; SPS],
    sum_hi: Complex<f32>,
    sum_lo: Complex<f32>,
    level: f32,
    hist: Vec<f32>,
    zring: Vec<Complex<f32>>,
    /// Reference waveforms per neighbor pattern (conjugated), window only.
    refs: Vec<[Complex<f32>; WINDOW]>,
    corr_hist: [f32; 32],
    n: u64,
    sync: [f32; SYNC_BITS],
    peak: Option<Peak>,
    /// Sample index and score of the last capture.
    last_capture: Option<(u64, f32)>,
    pending: Vec<Capture>,
    /// Stream start IQ (unmixed), dropped after the first capture.
    head: Option<Vec<Complex<f32>>>,
    /// Frames read from `head`, handed out with the next output.
    back: Vec<SoftFrame>,
}

impl Rs41SoftDemod {
    pub fn new() -> Self {
        let fft = FftPlanner::new().plan_fft_forward(FFT_N);
        let window = (0..FFT_N)
            .map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / FFT_N as f64).cos()) as f32)
            .collect();
        let mut tone = [Complex::new(0.0, 0.0); 20];
        for (k, t) in tone.iter_mut().enumerate() {
            let p = -std::f64::consts::TAU * k as f64 / 20.0;
            *t = Complex::new(p.cos() as f32, p.sin() as f32);
        }
        let mut sync = [0f32; SYNC_BITS];
        for (i, s) in sync.iter_mut().enumerate() {
            let bit = (SYNC_BYTES[i / 8] >> (i % 8)) & 1;
            *s = if bit == 1 { 1.0 } else { -1.0 };
        }
        Self {
            fft,
            window,
            block: Vec::with_capacity(FFT_N),
            scratch: vec![Complex::new(0.0, 0.0); FFT_N],
            spectrum: vec![0.0; FFT_N],
            spectrum_ready: false,
            carrier_hz: 0.0,
            locked_bin: None,
            relock_blocks: 0,
            rot: Complex::new(1.0, 0.0),
            rot_step: Complex::new(1.0, 0.0),
            tone,
            ring_hi: [Complex::new(0.0, 0.0); SPS],
            ring_lo: [Complex::new(0.0, 0.0); SPS],
            sum_hi: Complex::new(0.0, 0.0),
            sum_lo: Complex::new(0.0, 0.0),
            level: 0.0,
            hist: vec![0.0; HIST],
            zring: vec![Complex::new(0.0, 0.0); ZRING],
            refs: reference_waveforms(),
            corr_hist: [0.0; 32],
            n: 0,
            sync,
            peak: None,
            last_capture: None,
            pending: Vec::new(),
            head: Some(Vec::with_capacity(HEAD)),
            back: Vec::new(),
        }
    }

    /// Current carrier estimate (Hz from the channel center).
    pub fn carrier_hz(&self) -> f64 {
        self.carrier_hz
    }

    /// Smoothed channel power in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }

    /// Feed channel-rate IQ; append each completed frame to `out`.
    pub fn process(&mut self, input: &[Complex<f32>], out: &mut Vec<SoftFrame>) {
        for &x in input {
            if let Some(h) = &mut self.head {
                if h.len() < HEAD {
                    h.push(x);
                } else if self.last_capture.is_none() {
                    // No sync in the first 1.6 s: nothing to look back for.
                    self.head = None;
                }
            }
            self.level += 0.005 * (x.norm_sqr() - self.level);
            self.block.push(x);
            if self.block.len() == FFT_N {
                self.update_carrier();
            }

            // Mix the carrier estimate to 0 Hz.
            let z = x * Complex::new(self.rot.re as f32, self.rot.im as f32);
            self.rot *= self.rot_step;
            self.zring[(self.n as usize) % ZRING] = z;

            // One-symbol correlators against the high and low tone.
            let t = self.tone[(self.n % 20) as usize];
            let hi = z * t;
            let lo = z * t.conj();
            let slot = (self.n % SPS as u64) as usize;
            self.sum_hi += hi - self.ring_hi[slot];
            self.sum_lo += lo - self.ring_lo[slot];
            self.ring_hi[slot] = hi;
            self.ring_lo[slot] = lo;
            if self.n % 4096 == 4095 {
                // Re-sum to stop rounding error building up.
                self.sum_hi = self.ring_hi.iter().sum();
                self.sum_lo = self.ring_lo.iter().sum();
            }
            let e_hi = self.sum_hi.norm_sqr();
            let e_lo = self.sum_lo.norm_sqr();
            let soft = e_hi.sqrt() - e_lo.sqrt();
            self.hist[(self.n as usize) % HIST] = soft;

            self.find_sync();
            out.append(&mut self.back);
            self.feed_captures(out);
            self.n += 1;
        }
    }

    fn hist_at(&self, n: u64) -> f32 {
        self.hist[(n as usize) % HIST]
    }

    /// Soft value at fractional time `t` (linear interpolation).
    fn hist_interp(&self, t: f64) -> f32 {
        let i = t.floor();
        let f = (t - i) as f32;
        let i = i as u64;
        self.hist_at(i) * (1.0 - f) + self.hist_at(i + 1) * f
    }

    /// Non-coherent pattern detection of one bit: correlate the window
    /// with the expected waveform for every pattern of neighboring bits
    /// and compare the best match with the bit set against the best with it
    /// clear. Seeing the neighbors' spill-over (GFSK, BT 0.5) instead of
    /// treating it as noise is worth well over a dB against a one-symbol
    /// tone detector.
    fn detect(&self, start: u64) -> f32 {
        let mut best = [0f32; 2];
        let mid = PATTERN_BITS / 2;
        for (p, r) in self.refs.iter().enumerate() {
            let mut acc = Complex::new(0f32, 0f32);
            for (k, rv) in r.iter().enumerate() {
                acc += self.zring[((start as usize) + k) % ZRING] * rv;
            }
            let m = acc.norm();
            let bit = (p >> mid) & 1;
            if m > best[bit] {
                best[bit] = m;
            }
        }
        best[1] * best[1] - best[0] * best[0]
    }

    fn update_carrier(&mut self) {
        for (i, (s, &w)) in self.scratch.iter_mut().zip(&self.window).enumerate() {
            *s = self.block[i] * w;
        }
        self.block.clear();
        self.fft.process(&mut self.scratch);
        let alpha = if self.spectrum_ready { SPEC_ALPHA } else { 1.0 };
        for (s, c) in self.spectrum.iter_mut().zip(&self.scratch) {
            *s += alpha * (c.norm_sqr() - *s);
        }
        self.spectrum_ready = true;

        // Score a carrier hypothesis by the geometric mean of the power
        // around its two tones: both must be strong. (The alternating
        // preamble also has lines at the carrier and +/- 4.8 kHz, and a
        // plain sum locks 2.4 kHz off whenever one of those is strong.)
        let bin = |k: i64| self.spectrum[k.rem_euclid(FFT_N as i64) as usize];
        let score = |c: i64| -> f32 {
            let side = |t: i64| (-1..=1).map(|d| bin(t + d)).sum::<f32>();
            (side(c - TONE_BINS) * side(c + TONE_BINS)).sqrt()
        };
        let best_in = |lo: i64, hi: i64| {
            let mut best = (lo, f32::MIN);
            for c in lo..=hi {
                let s = score(c);
                if s > best.1 {
                    best = (c, s);
                }
            }
            best
        };
        let global = best_in(-MAX_OFFSET_BINS, MAX_OFFSET_BINS);
        // Lock only onto a peak that stands out from the noise floor, so a
        // lock taken on noise before the first burst cannot hold the
        // tracker away from the sonde.
        let mut all: Vec<f32> = (-MAX_OFFSET_BINS..=MAX_OFFSET_BINS).map(score).collect();
        let mid = all.len() / 2;
        let median = *all.select_nth_unstable_by(mid, f32::total_cmp).1;
        let significant = global.1 > LOCK_RATIO * median;
        // Once locked, follow the carrier near where it was (sondes drift
        // slowly) and move to another peak only if it stays clearly
        // stronger for a while.
        let (c, s0) = match self.locked_bin {
            Some(b) => {
                let local = best_in(
                    (b - TRACK_BINS).max(-MAX_OFFSET_BINS),
                    (b + TRACK_BINS).min(MAX_OFFSET_BINS),
                );
                if significant && global.1 > 2.0 * local.1 {
                    self.relock_blocks += 1;
                } else {
                    self.relock_blocks = 0;
                }
                if self.relock_blocks >= RELOCK_BLOCKS {
                    self.relock_blocks = 0;
                    global
                } else {
                    local
                }
            }
            None => global,
        };
        if significant || self.locked_bin.is_some() {
            self.locked_bin = Some(c);
        }
        let (sm, sp) = (score(c - 1), score(c + 1));
        let den = sm - 2.0 * s0 + sp;
        let frac = if den.abs() > 1e-30 {
            (0.5 * (sm - sp) / den).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        self.carrier_hz = (c as f64 + frac as f64) * crate::CHANNEL_RATE / FFT_N as f64;
        let w = -std::f64::consts::TAU * self.carrier_hz / crate::CHANNEL_RATE;
        self.rot_step = Complex::new(w.cos(), w.sin());
        self.rot /= self.rot.norm();
    }

    fn find_sync(&mut self) {
        let n = self.n;
        let span = ((SYNC_BITS - 1) * SPS) as u64;
        let score = if n >= span {
            // Cosine similarity with the +/-1 sync pattern: 1.0 for a
            // perfect match whatever the level, and a lone large value
            // (a burst edge) scores only 1/8.
            let mut c = 0f32;
            let mut e = 0f32;
            for (k, &s) in self.sync.iter().enumerate() {
                let v = self.hist_at(n - span + (k * SPS) as u64);
                c += s * v;
                e += v * v;
            }
            if e > 0.0 {
                c / (e * SYNC_BITS as f32).sqrt()
            } else {
                0.0
            }
        } else {
            0.0
        };
        self.corr_hist[(n % 32) as usize] = score;

        // Inside one frame only a clearly better match starts another
        // capture: the preamble before the sync partly matches it, and
        // must not hide the real header that follows.
        let blocked = self
            .last_capture
            .is_some_and(|(l, s)| n < l + RETRIGGER_GAP && score.abs() < s + 0.05);
        if !blocked && score.abs() >= SYNC_THRESHOLD {
            match &mut self.peak {
                Some(p) if score.abs() > p.score => {
                    p.n = n;
                    p.score = score.abs();
                    p.sign = score.signum();
                }
                Some(_) => {}
                None => {
                    self.peak = Some(Peak {
                        n,
                        score: score.abs(),
                        sign: score.signum(),
                    })
                }
            }
        }

        // A peak is final once SPS samples pass without a higher score.
        if let Some(p) = &self.peak {
            if n >= p.n + SPS as u64 {
                let at = |m: u64| self.corr_hist[(m % 32) as usize].abs();
                let (sm, s0, sp) = (at(p.n - 1), at(p.n), at(p.n + 1));
                let den = sm - 2.0 * s0 + sp;
                let frac = if den.abs() > 1e-12 {
                    (0.5 * (sm - sp) / den).clamp(-0.5, 0.5)
                } else {
                    0.0
                };
                self.pending.push(Capture {
                    t0: p.n as f64 + frac as f64,
                    sign: p.sign,
                    score: p.score,
                    sample_index: p.n,
                    bits: Vec::with_capacity((MAX_FRAME_LEN - 8) * 8),
                    want: (STD_FRAME_LEN - 8) * 8,
                    type_checked: false,
                    adj: 0.0,
                    drift: 0.0,
                });
                let (pn, psign, pscore) = (p.n, p.sign, p.score);
                if self.last_capture.is_none() {
                    self.look_back(pn as f64 + frac as f64, psign, pscore);
                }
                self.last_capture = Some((pn, pscore));
                self.peak = None;
            }
        }
    }

    /// At the first sync of the stream, read the frame sent one second
    /// earlier from the stream start: when the recording or channel began
    /// inside it, its sync header and the first bytes (the Reed-Solomon
    /// parity) are missing but the data blocks usually aren't. Missing bits
    /// are 0 (no confidence), so the decoder erases them; the block CRCs
    /// decide whether anything is reported.
    fn look_back(&mut self, t0: f64, sign: f32, score: f32) {
        let Some(head) = self.head.take() else {
            return;
        };
        let tb = t0 - FRAME_PERIOD;
        // Sync end before the stream start (so its own sync wasn't heard),
        // and some data after it.
        if tb >= 0.0 || tb + ((STD_FRAME_LEN - 8) * 8 * SPS) as f64 <= 0.0 {
            return;
        }
        let w = -std::f64::consts::TAU * self.carrier_hz / crate::CHANNEL_RATE;
        let z: Vec<Complex<f32>> = head
            .iter()
            .enumerate()
            .map(|(k, &x)| {
                let p = w * k as f64;
                x * Complex::new(p.cos() as f32, p.sin() as f32)
            })
            .collect();
        let detect = |start: f64| -> f32 {
            if start < 0.0 || start as usize + WINDOW > z.len() {
                return 0.0;
            }
            let start = start as usize;
            let mut best = [0f32; 2];
            let mid = PATTERN_BITS / 2;
            for (p, r) in self.refs.iter().enumerate() {
                let mut acc = Complex::new(0f32, 0f32);
                for (k, rv) in r.iter().enumerate() {
                    acc += z[start + k] * rv;
                }
                let m = acc.norm();
                let bit = (p >> mid) & 1;
                if m > best[bit] {
                    best[bit] = m;
                }
            }
            best[1] * best[1] - best[0] * best[0]
        };
        let bit_at_from = |tb: f64, b: usize| -> f32 {
            let t = tb + ((b + 1) * SPS) as f64;
            let start = (t - (SPS as f64 - 1.0) / 2.0 - (WINDOW as f64) / 2.0).round();
            detect(start) * sign
        };
        // Frames start a second apart only to a few ms (+/- 15 bits), so
        // find the start where the STATUS block (always sent, right after
        // the parity) passes its CRC, nearest to one second first.
        let status_ok = |tb: f64| -> bool {
            let (from, to) = (POS_STATUS, POS_STATUS + 2 + STATUS_LEN + 2);
            let mut bytes: Vec<u8> = (from..to)
                .map(|i| {
                    (0..8).fold(0u8, |b, k| {
                        b | (((bit_at_from(tb, (i - 8) * 8 + k) > 0.0) as u8) << k)
                    })
                })
                .collect();
            whitening::xor_mask(&mut bytes, from);
            let body = &bytes[2..2 + STATUS_LEN];
            bytes[0] == 0x79
                && bytes[1] as usize == STATUS_LEN
                && crate::crc::crc16(body)
                    == u16::from_le_bytes([bytes[2 + STATUS_LEN], bytes[3 + STATUS_LEN]])
        };
        let Some(tb) = (0..=LOOK_BACK_SLACK)
            .step_by(2)
            .flat_map(|d| [tb + d as f64, tb - d as f64])
            .find(|&t| status_ok(t))
        else {
            return;
        };
        let bit_at = |b: usize| bit_at_from(tb, b);
        let mut want = (STD_FRAME_LEN - 8) * 8;
        let off = (POS_FRAME_TYPE - 8) * 8;
        let ty: Vec<f32> = (off..off + 8).map(bit_at).collect();
        if ty.iter().all(|v| *v != 0.0) {
            let mut b = 0u8;
            for (k, v) in ty.iter().enumerate() {
                b |= ((*v > 0.0) as u8) << k;
            }
            b ^= whitening::MASK[POS_FRAME_TYPE % whitening::MASK.len()];
            if (b ^ 0xF0).count_ones() < (b ^ 0x0F).count_ones() {
                want = (MAX_FRAME_LEN - 8) * 8;
            }
        }
        let bits: Vec<f32> = (0..want).map(bit_at).collect();
        let mut mags: Vec<f32> = bits.iter().map(|v| v.abs()).filter(|v| *v > 0.0).collect();
        if mags.is_empty() {
            return;
        }
        let mid = mags.len() / 2;
        let median = *mags.select_nth_unstable_by(mid, f32::total_cmp).1;
        let scale = if median > 0.0 { 1.0 / median } else { 1.0 };
        let mut soft = Vec::with_capacity(SYNC_BITS + bits.len());
        soft.extend(self.sync.iter().map(|s| s * 4.0));
        soft.extend(bits.iter().map(|v| v * scale));
        self.back.push(SoftFrame {
            soft,
            sample_index: 0,
            sync_score: score,
        });
    }

    fn feed_captures(&mut self, out: &mut Vec<SoftFrame>) {
        let n = self.n as f64;
        let mut i = 0;
        while i < self.pending.len() {
            loop {
                let c = &self.pending[i];
                // `t` is the end of the bit's symbol (the tone correlator
                // peak); the detector window is centered on its middle.
                let t = c.t0 + ((c.bits.len() + 1) * SPS) as f64 + c.adj;
                let start = (t - (SPS as f64 - 1.0) / 2.0 - (WINDOW as f64) / 2.0).round();
                if start + WINDOW as f64 > n + 1.0 || c.bits.len() >= c.want {
                    break;
                }
                let v = self.detect(start as u64) * c.sign;
                // Early-late timing error from the tone correlator: a window
                // that is late takes in part of the next symbol, an early one
                // part of the previous; where the neighbor differs, that
                // shrinks the value.
                let late = self.hist_interp(t + TIMING_PROBE).abs();
                let early = self.hist_interp(t - TIMING_PROBE).abs();
                let here = self.hist_interp(t).abs();
                let err = ((late - early) / (here + early + late + 1e-12)) as f64;
                let c = &mut self.pending[i];
                c.drift = (c.drift + TIMING_KI * err).clamp(-0.05, 0.05);
                c.adj = (c.adj + TIMING_KP * err + c.drift).clamp(-(SPS as f64), SPS as f64);
                c.bits.push(v);
                // Decide the frame length once the type byte is in.
                if !c.type_checked && c.bits.len() >= (POS_FRAME_TYPE - 7) * 8 {
                    c.type_checked = true;
                    let off = (POS_FRAME_TYPE - 8) * 8;
                    let mut b = 0u8;
                    for k in 0..8 {
                        b |= ((c.bits[off + k] > 0.0) as u8) << k;
                    }
                    b ^= whitening::MASK[POS_FRAME_TYPE % whitening::MASK.len()];
                    if (b ^ 0xF0).count_ones() < (b ^ 0x0F).count_ones() {
                        c.want = (MAX_FRAME_LEN - 8) * 8;
                    }
                }
            }
            if self.pending[i].bits.len() >= self.pending[i].want {
                let c = self.pending.swap_remove(i);
                // Scale so a typical bit is about 1.0.
                let mut mags: Vec<f32> = c.bits.iter().map(|v| v.abs()).collect();
                let mid = mags.len() / 2;
                let median = *mags.select_nth_unstable_by(mid, f32::total_cmp).1;
                let scale = if median > 0.0 { 1.0 / median } else { 1.0 };
                let mut soft = Vec::with_capacity(SYNC_BITS + c.bits.len());
                soft.extend(self.sync.iter().map(|s| s * 4.0));
                soft.extend(c.bits.iter().map(|v| v * scale));
                out.push(SoftFrame {
                    soft,
                    sample_index: c.sample_index,
                    sync_score: c.score,
                });
            } else {
                i += 1;
            }
        }
    }
}

/// Conjugated reference waveforms for every `PATTERN_BITS` pattern, cut to
/// the `WINDOW` samples centered on the middle bit. Pattern bit `i` is bit
/// `i` of the index (bit 0 earliest).
fn reference_waveforms() -> Vec<[Complex<f32>; WINDOW]> {
    let rate = crate::CHANNEL_RATE;
    (0..1usize << PATTERN_BITS)
        .map(|p| {
            let bits: Vec<u8> = (0..PATTERN_BITS).map(|i| ((p >> i) & 1) as u8).collect();
            let iq = crate::modulate::modulate_iq(&bits, rate, 0.0, 1.0);
            // modulate_iq centers symbol k at sample (k + 2) * SPS.
            let center = (PATTERN_BITS / 2 + 2) * SPS;
            let first = center - WINDOW / 2;
            let mut r = [Complex::new(0f32, 0f32); WINDOW];
            for (k, v) in r.iter_mut().enumerate() {
                *v = iq[first + k].conj();
            }
            r
        })
        .collect()
}

impl Default for Rs41SoftDemod {
    fn default() -> Self {
        Self::new()
    }
}
