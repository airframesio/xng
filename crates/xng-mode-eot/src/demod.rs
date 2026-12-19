//! EOT/HOT 1200-baud AFSK demodulator.
//!
//! On air EOT/HOT is narrowband FM carrying **audio FSK** (FFSK): 1200 bit/s
//! NRZ, mark (logical 1) on a 1200 Hz tone and space (logical 0) on 1800 Hz.
//! That is what the public decoders do: PyEOT's GNU Radio flowgraph FM
//! demodulates to audio, shifts the audio down by 1500 Hz, runs a quadrature
//! (frequency) demod and slices at 1200 bit/s, with no Manchester step; the
//! frame-sync hunt runs straight on those bits. The PyEOT sample recording
//! (`demo3eot.wav`) shows the same thing: all its energy sits between 900 and
//! 2100 Hz.
//!
//! Chain, for audio at any rate (the IQ path feeds its FM-discriminator audio;
//! WAV recordings go in directly):
//!
//! - mark and space tone correlators, each a one-bit sliding window,
//! - two slicers: raw `|mark| - |space|`, and the same with each tone
//!   normalised by its own peak envelope (de-emphasised or pre-emphasised audio
//!   tilts one tone well below the other),
//! - [`PHASES`] bit-clock phases per slicer, free running at 1200 bit/s (a
//!   packet is 91 bits, so crystal clock error never slips a bit inside one),
//! - each lane hunts `101010` + the 11-bit frame sync (one error allowed in
//!   each) and hands the 74-bit packet to the BCH check, which may repair up
//!   to two bit errors. Hunt errors and repaired bits share one budget of
//!   two.
//!
//! A packet that is not exact (a hunt error or a repaired bit) must also pass
//! two more checks, because every lane tries every bit offset and so hands the
//! BCH decoder a steady stream of words, some of which land within two bits
//! of a codeword:
//!
//! - a real bit sync behind it: an alternating run of at least
//!   [`MIN_BIT_SYNC_RUN`] bits somewhere in the [`PREAMBLE_BITS`] before the
//!   frame sync (a repeater heard off air sends a short non-alternating
//!   pattern between the two, so the run need not touch the frame sync);
//! - for a repair of two bits, both bits flipped must be among the
//!   [`WEAK_BITS`] least confident of the 63 (by the slicer output over the
//!   last half bit). A random word's nearest codeword is reached through
//!   confident bits as often as not; real noise errors sit on weak bits.
//!   One-bit repairs are exempt: real single errors on confident bits
//!   (interference) are common off air.
//!
//! The same packet seen by several lanes is reported once. Lanes finish a
//! burst within about a bit of each other, so a packet is held for
//! [`HOLD_BITS`] while the other lanes vote on its unchecked trailer, each
//! weighted by its trailer margin over the median margin of its 63 checked
//! bits. If no lane reads the trailer with a positive margin, or the votes
//! cancel exactly, it is left out (unknown). [`AfskDemod::finish`] reports
//! the packets still held when the input ends. A later burst with the same 74 bits is a separate copy: it is
//! folded only if its trailer matches too, so a direct copy and a repeater
//! copy are both reported.

use crate::{bch, frame, hot};

/// Data rate, bit/s.
pub const BAUD: f64 = 1200.0;
/// Mark tone (logical 1), Hz.
pub const MARK_HZ: f64 = 1200.0;
/// Space tone (logical 0), Hz.
pub const SPACE_HZ: f64 = 1800.0;
/// Bit-clock phases tried per slicer.
pub const PHASES: usize = 8;
/// Slicers per phase (raw and envelope-normalised).
const SLICERS: usize = 2;
/// Bits before the frame sync searched for the bit-sync run.
pub const PREAMBLE_BITS: usize = 96;
/// Shortest alternating run that counts as a bit sync for a packet that is
/// not exact.
pub const MIN_BIT_SYNC_RUN: usize = 16;
/// A two-bit repair must only flip bits among this many least confident.
pub const WEAK_BITS: usize = 16;
/// Bits a lane keeps: the preamble searched, the packet, then the trailer bit.
const WINDOW: usize = PREAMBLE_BITS + frame::PACKET_BITS + 1;
/// Peak-envelope decay per sample (per-tone normalisation), as a time
/// constant in bits.
const ENV_BITS: f64 = 24.0;
/// Most bit-sync tail bits allowed to differ (the 6-bit clock tail is often
/// bent by the receiver's squelch opening).
const HUNT_MAX_ERR: u32 = 1;
/// Most frame sync bits allowed to differ.
const SYNC_MAX_ERR: u32 = 1;
/// Most hunt errors plus repaired bits in one packet.
const MAX_FIXED: u32 = 2;
/// A packet seen again within this many seconds is the same transmission.
const DEDUP_SECONDS: f64 = 0.5;
/// Reports this many bits apart or less come from one burst (all lanes
/// finish within about a bit). A second copy starts a whole burst later.
const SAME_BURST_BITS: f64 = frame::PACKET_BITS as f64 / 2.0;
/// A packet is held this many bits for the other lanes' trailer votes.
const HOLD_BITS: f64 = 2.0;

