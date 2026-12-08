//! Multi-slicer Bell 202 AFSK1200 demodulator with reliability-guided bit
//! repair.
//!
//! Real APRS audio rarely has equal mark and space levels: transmitters
//! pre-emphasize (or not), receivers de-emphasize (or not), and the result is
//! a 2200 Hz tone anywhere from about 10 dB weaker to 6 dB stronger than the
//! 1200 Hz tone. A single detector with one fixed mark/space balance loses the
//! packets at the far ends of that range, and one bit clock loses packets whose
//! timing it picked up badly. So this demodulator runs one shared front end and
//! several cheap *slicers* behind it:
//!
//! 1. **Band-pass** the audio to the AFSK band (800-2600 Hz, 4 bits long).
//! 2. **Tone detectors**: mix with the 1200 Hz and 2200 Hz tones and low-pass
//!    over 1.4 bits with a flat window, giving the mark and space
//!    amplitudes.
//! 3. **Per-tone AGC**: each amplitude is scaled by its own peak/valley
//!    tracker, which takes out most of the emphasis tilt by itself.
//! 4. **Slicers**: each compares `mark - g * space` for its own balance `g`
//!    (normalized and raw variants), with its own bit clock (a soft PLL pulled
//!    toward the observed transitions) and its own HDLC deframer.
//! 5. **Repair**: a frame whose FCS fails, and that no slicer decoded, is
//!    repaired from the failed copies the slicers made of it: each copy
//!    alone, then the soft vote of the copies of equal length. Repair flips
//!    line symbols, least reliable first (decision closest to zero): every
//!    single symbol, every pair among the weakest 20, every triple among the
//!    weakest 10 and every set of four among the weakest 12. A repaired frame
//!    must pass the FCS *and* look like a real AX.25 UI frame (callsign
//!    characters, SSID octets, control and PID, APRS-like text), which keeps
//!    CRC coincidences out.
//! 6. Frames found by more than one slicer are reported once.
//!
//! This is a clean-room design: the ideas (several balances, bit repair) are
//! widely described for AFSK modems; no other decoder's code was used.

use std::collections::VecDeque;
use std::f32::consts::PI;

/// AFSK baud rate (Bell 202).
pub const BAUD: f32 = 1200.0;
/// Mark tone, Hz.
pub const MARK_HZ: f32 = 1200.0;
/// Space tone, Hz.
pub const SPACE_HZ: f32 = 2200.0;

/// Frames shorter than this (address 14 + control + FCS) are not AX.25.
const MIN_FRAME: usize = 17;
/// AX.25 frames longer than this are not expected (256-byte info + 10 addresses).
const MAX_FRAME: usize = 340;
/// Pair-flip search depth (weakest symbols).
const FIX_PAIR: usize = 20;
/// Triple-flip search depth (weakest symbols).
const FIX_TRIPLE: usize = 10;
/// Quadruple-flip search depth (weakest symbols).
const FIX_QUAD: usize = 12;

/// One slicer configuration.
#[derive(Clone, Copy, Debug)]
struct SlicerCfg {
    /// Space weight in the decision `mark - g * space`.
    space_gain: f32,
    /// Use the AGC-normalized amplitudes (true) or the raw ones (false).
    normalized: bool,
    /// PLL pull toward a transition (fraction of the phase error).
    pull: f32,
    /// Bit-clock phase a transition is pulled to (0.5 = sample mid-bit).
    phase: f32,
}