/// A packet held for trailer votes from the lanes of its burst.
struct Pending {
    /// The 74 packet bits after any repair.
    bits: Vec<u8>,
    /// Sample of the first lane's report: the packet's time.
    sample: u64,
    corrected: u32,
    /// Sum of +w (trailer 1) and -w (trailer 0) over the lanes.
    score: f64,
    /// Sum of w: zero when no lane read the trailer with a positive margin.
    weight: f64,
}

/// One packet the demod recovered.
#[derive(Debug, Clone)]
pub struct DemodPacket {
    /// The 74 packet bits (frame sync + data + check), after any BCH repair,
    /// then the trailer bit as the lanes voted it, when they could read it.
    pub bits: Vec<u8>,
    /// Bits the BCH repair flipped (0 when the check verified as received).
    pub corrected: u32,
    /// Audio sample index at which the packet ended.
    pub sample: u64,
}

struct Lane {
    clock: f64,
    bits: Vec<u8>,
    /// Slicer margin of each bit in `bits` (its confidence).
    margin: Vec<f32>,
    /// Last 24 bits, for the HOT -> EOT frame sync.
    sync: u32,
    /// HOT command bodies being collected after a frame sync.
    hot: Vec<Vec<u8>>,
}

/// One HOT -> EOT command the demod recovered.
#[derive(Debug, Clone)]
pub struct DemodCommand {
    pub command: hot::HotCommand,
    /// Audio sample index at which the command ended.
    pub sample: u64,
}

/// Most frame sync bits allowed to differ for a HOT command (the three BCH
/// copies behind it make false syncs harmless).
const HOT_SYNC_MAX_ERR: u32 = 2;

/// Streaming audio -> EOT packet demodulator.
pub struct AfskDemod {
    spb: f64,
    win: usize,
    dm: (f64, f64),
    ds: (f64, f64),
    pm: (f64, f64),
    ps: (f64, f64),
    hist_m: Vec<(f32, f32)>,
    hist_s: Vec<(f32, f32)>,
    sum_m: (f64, f64),
    sum_s: (f64, f64),
    pos: usize,
    env_m: f64,
    env_s: f64,
    env_decay: f64,
    lanes: Vec<Lane>,
    n: u64,
    rate: f64,
    /// Decided packets: bits, sample, and whether they were reported.
    recent: Vec<(Vec<u8>, u64, bool)>,
    pending: Vec<Pending>,
    recent_hot: Vec<(hot::HotCommand, u64)>,
    commands: Vec<DemodCommand>,
    /// The last half bit of slicer outputs, and their sum: a bit's margin.
    half: Vec<[f64; SLICERS]>,
    half_sum: [f64; SLICERS],
    half_pos: usize,
}

impl AfskDemod {
    /// Demod for audio at `rate` samples/s (at least 8 kS/s).
    pub fn new(rate: f64) -> Self {
        assert!(rate >= 8_000.0, "EOT audio needs >= 8 kS/s");
        let spb = rate / BAUD;
        let win = spb.round() as usize;
        let rot = |f: f64| {
            let w = std::f64::consts::TAU * f / rate;
            (w.cos(), -w.sin())
        };
        let lanes = (0..PHASES * SLICERS)
            .map(|i| Lane {
                clock: spb * (i % PHASES) as f64 / PHASES as f64,
                bits: Vec::new(),
                margin: Vec::new(),
                sync: 0,
                hot: Vec::new(),
            })
            .collect();
        Self {
            spb,
            win,
            dm: rot(MARK_HZ),
            ds: rot(SPACE_HZ),
            pm: (1.0, 0.0),
            ps: (1.0, 0.0),
            hist_m: vec![(0.0, 0.0); win],
            hist_s: vec![(0.0, 0.0); win],
            sum_m: (0.0, 0.0),
            sum_s: (0.0, 0.0),
            pos: 0,
            env_m: 1e-9,
            env_s: 1e-9,
            env_decay: (-1.0 / (ENV_BITS * spb)).exp(),
            lanes,
            n: 0,
            rate,
            recent: Vec::new(),
            pending: Vec::new(),
            recent_hot: Vec::new(),
            commands: Vec::new(),
            half: vec![[0.0; SLICERS]; (win / 2).max(1)],
            half_sum: [0.0; SLICERS],
            half_pos: 0,
        }
    }

    /// Feed audio samples; returns the packets completed in them.
    pub fn process(&mut self, audio: &[f32], out: &mut Vec<DemodPacket>) {
        for &a in audio {
            let a = a as f64;
            // Tone oscillators (renormalised now and then to stop drift).
            self.pm = cmul(self.pm, self.dm);
            self.ps = cmul(self.ps, self.ds);
            if self.n.is_multiple_of(4096) {
                self.pm = unit(self.pm);
                self.ps = unit(self.ps);
            }
            let m = (a * self.pm.0, a * self.pm.1);
            let s = (a * self.ps.0, a * self.ps.1);
            let (om, os) = (self.hist_m[self.pos], self.hist_s[self.pos]);
            self.sum_m.0 += m.0 - om.0 as f64;
            self.sum_m.1 += m.1 - om.1 as f64;
            self.sum_s.0 += s.0 - os.0 as f64;
            self.sum_s.1 += s.1 - os.1 as f64;
            self.hist_m[self.pos] = (m.0 as f32, m.1 as f32);
            self.hist_s[self.pos] = (s.0 as f32, s.1 as f32);
            self.pos = (self.pos + 1) % self.win;
            if self.n.is_multiple_of(8192) {
                // Re-sum the windows so float error never accumulates.
                self.sum_m = self
                    .hist_m
                    .iter()
                    .fold((0.0, 0.0), |s, v| (s.0 + v.0 as f64, s.1 + v.1 as f64));
                self.sum_s = self
                    .hist_s
                    .iter()
                    .fold((0.0, 0.0), |s, v| (s.0 + v.0 as f64, s.1 + v.1 as f64));
            }
            let mm = self.sum_m.0.hypot(self.sum_m.1);
            let ms = self.sum_s.0.hypot(self.sum_s.1);
            self.env_m = (self.env_m * self.env_decay).max(mm);
            self.env_s = (self.env_s * self.env_decay).max(ms);
            let soft = [mm - ms, mm / self.env_m - ms / self.env_s];
            let old = self.half[self.half_pos];
            for k in 0..SLICERS {
                self.half_sum[k] += soft[k] - old[k];
            }
            self.half[self.half_pos] = soft;
            self.half_pos = (self.half_pos + 1) % self.half.len();
            if self.n.is_multiple_of(8192) {
                self.half_sum = self.half.iter().fold([0.0; SLICERS], |s, v| [s[0] + v[0], s[1] + v[1]]);
            }
            self.n += 1;

            if !self.pending.is_empty() {
                self.release(out, false);
            }
            for li in 0..self.lanes.len() {
                let lane = &mut self.lanes[li];
                lane.clock += 1.0;
                if lane.clock < self.spb {
                    continue;
                }
                lane.clock -= self.spb;
                let bit = (soft[li / PHASES] > 0.0) as u8;
                lane.bits.push(bit);
                // Margin: the slicer output over the last half bit, signed
                // so that it is negative when it disagrees with the bit.
                let sum = self.half_sum[li / PHASES];
                lane.margin.push(if bit == 1 { sum } else { -sum } as f32);
                // HOT -> EOT commands: collect the three blocks after each
                // frame sync and decode them.
                for body in lane.hot.iter_mut() {
                    body.push(bit);
                }
                if lane.hot.first().is_some_and(|b| b.len() >= hot::BODY_BITS) {
                    let body = lane.hot.remove(0);
                    if let Some(cmd) = hot::parse_body(&body) {
                        let n = self.n;
                        let horizon = (DEDUP_SECONDS * self.rate) as u64;
                        self.recent_hot.retain(|(_, at)| n - at < horizon);
                        let same = |c: &hot::HotCommand| c.unit_addr == cmd.unit_addr && c.command == cmd.command;
                        if !self.recent_hot.iter().any(|(c, _)| same(c)) {
                            self.recent_hot.push((cmd.clone(), n));
                            self.commands.push(DemodCommand { command: cmd, sample: n });
                        }
                    }
                }
                lane.sync = ((lane.sync << 1) | bit as u32) & ((1 << hot::HOT_SYNC_BITS) - 1);
                if (lane.sync ^ hot::HOT_SYNC).count_ones() <= HOT_SYNC_MAX_ERR && lane.hot.len() < 4 {
                    lane.hot.push(Vec::with_capacity(hot::BODY_BITS));
                }
                if lane.bits.len() > 4 * WINDOW {
                    let cut = lane.bits.len() - WINDOW;
                    lane.bits.drain(..cut);
                    lane.margin.drain(..cut);
                }
                if lane.bits.len() < frame::BIT_SYNC_TAIL.len() + frame::PACKET_BITS + 1 {
                    continue;
                }
                // The newest bit is the trailer, which follows the packet and
                // is outside the check.
                let end = lane.bits.len() - 1;
                let at = lane.bits.len().saturating_sub(WINDOW);
                if let Some((bits, corrected)) = check_window(&lane.bits[at..end], &lane.margin[at..end]) {
                    let w = trailer_weight(lane.margin[end], &lane.margin[end - 63..end]);
                    let vote = if lane.bits[end] == 1 { w } else { -w };
                    let hold = (HOLD_BITS * self.spb) as u64;
                    let n = self.n;
                    match self.pending.iter_mut().find(|p| p.bits == bits && n - p.sample <= hold) {
                        Some(p) => {
                            p.score += vote;
                            p.weight += w;
                            p.corrected = p.corrected.min(corrected);
                        }
                        None => self.pending.push(Pending { bits, sample: n, corrected, score: vote, weight: w }),
                    }
                }
            }
        }
    }
}