/// Default slicer set: AGC-normalized slicers across the emphasis range plus
/// raw-amplitude slicers that cope with signals the AGC has not settled on.
const SLICERS: &[SlicerCfg] = &[
    SlicerCfg {
        space_gain: 1.0,
        normalized: true,
        pull: 0.35,
        phase: 0.5,
    },
    SlicerCfg {
        space_gain: 0.7,
        normalized: true,
        pull: 0.35,
        phase: 0.5,
    },
    SlicerCfg {
        space_gain: 1.4,
        normalized: true,
        pull: 0.35,
        phase: 0.5,
    },
    SlicerCfg {
        space_gain: 0.5,
        normalized: true,
        pull: 0.35,
        phase: 0.5,
    },
    SlicerCfg {
        space_gain: 2.0,
        normalized: true,
        pull: 0.35,
        phase: 0.5,
    },
    SlicerCfg {
        space_gain: 1.0,
        normalized: true,
        pull: 0.175,
        phase: 0.5,
    },
    SlicerCfg {
        space_gain: 1.0,
        normalized: false,
        pull: 0.35,
        phase: 0.5,
    },
    SlicerCfg {
        space_gain: 0.5,
        normalized: false,
        pull: 0.35,
        phase: 0.5,
    },
    SlicerCfg {
        space_gain: 2.0,
        normalized: false,
        pull: 0.35,
        phase: 0.5,
    },
    SlicerCfg {
        space_gain: 1.0,
        normalized: true,
        pull: 0.1,
        phase: 0.5,
    },
    SlicerCfg {
        space_gain: 1.0,
        normalized: false,
        pull: 0.1,
        phase: 0.5,
    },
];

/// A deframed frame candidate whose FCS failed: kept briefly so it can be
/// repaired if no slicer decoded the same transmission.
struct Pending {
    end: u64,
    reference: u8,
    syms: Vec<u8>,
    conf: Vec<f32>,
}

/// HDLC deframer that keeps the line symbols (and their reliabilities) of the
/// frame in progress so a failed frame can be repaired.
struct SoftDeframer {
    prev_sym: u8,
    shift: u8,
    ones: u32,
    syms: Vec<u8>,
    conf: Vec<f32>,
    /// Index in `syms` of the first symbol after the opening flag.
    start: Option<usize>,
}

/// What a deframer produced at a flag.
enum Deframed {
    Good(Vec<u8>),
    Bad {
        reference: u8,
        syms: Vec<u8>,
        conf: Vec<f32>,
    },
}

impl SoftDeframer {
    fn new() -> Self {
        Self {
            prev_sym: 0,
            shift: 0,
            ones: 0,
            syms: Vec::new(),
            conf: Vec::new(),
            start: None,
        }
    }

    fn push(&mut self, sym: u8, conf: f32) -> Option<Deframed> {
        let bit = u8::from(sym == self.prev_sym);
        self.prev_sym = sym;
        self.syms.push(sym);
        self.conf.push(conf);
        self.shift = (self.shift >> 1) | (bit << 7);
        if bit == 1 {
            self.ones += 1;
            if self.ones >= 7 {
                // Abort / idle: nothing in progress.
                self.start = None;
            }
        } else {
            self.ones = 0;
        }
        let mut result = None;
        if self.shift == 0x7e {
            let len = self.syms.len();
            if let Some(start) = self.start {
                // Frame symbols lie between the opening flag and this flag's 8.
                if len >= start + 8 && start >= 1 {
                    let end = len - 8;
                    let n = end.saturating_sub(start);
                    if (MIN_FRAME * 8..=MAX_FRAME * 10).contains(&n) {
                        let reference = self.syms[start - 1];
                        let syms = &self.syms[start..end];
                        match decode_symbols(reference, syms) {
                            Some(bytes) if xng_dsp::checksum::hdlc_frame_ok(&bytes) => {
                                result = Some(Deframed::Good(bytes));
                            }
                            _ => {
                                result = Some(Deframed::Bad {
                                    reference,
                                    syms: syms.to_vec(),
                                    conf: self.conf[start..end].to_vec(),
                                });
                            }
                        }
                    }
                }
            }
            // This flag opens the next frame: keep only its last symbol as the
            // NRZI reference.
            let last = *self.syms.last().unwrap();
            let lc = *self.conf.last().unwrap();
            self.syms.clear();
            self.conf.clear();
            self.syms.push(last);
            self.conf.push(lc);
            self.start = Some(1);
        } else if self.syms.len() > MAX_FRAME * 10 + 64 {
            // Too long for a frame: forget it, keep a short tail.
            let keep = 16;
            let cut = self.syms.len() - keep;
            self.syms.drain(..cut);
            self.conf.drain(..cut);
            self.start = None;
        } else if self.start.is_none() && self.syms.len() > 64 {
            let cut = self.syms.len() - 16;
            self.syms.drain(..cut);
            self.conf.drain(..cut);
        }
        result
    }
}

/// NRZI-decode, de-stuff and pack line symbols into octets. `None` if the bits
/// hold six ones in a row or do not end on an octet boundary.
fn decode_symbols(reference: u8, syms: &[u8]) -> Option<Vec<u8>> {
    let mut prev = reference;
    let mut ones = 0u32;
    let mut byte = 0u8;
    let mut nbits = 0u32;
    let mut out = Vec::with_capacity(syms.len() / 8 + 1);
    for &s in syms {
        let bit = u8::from(s == prev);
        prev = s;
        if bit == 1 {
            ones += 1;
            if ones >= 6 {
                return None;
            }
        } else {
            if ones == 5 {
                ones = 0;
                continue; // stuffed zero
            }
            ones = 0;
        }
        byte |= bit << nbits;
        nbits += 1;
        if nbits == 8 {
            out.push(byte);
            byte = 0;
            nbits = 0;
        }
    }
    if nbits != 0 || out.len() < MIN_FRAME || out.len() > MAX_FRAME {
        return None;
    }
    Some(out)
}

/// Strict AX.25 UI plausibility check for repaired frames: every address
/// octet must hold a callsign character (A-Z, 0-9, trailing spaces), SSID
/// octets must have their reserved bits set, and control/PID must be UI/0xF0
/// or another real PID.
pub(crate) fn plausible_ax25(frame: &[u8]) -> bool {
    if frame.len() < MIN_FRAME + 1 {
        return false;
    }
    let body = &frame[..frame.len() - 2];
    let mut i = 0;
    let mut n_addr = 0;
    loop {
        if i + 7 > body.len() {
            return false;
        }
        let a = &body[i..i + 7];
        let mut seen_space = false;
        for (k, &o) in a[..6].iter().enumerate() {
            if o & 1 != 0 {
                return false;
            }
            let c = o >> 1;
            match c {
                b'A'..=b'Z' | b'0'..=b'9' => {
                    if seen_space {
                        return false;
                    }
                }
                b' ' => {
                    if k == 0 {
                        return false;
                    }
                    seen_space = true;
                }
                _ => return false,
            }
        }
        // SSID octet: bits 5-6 are reserved and normally both set.
        if a[6] & 0x60 != 0x60 {
            return false;
        }
        n_addr += 1;
        i += 7;
        if a[6] & 1 == 1 {
            break;
        }
        if n_addr >= 10 {
            return false;
        }
    }
    if n_addr < 2 || i + 2 > body.len() {
        return false;
    }
    let control = body[i];
    let pid = body[i + 1];
    control & 0xef == 0x03 && matches!(pid, 0xf0 | 0xcc | 0xcd | 0xcf | 0x08 | 0x01 | 0x06 | 0x07)
}

/// The information field of a repaired frame must be APRS-like text: printable
/// ASCII, CR/LF, or the 0x1c-0x1f / 0x7f bytes Mic-E uses. A wrong repair that
/// still passes the CRC usually leaves a byte outside that set.
fn plausible_info(frame: &[u8]) -> bool {
    let body = &frame[..frame.len() - 2];
    let mut i = 0;
    while i + 7 <= body.len() {
        i += 7;
        if body[i - 1] & 1 == 1 {
            break;
        }
    }
    body.get(i + 2..).is_some_and(|info| {
        info.iter()
            .all(|&b| matches!(b, 0x1c..=0x7f | b'\r' | b'\n'))
    })
}