impl AfskDemod {
    /// End of input: report the packets still held for trailer votes.
    pub fn finish(&mut self, out: &mut Vec<DemodPacket>) {
        self.release(out, true);
    }

    /// Report the held packets whose vote is over (all of them when `all`):
    /// decide each trailer, then drop repeats. A folded packet is remembered
    /// too, so a late lane of the same burst folds into it rather than into
    /// an older copy.
    fn release(&mut self, out: &mut Vec<DemodPacket>, all: bool) {
        let hold = (HOLD_BITS * self.spb) as u64;
        let burst = (SAME_BURST_BITS * self.spb) as u64;
        let horizon = (DEDUP_SECONDS * self.rate) as u64;
        let n = self.n;
        let mut i = 0;
        while i < self.pending.len() {
            if !all && n - self.pending[i].sample <= hold {
                i += 1;
                continue;
            }
            let p = self.pending.remove(i);
            let mut bits = p.bits;
            if p.weight > 0.0 && p.score != 0.0 {
                bits.push((p.score > 0.0) as u8);
            }
            self.recent.retain(|(_, at, _)| p.sample.saturating_sub(*at) < horizon);
            // A folded copy only absorbs late lanes of its own burst; the
            // dedup horizon runs from the copy that was reported.
            let repeat = self.recent.iter().any(|(b, at, reported)| {
                let ago = p.sample.saturating_sub(*at);
                (*reported || ago <= burst) && is_repeat(b, ago, &bits, burst)
            });
            self.recent.push((bits.clone(), p.sample, !repeat));
            if !repeat {
                out.push(DemodPacket { bits, corrected: p.corrected, sample: p.sample });
            }
        }
    }

    /// HOT -> EOT commands completed since the last call.
    pub fn take_commands(&mut self) -> Vec<DemodCommand> {
        std::mem::take(&mut self.commands)
    }
}