/// Repair one transmission from the failed copies the slicers made of it:
/// each copy alone, then, for copies of equal length (aligned on the closing
/// flag), their soft combination: per symbol the reliability-weighted vote of
/// the copies. Where the slicers disagree the vote is weak, so repair tries
/// those symbols first.
fn repair_cluster(cluster: &[Pending]) -> Option<Vec<u8>> {
    for p in cluster {
        if let Some(f) = repair(p) {
            return Some(f);
        }
    }
    let mut lens: Vec<usize> = cluster.iter().map(|p| p.syms.len()).collect();
    lens.sort_unstable();
    lens.dedup();
    for len in lens {
        let group: Vec<&Pending> = cluster.iter().filter(|p| p.syms.len() == len).collect();
        if group.len() < 2 {
            continue;
        }
        let mut score = vec![0.0f32; len];
        let mut refv = 0.0f32;
        for p in &group {
            for (i, (&sym, &c)) in p.syms.iter().zip(&p.conf).enumerate() {
                score[i] += if sym == 1 { c } else { -c };
            }
            refv += if p.reference == 1 { 1.0 } else { -1.0 };
        }
        let combined = Pending {
            end: group[0].end,
            reference: u8::from(refv >= 0.0),
            syms: score.iter().map(|&v| u8::from(v >= 0.0)).collect(),
            conf: score.iter().map(|v| v.abs()).collect(),
        };
        let bytes = decode_symbols(combined.reference, &combined.syms);
        if let Some(b) = bytes.filter(|b| xng_dsp::checksum::hdlc_frame_ok(b) && plausible_ax25(b))
        {
            return Some(b);
        }
        if let Some(f) = repair(&combined) {
            return Some(f);
        }
    }
    None
}