/// Test the newest bits of a lane (up to [`PREAMBLE_BITS`] searched for the
/// bit sync, then the packet) and the slicer margin of each bit: returns the
/// repaired packet bits and the number of bits fixed.
fn check_window(w: &[u8], margin: &[f32]) -> Option<(Vec<u8>, u32)> {
    let sync_at = w.len() - frame::PACKET_BITS;
    let tail = &w[sync_at - frame::BIT_SYNC_TAIL.len()..sync_at];
    let tail_err = hamming(tail, &frame::BIT_SYNC_TAIL);
    if tail_err > HUNT_MAX_ERR {
        return None;
    }
    let sync_err = hamming(&w[sync_at..sync_at + frame::FRAME_SYNC.len()], &frame::FRAME_SYNC);
    if sync_err > SYNC_MAX_ERR || tail_err + sync_err > MAX_FIXED {
        return None;
    }
    let mut packet = w[sync_at..].to_vec();
    packet[..frame::FRAME_SYNC.len()].copy_from_slice(&frame::FRAME_SYNC);
    let protected = frame::DATA_START..frame::PACKET_BITS;
    let corrected = bch::repair(&mut packet[protected.clone()])?;
    if corrected + tail_err + sync_err > MAX_FIXED {
        return None;
    }
    if corrected + tail_err + sync_err > 0 {
        if longest_alternating_run(&w[..sync_at]) < MIN_BIT_SYNC_RUN {
            return None;
        }
        if corrected >= 2 {
            let start = sync_at + frame::DATA_START;
            let mut order: Vec<usize> = (0..protected.len()).collect();
            order.sort_by(|&a, &b| margin[start + a].total_cmp(&margin[start + b]));
            let weak = &order[..WEAK_BITS];
            let flipped = |i: &usize| packet[frame::DATA_START + i] != w[start + i];
            if (0..protected.len()).filter(flipped).any(|i| !weak.contains(&i)) {
                return None;
            }
        }
    }
    Some((packet, corrected))
}

fn hamming(a: &[u8], b: &[u8]) -> u32 {
    a.iter().zip(b).filter(|(x, y)| x != y).count() as u32
}

/// Length of the longest run of alternating bits (`0101...`) in `bits`.
fn longest_alternating_run(bits: &[u8]) -> usize {
    let mut best = bits.len().min(1);
    let mut run = 1;
    for i in 1..bits.len() {
        run = if bits[i] != bits[i - 1] { run + 1 } else { 1 };
        best = best.max(run);
    }
    best
}

fn cmul(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}

fn unit(a: (f64, f64)) -> (f64, f64) {
    let m = a.0.hypot(a.1);
    (a.0 / m, a.1 / m)
}

/// True when a packet `bits` (74 checked bits, then the trailer when known)
/// repeats `prev`, seen `ago` samples earlier inside the dedup horizon.
/// Within one burst (`ago <= burst`) only the checked bits count. Across
/// bursts the trailer counts too, so a direct copy (1) and a repeater copy
/// (0) are kept apart; an unknown trailer matches either.
fn is_repeat(prev: &[u8], ago: u64, bits: &[u8], burst: u64) -> bool {
    let n = frame::PACKET_BITS;
    if prev[..n] != bits[..n] {
        return false;
    }
    ago <= burst
        || match (prev.get(n), bits.get(n)) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
}