/// Try to repair a failed frame by flipping its least reliable symbols.
fn repair(p: &Pending) -> Option<Vec<u8>> {
    let mut order: Vec<usize> = (0..p.syms.len()).collect();
    order.sort_by(|&a, &b| {
        p.conf[a]
            .partial_cmp(&p.conf[b])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut syms = p.syms.clone();
    let check = |s: &[u8]| -> Option<Vec<u8>> {
        let bytes = decode_symbols(p.reference, s)?;
        (xng_dsp::checksum::hdlc_frame_ok(&bytes)
            && plausible_ax25(&bytes)
            && plausible_info(&bytes))
        .then_some(bytes)
    };
    for &i in order.iter() {
        syms[i] ^= 1;
        if let Some(b) = check(&syms) {
            return Some(b);
        }
        syms[i] ^= 1;
    }
    let k = FIX_PAIR.min(order.len());
    for a in 0..k {
        for b in a + 1..k {
            let (i, j) = (order[a], order[b]);
            syms[i] ^= 1;
            syms[j] ^= 1;
            let r = check(&syms);
            syms[i] ^= 1;
            syms[j] ^= 1;
            if r.is_some() {
                return r;
            }
        }
    }
    // Deeper: every set of 3 among the weakest 10, then of 4 among the weakest 12.
    for (depth, k) in [(3usize, FIX_TRIPLE), (4, FIX_QUAD)] {
        let k = k.min(order.len());
        if k < depth {
            continue;
        }
        let mut idx: Vec<usize> = (0..depth).collect();
        loop {
            for &a in &idx {
                syms[order[a]] ^= 1;
            }
            let r = check(&syms);
            for &a in &idx {
                syms[order[a]] ^= 1;
            }
            if r.is_some() {
                return r;
            }
            // next combination
            let mut pos = depth;
            while pos > 0 {
                pos -= 1;
                if idx[pos] < k - depth + pos {
                    idx[pos] += 1;
                    for q in pos + 1..depth {
                        idx[q] = idx[q - 1] + 1;
                    }
                    break;
                }
                if pos == 0 {
                    pos = usize::MAX;
                    break;
                }
            }
            if pos == usize::MAX {
                break;
            }
        }
    }
    None
}

struct Slicer {
    cfg: SlicerCfg,
    timing: f32,
    prev_sign: bool,
    deframer: SoftDeframer,
}

/// Peak/valley tracker for one tone amplitude.
struct Agc {
    peak: f32,
    valley: f32,
    attack: f32,
    decay: f32,
}

impl Agc {
    fn new(rate: f32) -> Self {
        // Attack within about a bit, decay over about a quarter second.
        Self {
            peak: 0.0,
            valley: 0.0,
            attack: 1200.0 / rate * 0.5,
            decay: 4.0 / rate,
        }
    }
    #[inline]
    fn update(&mut self, v: f32) -> f32 {
        if v > self.peak {
            self.peak += self.attack * (v - self.peak);
        } else {
            self.peak += self.decay * (v - self.peak);
        }
        if v < self.valley {
            self.valley += self.attack * (v - self.valley);
        } else {
            self.valley += self.decay * (v - self.valley);
        }
        let span = self.peak - self.valley;
        if span > 1e-9 {
            (v - self.valley) / span - 0.5
        } else {
            0.0
        }
    }
}

/// Counters for diagnostics and benchmarks.
#[derive(Clone, Copy, Debug, Default)]
pub struct AfskStats {
    /// Frames emitted with a good FCS straight from a slicer.
    pub clean: u64,
    /// Frames emitted after bit repair.
    pub repaired: u64,
}

/// Streaming AFSK1200 audio demodulator: real audio in, AX.25 frames out
/// (octets including the FCS, FCS already checked).
pub struct AfskAudioDemod {
    rate: f32,
    step: f32,
    bp: Vec<f32>,
    bp_hist: Vec<f32>,
    bp_pos: usize,
    /// Length of the 1.4-bit moving-average low-pass after mixing: on the
    /// WA8LMF test CD a flat window beat a Hann window, mostly on the
    /// de-emphasized track.
    lp_len: usize,
    lp_scale: f64,
    pos: usize,
    // Oscillators.
    mark_osc: (f64, f64),
    space_osc: (f64, f64),
    mark_rot: (f64, f64),
    space_rot: (f64, f64),
    // Mixed products (mark I/Q, space I/Q): rings and their running sums.
    ring: [Vec<f32>; 4],
    sums: [f64; 4],
    mark_agc: Agc,
    space_agc: Agc,
    slicers: Vec<Slicer>,
    n: u64,
    recent: VecDeque<(u64, Vec<u8>)>,
    pending: VecDeque<Pending>,
    repair: bool,
    stats: AfskStats,
}

/// Dot product in eight independent lanes, so the compiler can use SIMD
/// (a plain `zip().sum()` on f32 must add in order and runs scalar).
#[inline]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0.0f32; 8];
    let (ac, ar) = a.split_at(a.len() / 8 * 8);
    let (bc, br) = b[..a.len()].split_at(ac.len());
    for (x, y) in ac.chunks_exact(8).zip(bc.chunks_exact(8)) {
        for k in 0..8 {
            acc[k] += x[k] * y[k];
        }
    }
    let tail: f32 = ar.iter().zip(br).map(|(x, y)| x * y).sum();
    acc.iter().sum::<f32>() + tail
}

/// Unit phasor turning by `cycles` of a full turn per step.
fn phasor(cycles: f64) -> (f64, f64) {
    let (s, c) = (std::f64::consts::TAU * cycles).sin_cos();
    (c, s)
}

fn rotate(a: (f64, f64), r: (f64, f64)) -> (f64, f64) {
    (a.0 * r.0 - a.1 * r.1, a.0 * r.1 + a.1 * r.0)
}

fn renorm(a: (f64, f64)) -> (f64, f64) {
    let m = (a.0 * a.0 + a.1 * a.1).sqrt();
    (a.0 / m, a.1 / m)
}

fn bandpass(rate: f32, lo: f32, hi: f32, len: usize) -> Vec<f32> {
    let m = (len - 1) as f32 / 2.0;
    (0..len)
        .map(|i| {
            let t = i as f32 - m;
            let sinc = |f: f32| {
                if t == 0.0 {
                    2.0 * f / rate
                } else {
                    (2.0 * PI * f * t / rate).sin() / (PI * t)
                }
            };
            let w = 0.54 - 0.46 * (2.0 * PI * i as f32 / (len - 1) as f32).cos();
            (sinc(hi) - sinc(lo)) * w
        })
        .collect()
}

impl AfskAudioDemod {
    /// Build a demodulator for audio at `rate` samples per second (8 kHz or
    /// more; 38.4, 44.1 and 48 kHz are typical).
    pub fn new(rate: f32) -> Self {
        let spb = rate / BAUD;
        let lp_len = (spb * 1.4).round().max(4.0) as usize;
        let bp_len = ((spb * 4.0).round() as usize) | 1;
        let slicers = SLICERS
            .iter()
            .map(|&cfg| Slicer {
                cfg,
                timing: 0.0,
                prev_sign: false,
                deframer: SoftDeframer::new(),
            })
            .collect();
        Self {
            rate,
            step: BAUD / rate,
            bp: bandpass(rate, 800.0, 2600.0, bp_len),
            bp_hist: vec![0.0; 2 * bp_len],
            bp_pos: 0,
            lp_len,
            lp_scale: 1.0 / lp_len as f64,
            pos: 0,
            mark_osc: (1.0, 0.0),
            space_osc: (1.0, 0.0),
            mark_rot: phasor(f64::from(MARK_HZ) / f64::from(rate)),
            space_rot: phasor(f64::from(SPACE_HZ) / f64::from(rate)),
            ring: std::array::from_fn(|_| vec![0.0; lp_len]),
            sums: [0.0; 4],
            mark_agc: Agc::new(rate),
            space_agc: Agc::new(rate),
            slicers,
            n: 0,
            recent: VecDeque::new(),
            pending: VecDeque::new(),
            repair: true,
            stats: AfskStats::default(),
        }
    }

    /// Enable or disable bit repair (on by default).
    pub fn set_repair(&mut self, on: bool) {
        self.repair = on;
    }

    /// Diagnostics counters.
    pub fn stats(&self) -> AfskStats {
        self.stats
    }

    fn emit(
        &mut self,
        frame: Vec<u8>,
        at: u64,
        out: &mut Vec<(Vec<u8>, bool)>,
        repaired: bool,
    ) -> bool {
        let window = (self.rate * 0.05) as u64;
        if self
            .recent
            .iter()
            .any(|(t, f)| at.abs_diff(*t) <= window && *f == frame)
        {
            return false;
        }
        self.recent.push_back((at, frame.clone()));
        if repaired {
            self.stats.repaired += 1;
        } else {
            self.stats.clean += 1;
        }
        out.push((frame, repaired));
        true
    }

    /// Feed audio samples; returns frames whose FCS is good (octets incl. FCS).
    pub fn process(&mut self, audio: &[f32]) -> Vec<Vec<u8>> {
        self.process_marked(audio)
            .into_iter()
            .map(|(f, _)| f)
            .collect()
    }

    /// Like [`Self::process`], with each frame marked `true` when it needed
    /// bit repair.
    pub fn process_marked(&mut self, audio: &[f32]) -> Vec<(Vec<u8>, bool)> {
        let mut out = Vec::new();
        let lp_len = self.lp_len;
        let window = (self.rate * 0.05) as u64;
        for &x in audio {
            self.n += 1;
            // Band-pass.
            let blen = self.bp.len();
            self.bp_hist[self.bp_pos] = x;
            self.bp_hist[self.bp_pos + blen] = x;
            self.bp_pos = (self.bp_pos + 1) % blen;
            let y = dot(&self.bp, &self.bp_hist[self.bp_pos..self.bp_pos + blen]);
            // Mix to baseband for each tone.
            // Oscillators as rotating phasors (f64, renormalized now and
            // then), cheaper than a sin_cos per sample.
            let (mc, ms) = (self.mark_osc.0 as f32, self.mark_osc.1 as f32);
            let (sc, ss) = (self.space_osc.0 as f32, self.space_osc.1 as f32);
            self.mark_osc = rotate(self.mark_osc, self.mark_rot);
            self.space_osc = rotate(self.space_osc, self.space_rot);
            if self.n % 4096 == 0 {
                self.mark_osc = renorm(self.mark_osc);
                self.space_osc = renorm(self.space_osc);
            }
            // 1.4-bit boxcar low-pass as running sums (f64 so the sums do
            // not drift over hours of audio).
            let p = self.pos;
            let vals = [y * mc, y * ms, y * sc, y * ss];
            for (k, v) in vals.into_iter().enumerate() {
                let old = std::mem::replace(&mut self.ring[k][p], v);
                self.sums[k] += f64::from(v) - f64::from(old);
            }
            self.pos = (p + 1) % lp_len;
            let a = (self.sums[0] * self.lp_scale) as f32;
            let b = (self.sums[1] * self.lp_scale) as f32;
            let c = (self.sums[2] * self.lp_scale) as f32;
            let d = (self.sums[3] * self.lp_scale) as f32;
            let mark = (a * a + b * b).sqrt();
            let space = (c * c + d * d).sqrt();
            let mark_n = self.mark_agc.update(mark);
            let space_n = self.space_agc.update(space);
            let scale = (self.mark_agc.peak + self.space_agc.peak).max(1e-9);

            let now = self.n;
            let mut good: Vec<Vec<u8>> = Vec::new();
            for s in &mut self.slicers {
                let dec = if s.cfg.normalized {
                    mark_n - s.cfg.space_gain * space_n
                } else {
                    (mark - s.cfg.space_gain * space) / scale
                };
                let sign = dec >= 0.0;
                s.timing += self.step;
                if s.timing >= 1.0 {
                    s.timing -= 1.0;
                    match s.deframer.push(u8::from(sign), dec.abs()) {
                        Some(Deframed::Good(f)) => good.push(f),
                        Some(Deframed::Bad {
                            reference,
                            syms,
                            conf,
                        }) if self.repair => {
                            self.pending.push_back(Pending {
                                end: now,
                                reference,
                                syms,
                                conf,
                            });
                        }
                        _ => {}
                    }
                }
                if sign != s.prev_sign {
                    // The decision crosses zero about half a bit after the
                    // tone change (filter delay), i.e. at the symbol centre
                    // minus half a bit: pull the clock toward phase 0.5.
                    let mut err = s.cfg.phase - s.timing;
                    if err > 0.5 {
                        err -= 1.0;
                    } else if err < -0.5 {
                        err += 1.0;
                    }
                    s.timing += s.cfg.pull * err;
                    if s.timing < 0.0 {
                        s.timing += 1.0;
                    } else if s.timing >= 1.0 {
                        s.timing -= 1.0;
                    }
                }
                s.prev_sign = sign;
            }
            for f in good {
                self.emit(f, now, &mut out, false);
            }
            // Repair candidates once every slicer has had its chance: take the
            // failed copies of one transmission together.
            while let Some(p) = self.pending.front() {
                if now < p.end + 2 * window {
                    break;
                }
                let first = p.end;
                let mut cluster = Vec::new();
                while self
                    .pending
                    .front()
                    .is_some_and(|q| q.end <= first + window)
                {
                    cluster.push(self.pending.pop_front().unwrap());
                }
                if self.recent.iter().any(|(t, _)| t.abs_diff(first) <= window) {
                    continue; // another slicer decoded this transmission
                }
                if let Some(f) = repair_cluster(&cluster) {
                    self.emit(f, first, &mut out, true);
                }
            }
            while let Some((t, _)) = self.recent.front() {
                if now > t + 4 * window {
                    self.recent.pop_front();
                } else {
                    break;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_symbols_rejects_six_ones() {
        // Reference 0 then all-zero symbols: NRZI gives all ones -> invalid.
        assert!(decode_symbols(0, &[0u8; 200]).is_none());
    }

    #[test]
    fn plausible_rejects_garbage() {
        let mut f = vec![0x55u8; 30];
        let fcs = xng_dsp::checksum::hdlc_fcs(&f[..28]).to_le_bytes();
        f[28] = fcs[0];
        f[29] = fcs[1];
        assert!(!plausible_ax25(&f));
    }

    fn ui_frame() -> Vec<u8> {
        crate::ax25::build_ui_frame(
            ("APRS", 0),
            ("N0CALL", 9),
            &[("WIDE1", 1)],
            b"!4903.50N/07201.75W-repair test",
        )
    }

    /// Line symbols for a frame between flags, as a slicer would produce.
    fn symbols(frame: &[u8]) -> Vec<u8> {
        crate::hdlc::nrzi_encode(&crate::hdlc::frame_bits(frame, 4))
    }

    #[test]
    fn plausible_accepts_real_ui_frame() {
        assert!(plausible_ax25(&ui_frame()));
    }

    #[test]
    fn deframer_returns_good_frame() {
        let f = ui_frame();
        let mut d = SoftDeframer::new();
        let mut got = None;
        for s in symbols(&f) {
            if let Some(Deframed::Good(b)) = d.push(s, 1.0) {
                got = Some(b);
            }
        }
        assert_eq!(got.as_deref(), Some(&f[..]));
    }

    /// Two weak symbols flipped in the middle of a frame: the FCS fails, and
    /// repair flips them back because they carry the lowest reliability.
    #[test]
    fn repair_fixes_two_weak_symbols() {
        let f = ui_frame();
        let mut syms = symbols(&f);
        let mut conf = vec![1.0f32; syms.len()];
        for &i in &[150usize, 233] {
            syms[i] ^= 1;
            conf[i] = 0.01;
        }
        let mut d = SoftDeframer::new();
        let mut pending = None;
        for (s, c) in syms.iter().zip(&conf) {
            match d.push(*s, *c) {
                Some(Deframed::Bad {
                    reference,
                    syms,
                    conf,
                }) => {
                    pending = Some(Pending {
                        end: 0,
                        reference,
                        syms,
                        conf,
                    })
                }
                Some(Deframed::Good(_)) => panic!("corrupted frame passed the FCS"),
                None => {}
            }
        }
        let p = pending.expect("failed frame kept for repair");
        assert_eq!(repair(&p).as_deref(), Some(&f[..]));
    }

    /// The same damage on strong symbols is not repaired (repair only tries
    /// the weakest symbols), so confident garbage stays rejected.
    #[test]
    fn repair_ignores_confident_errors() {
        let f = ui_frame();
        let mut syms = symbols(&f);
        let mut conf: Vec<f32> = (0..syms.len())
            .map(|i| 0.1 + (i % 7) as f32 * 0.01)
            .collect();
        for &i in &[150usize, 233, 300] {
            syms[i] ^= 1;
            conf[i] = 5.0;
        }
        let mut d = SoftDeframer::new();
        for (s, c) in syms.iter().zip(&conf) {
            if let Some(Deframed::Bad {
                reference,
                syms,
                conf,
            }) = d.push(*s, *c)
            {
                assert!(repair(&Pending {
                    end: 0,
                    reference,
                    syms,
                    conf
                })
                .is_none());
            }
        }
    }
}