/// A lane's trailer vote weight: its trailer margin over the median margin
/// of the 63 checked bits (the two slicers have different scales), or 0
/// when the margin disagrees with the bit it read.
fn trailer_weight(trailer: f32, checked: &[f32]) -> f64 {
    let mut m: Vec<f32> = checked.iter().map(|v| v.abs()).collect();
    let mid = m.len() / 2;
    let (_, med, _) = m.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    if trailer <= 0.0 || *med <= 0.0 {
        0.0
    } else {
        (trailer / *med) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailer_weight_needs_a_margin_that_agrees() {
        let checked = [2.0f32; 63];
        assert_eq!(trailer_weight(-1.0, &checked), 0.0);
        assert_eq!(trailer_weight(0.0, &checked), 0.0);
        assert!((trailer_weight(3.0, &checked) - 1.5).abs() < 1e-9);
    }

    #[test]
    fn repeat_ignores_the_trailer_within_one_burst_only() {
        let mut a = vec![0u8; frame::PACKET_BITS];
        a[20] = 1;
        let (mut direct, mut relayed) = (a.clone(), a.clone());
        direct.push(1);
        relayed.push(0);
        let burst = 100;
        // Lanes of one burst that read the trailer differently: one report.
        assert!(is_repeat(&direct, 3, &relayed, burst));
        // A later copy: same trailer folds, a different trailer is reported.
        assert!(is_repeat(&direct, 5000, &direct, burst));
        assert!(!is_repeat(&direct, 5000, &relayed, burst));
        // An unknown trailer (74 bits only) matches either.
        assert!(is_repeat(&direct, 5000, &a, burst));
        assert!(is_repeat(&a, 5000, &relayed, burst));
        // Different checked bits never fold.
        let mut b = direct.clone();
        b[21] = 1;
        assert!(!is_repeat(&direct, 3, &b, burst));
    }

    /// A valid 74-bit packet with pseudo-random data.
    fn packet() -> Vec<u8> {
        let mut x: u32 = 0x2545_F491;
        let data: Vec<u8> = (0..45)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x & 1) as u8
            })
            .collect();
        let mut p = frame::FRAME_SYNC.to_vec();
        p.extend(&data);
        p.extend(bch::ciphered_check(&data));
        p
    }

    /// `lead` (bit sync and anything after it), then `p`; every bit at
    /// margin 1, except the protected bits listed in `weak` at 0.1.
    fn window(lead: &[u8], p: &[u8], weak: &[usize]) -> (Vec<u8>, Vec<f32>) {
        let mut w = lead.to_vec();
        w.extend_from_slice(p);
        let mut m = vec![1.0; w.len()];
        for &i in weak {
            m[lead.len() + frame::DATA_START + i] = 0.1;
        }
        (w, m)
    }

    /// `n` bits of alternating bit sync ending `...1010`.
    fn bit_sync(n: usize) -> Vec<u8> {
        (0..n).map(|i| (n - i).is_multiple_of(2) as u8).collect()
    }

    fn flip(p: &[u8], at: &[usize]) -> Vec<u8> {
        let mut p = p.to_vec();
        for &i in at {
            p[i] ^= 1;
        }
        p
    }

    #[test]
    fn exact_packet_needs_only_the_hunt_tail() {
        let p = packet();
        let (w, m) = window(&bit_sync(6), &p, &[]);
        assert_eq!(check_window(&w, &m), Some((p, 0)));
    }

    #[test]
    fn sync_error_needs_a_bit_sync() {
        let p = packet();
        let bad = flip(&p, &[4]);
        let (w, m) = window(&bit_sync(6), &bad, &[]);
        assert_eq!(check_window(&w, &m), None);
        let (w, m) = window(&bit_sync(40), &bad, &[]);
        // Reported with the frame sync as it should be, at cost 1.
        assert_eq!(check_window(&w, &m), Some((p, 0)));
    }

    #[test]
    fn bit_sync_may_end_before_the_hunt_tail() {
        // A repeater heard off air sends 16 non-alternating bits between the
        // bit sync and the frame sync; the hunt tail is the last 6 of them.
        let mut lead = bit_sync(40);
        lead.extend([0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 1, 0, 1, 0, 1, 0]);
        let p = packet();
        let (w, m) = window(&lead, &flip(&p, &[30]), &[]);
        assert_eq!(check_window(&w, &m), Some((p, 1)));
    }

    #[test]
    fn two_bit_repair_must_flip_weak_bits() {
        let p = packet();
        let at = frame::DATA_START;
        let bad = flip(&p, &[at + 5, at + 50]);
        let (w, m) = window(&bit_sync(40), &bad, &[5, 50]);
        assert_eq!(check_window(&w, &m), Some((p.clone(), 2)));
        // The same errors on confident bits.
        let (w, m) = window(&bit_sync(40), &bad, &[5]);
        assert_eq!(check_window(&w, &m), None);
        // A one-bit repair on a confident bit is fine.
        let (w, m) = window(&bit_sync(40), &flip(&p, &[at + 5]), &[]);
        assert_eq!(check_window(&w, &m), Some((p, 1)));
    }

    #[test]
    fn hunt_errors_and_repairs_share_the_budget() {
        let p = packet();
        let at = frame::DATA_START;
        let bad = flip(&p, &[2, at + 5, at + 50]);
        let (w, m) = window(&bit_sync(40), &bad, &[5, 50]);
        assert_eq!(check_window(&w, &m), None);
    }

    #[test]
    fn alternating_run() {
        assert_eq!(longest_alternating_run(&[]), 0);
        assert_eq!(longest_alternating_run(&[1]), 1);
        assert_eq!(longest_alternating_run(&[1, 1, 0, 1, 0, 0, 1]), 4);
        assert_eq!(longest_alternating_run(&bit_sync(69)), 69);
    }

    #[test]
    fn tones_and_rate_match_pyeot() {
        // PyEOT shifts the audio by 1500 Hz (midway between the tones) and
        // runs its clock recovery at 1200 bit/s.
        assert_eq!((MARK_HZ + SPACE_HZ) / 2.0, 1500.0);
        assert_eq!(BAUD, 1200.0);
    }
}
