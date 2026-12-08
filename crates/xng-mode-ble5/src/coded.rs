//! LE Coded PHY receiver (S=2 and S=8).
//!
//! ```text
//! channel IQ ─► preamble detector   delay-and-correlate over the 8 µs period
//!               │                   of the `00111100` preamble: carrier-offset
//!               │                   tolerant, gives the offset modulo 125 kHz
//!               ▼
//!               access address sync noncoherent correlation of the 64 known
//!               │                   coded bits (256 symbols), over timing and
//!               │                   the 125 kHz offset ambiguity
//!               ▼
//!               block 1 Viterbi     access address, coding indicator, TERM1
//!               ▼
//!               block 2 soft bits   S=8: 4-symbol pattern correlators with
//!               │                   early/late timing and carrier tracking
//!               │                   S=2: symbol-differential detection
//!               ▼
//!               Viterbi ► dewhiten ► CRC-24
//! ```
//!
//! The S=8 patterns `0011` and `1100` are orthogonal 4 µs waveforms, so each
//! coded bit is detected on IQ with a pair of matched correlators rather
//! than from a frequency discriminator, which is what keeps the receiver
//! working below 0 dB SNR where long-range packets live.

use crate::ll::{self, Phy};
use crate::modulate;
use crate::RawPacket;
use num_complex::Complex;

type C = Complex<f32>;

/// Symbols in FEC block 1 (access address, CI, TERM1 at S=8).
const BLOCK1_SYMBOLS: usize = 296;
/// Longest advertising PDU: 2-byte header + 255-byte payload.
const MAX_PDU: usize = 257;
/// Delay-and-correlate window, in preamble periods (of 10).
const WINDOW_PERIODS: usize = 9;

/// Detector settings; the defaults suit a 2.4 GHz capture with other
/// traffic on the channel.
#[derive(Debug, Clone, Copy)]
pub struct CodedParams {
    /// Normalised preamble periodicity (0..1) that starts a sync attempt.
    pub trigger: f32,
    /// Normalised access-address correlation (−1..1) needed to decode.
    pub sync: f32,
}

impl Default for CodedParams {
    fn default() -> Self {
        CodedParams { trigger: 0.035, sync: 0.12 }
    }
}

pub struct CodedDemod {
    rate: f64,
    sps: usize,
    channel: u8,
    params: CodedParams,
    buf: Vec<C>,
    /// Absolute sample index of `buf[0]`.
    base: u64,
    /// Next buffer index to test as a preamble window end.
    pos: usize,
    /// One pattern template (`1100`); `0011` is its conjugate.
    tmpl: Vec<C>,
    /// The 64 coded bits of the advertising access address.
    aa_coded: Vec<u8>,
    noise: f64,
    /// Sync attempts started by the preamble detector.
    pub triggers: u64,
    /// Packets whose block 1 decoded to the access address.
    pub synced: u64,
    pub crc_failures: u64,
}

struct Sync {
    /// Buffer index of the first block 1 sample.
    start: usize,
    cfo_hz: f64,
    quality: f32,
}

impl CodedDemod {
    pub fn new(rate: f64, channel: u8, params: CodedParams) -> Self {
        let sps = (rate / 1e6).round().max(2.0) as usize;
        // The template is the pattern alone between undeviated neighbours:
        // the average of the edge transitions it can meet.
        let tmpl = modulate::gfsk(&[1, 1, 0, 0], sps, 0.5);
        let mut st = 0;
        let aa_coded = ll::fec_encode(
            &ll::bytes_to_bits(&ll::ADV_ACCESS_ADDRESS.to_le_bytes()),
            &mut st,
        );
        CodedDemod {
            rate,
            sps,
            channel,
            params,
            buf: Vec::new(),
            base: 0,
            pos: 0,
            tmpl,
            aa_coded,
            noise: 0.0,
            triggers: 0,
            synced: 0,
            crc_failures: 0,
        }
    }

    fn block(&self) -> usize {
        4 * self.sps
    }

    /// Samples a maximum-length S=8 packet occupies after its preamble.
    fn max_tail(&self) -> usize {
        (BLOCK1_SYMBOLS + ((MAX_PDU + 3) * 8 + 3) * 8) * self.sps
    }

    /// Mean power of recent non-packet samples (linear, full scale = 1).
    pub fn noise_power(&self) -> f64 {
        self.noise
    }

    pub fn process(&mut self, x: &[C]) -> Vec<RawPacket> {
        self.buf.extend_from_slice(x);
        self.scan(false)
    }

    /// Decode whatever is still buffered (end of a recording).
    pub fn flush(&mut self) -> Vec<RawPacket> {
        self.scan(true)
    }

    /// Templates rotated to a carrier offset: (`1100`, `0011`).
    fn rotated(&self, cfo_hz: f64) -> (Vec<C>, Vec<C>) {
        let w = 2.0 * std::f64::consts::PI * cfo_hz / self.rate;
        let rot = |j: usize| Complex::new((w * j as f64).cos() as f32, (w * j as f64).sin() as f32);
        let one = self.tmpl.iter().enumerate().map(|(j, t)| t * rot(j)).collect();
        let zero = self.tmpl.iter().enumerate().map(|(j, t)| t.conj() * rot(j)).collect();
        (one, zero)
    }

    fn scan(&mut self, flushing: bool) -> Vec<RawPacket> {
        let mut out = Vec::new();
        let sps = self.sps;
        let lag = 8 * sps;
        let win = WINDOW_PERIODS * lag;
        let hist = win + lag;
        // Sync needs block 1 after the latest possible preamble end.
        let sync_ahead = (48 + BLOCK1_SYMBOLS + 8) * sps;
        let ahead = if flushing { sync_ahead } else { sync_ahead + self.max_tail() };
        if self.pos < hist {
            self.pos = hist;
        }
        let mut p = Complex::<f64>::new(0.0, 0.0);
        let mut e = 0f64;
        let mut primed = false;
        while self.pos + ahead < self.buf.len() {
            let i = self.pos;
            if !primed {
                p = Complex::new(0.0, 0.0);
                e = 0.0;
                for k in i + 1 - win..=i {
                    let t = self.buf[k] * self.buf[k - lag].conj();
                    p += Complex::new(t.re as f64, t.im as f64);
                    e += self.buf[k].norm_sqr() as f64;
                }
                primed = true;
            } else {
                let t = self.buf[i] * self.buf[i - lag].conj();
                let u = self.buf[i - win] * self.buf[i - win - lag].conj();
                p += Complex::new((t.re - u.re) as f64, (t.im - u.im) as f64);
                e += (self.buf[i].norm_sqr() - self.buf[i - win].norm_sqr()) as f64;
            }
            let rho = if e > 0.0 { (p.norm_sqr() / (e * e)) as f32 } else { 0.0 };
            if rho < self.params.trigger {
                if i % (64 * sps) == 0 {
                    let pw = e / win as f64;
                    self.noise = if self.noise == 0.0 { pw } else { self.noise * 0.98 + pw * 0.02 };
                }
                self.pos += 1;
                continue;
            }
            // Follow the metric to its peak: there the window ends with the
            // preamble.
            let (mut best_rho, mut best_i, mut best_p) = (rho, i, p);
            let limit = (i + 80 * sps).min(self.buf.len() - sync_ahead - 1);
            let (mut pp, mut ee) = (p, e);
            for k in i + 1..=limit {
                let t = self.buf[k] * self.buf[k - lag].conj();
                let u = self.buf[k - win] * self.buf[k - win - lag].conj();
                pp += Complex::new((t.re - u.re) as f64, (t.im - u.im) as f64);
                ee += (self.buf[k].norm_sqr() - self.buf[k - win].norm_sqr()) as f64;
                let r = if ee > 0.0 { (pp.norm_sqr() / (ee * ee)) as f32 } else { 0.0 };
                if r > best_rho {
                    best_rho = r;
                    best_i = k;
                    best_p = pp;
                }
            }
            self.triggers += 1;
            primed = false;
            let coarse = best_p.arg() / (2.0 * std::f64::consts::PI * 8e-6);
            let decoded = self
                .sync(best_i, coarse)
                .and_then(|s| self.decode(&s, flushing));
            match decoded {
                Some((pkt, end)) => {
                    if !pkt.crc_ok {
                        self.crc_failures += 1;
                    }
                    out.push(pkt);
                    self.pos = end.max(best_i + 1);
                }
                // Not a packet (or its sync failed): look again a little on.
                None => self.pos = best_i + 40 * sps,
            }
        }
        // Keep the history the detector and a pending packet need.
        let keep_from = self.pos.saturating_sub(hist + 40 * sps);
        if keep_from > 0 {
            self.buf.drain(..keep_from);
            self.base += keep_from as u64;
            self.pos -= keep_from;
        }
        out
    }

    /// Find block 1 near `peak` (the detector's preamble end): timing to the
    /// sample and the carrier offset among the 125 kHz aliases of `coarse`.
    fn sync(&self, peak: usize, coarse: f64) -> Option<Sync> {
        let sps = self.sps;
        let blk = self.block();
        let span = 40 * sps;
        let lo = peak.saturating_sub(span);
        let hi = peak + span;
        let need = hi + 64 * blk + blk;
        if need > self.buf.len() {
            return None;
        }
        let n = hi - lo + 64 * blk;
        let mut best: Option<Sync> = None;
        let mut d = vec![0f32; n];
        let mut tot = vec![0f32; n];
        for k in -2i32..=2 {
            let cfo = coarse + k as f64 * 125e3;
            let (one, zero) = self.rotated(cfo);
            for (o, (dv, tv)) in d.iter_mut().zip(tot.iter_mut()).enumerate() {
                let seg = &self.buf[lo + o..lo + o + blk];
                let (c1, c0) = correlate(seg, &one, &zero);
                let (a1, a0) = (c1.norm(), c0.norm());
                *dv = a1 - a0;
                *tv = a1 + a0;
            }
            for o in 0..hi - lo {
                let mut m = 0f32;
                let mut t = 0f32;
                for (b, &bit) in self.aa_coded.iter().enumerate() {
                    let v = d[o + b * blk];
                    m += if bit == 1 { v } else { -v };
                    t += tot[o + b * blk];
                }
                let q = if t > 0.0 { m / t } else { 0.0 };
                if best.as_ref().map_or(true, |s| q > s.quality) {
                    best = Some(Sync { start: lo + o, cfo_hz: cfo, quality: q });
                }
            }
        }
        let mut s = best.filter(|s| s.quality >= self.params.sync)?;
        // Refine the offset from the phase step between the two halves of
        // each known pattern (2 µs apart).
        for _ in 0..2 {
            let (one, zero) = self.rotated(s.cfo_hz);
            let mut z = Complex::<f32>::new(0.0, 0.0);
            for (b, &bit) in self.aa_coded.iter().enumerate() {
                let seg = &self.buf[s.start + b * blk..s.start + (b + 1) * blk];
                let t = if bit == 1 { &one } else { &zero };
                let (ca, cb) = halves(seg, t);
                z += cb * ca.conj();
            }
            s.cfo_hz += z.arg() as f64 / (2.0 * std::f64::consts::PI * 2e-6);
        }
        Some(s)
    }

    /// Decode from a sync. Returns the packet and the buffer index after it.
    fn decode(&mut self, s: &Sync, flushing: bool) -> Option<(RawPacket, usize)> {
        let sps = self.sps;
        let blk = self.block();
        let (one, zero) = self.rotated(s.cfo_hz);
        // Block 1: 37 bits → 74 coded bits, always S=8.
        let mut soft = Vec::with_capacity(74);
        let mut sig = 0f64;
        for b in 0..74 {
            let seg = &self.buf[s.start + b * blk..s.start + (b + 1) * blk];
            let (c1, c0) = correlate(seg, &one, &zero);
            soft.push(c1.norm() - c0.norm());
            sig += seg.iter().map(|v| v.norm_sqr() as f64).sum::<f64>();
        }
        let (bits, _) = ll::fec_decode(&soft, true);
        let aa = ll::bits_to_bytes(&bits[..32]);
        if u32::from_le_bytes([aa[0], aa[1], aa[2], aa[3]]) != ll::ADV_ACCESS_ADDRESS {
            return None;
        }
        let phy = match (bits[32], bits[33]) {
            (0, 0) => Phy::CodedS8,
            (1, 0) => Phy::CodedS2,
            _ => return None,
        };
        self.synced += 1;
        let power = sig / (74 * blk) as f64;
        let start2 = s.start + BLOCK1_SYMBOLS * sps;
        let avail = self.buf.len() - start2;
        let (bytes, corrected, end, cfo) = if phy == Phy::CodedS8 {
            self.block2_s8(start2, avail, s.cfo_hz)?
        } else {
            self.block2_s2(start2, avail, s.cfo_hz)?
        };
        let _ = flushing;
        let (pdu, crc) = bytes.split_at(bytes.len() - 3);
        let crc_ok = ll::crc_ok(ll::ADV_CRC_INIT, pdu, crc);
        let noise = self.noise.max(1e-12);
        let snr = if power > noise { 10.0 * ((power - noise) / noise).log10() } else { -20.0 };
        Some((
            RawPacket {
                phy,
                channel: self.channel,
                access_address: ll::ADV_ACCESS_ADDRESS,
                pdu: pdu.to_vec(),
                crc_ok,
                rssi_dbfs: (10.0 * power.max(1e-12).log10()) as f32,
                snr_db: snr as f32,
                cfo_hz: cfo as f32,
                fec_corrected: Some(corrected),
                sample: self.base + s.start as u64,
            },
            end,
        ))
    }

    /// S=8 payload: pattern correlators with early/late timing recovery and
    /// decision-directed carrier tracking.
    fn block2_s8(&self, start: usize, avail: usize, cfo0: f64) -> Option<(Vec<u8>, u32, usize, f64)> {
        let blk = self.block();
        let mut cfo = cfo0;
        let (mut one, mut zero) = self.rotated(cfo);
        let mut drift: isize = 0;
        let mut soft: Vec<f32> = Vec::new();
        let (mut early, mut prompt, mut late) = (0f32, 0f32, 0f32);
        let mut z = Complex::<f32>::new(0.0, 0.0);
        let mut total: Option<usize> = None;
        let mut k = 0usize;
        loop {
            let at = (start + k * blk) as isize + drift;
            if at < 1 || (at as usize + blk + 1) > start + avail {
                return None;
            }
            let at = at as usize;
            let seg = &self.buf[at..at + blk];
            let (c1, c0) = correlate(seg, &one, &zero);
            let (a1, a0) = (c1.norm(), c0.norm());
            soft.push(a1 - a0);
            let t = if a1 >= a0 { &one } else { &zero };
            prompt += a1.max(a0);
            early += corr1(&self.buf[at - 1..at - 1 + blk], t).norm();
            late += corr1(&self.buf[at + 1..at + 1 + blk], t).norm();
            let (ca, cb) = halves(seg, t);
            z += cb * ca.conj();
            k += 1;
            if k % 32 == 0 {
                if early > prompt && early > late {
                    drift -= 1;
                } else if late > prompt && late > early {
                    drift += 1;
                }
                early = 0.0;
                prompt = 0.0;
                late = 0.0;
                cfo += 0.25 * z.arg() as f64 / (2.0 * std::f64::consts::PI * 2e-6);
                z = Complex::new(0.0, 0.0);
                (one, zero) = self.rotated(cfo);
            }
            // After the header (plus decoding depth), learn the length.
            if total.is_none() && k == 2 * (16 + 16) {
                let (bits, _) = ll::fec_decode(&soft, false);
                let mut hdr = ll::bits_to_bytes(&bits[..16]);
                ll::whiten(self.channel, &mut hdr);
                total = Some(((2 + hdr[1] as usize + 3) * 8 + 3) * 2);
            }
            if total == Some(k) {
                break;
            }
        }
        let end = (start + k * blk) as isize + drift;
        let (bytes, corrected) = finish_fec(&soft, self.channel);
        Some((bytes, corrected, end.max(0) as usize, cfo))
    }

    /// S=2 payload: one symbol per coded bit, detected from the phase step
    /// between half-symbol-offset integrations, with zero-crossing timing
    /// recovery.
    fn block2_s2(&self, start: usize, avail: usize, cfo: f64) -> Option<(Vec<u8>, u32, usize, f64)> {
        let sps = self.sps;
        let w = -2.0 * std::f64::consts::PI * cfo / self.rate;
        let half = sps / 2;
        // Integrate one symbol centred on sample `c`, carrier removed.
        let integ = |c: isize| -> Option<C> {
            let a = c - half as isize;
            if a < 0 || (a as usize + sps) > start + avail {
                return None;
            }
            let a = a as usize;
            let mut acc = Complex::<f32>::new(0.0, 0.0);
            for j in 0..sps {
                let ph = w * ((a + j) as f64 - start as f64);
                acc += self.buf[a + j] * Complex::new(ph.cos() as f32, ph.sin() as f32);
            }
            Some(acc)
        };
        let mut drift: isize = 0;
        let mut soft: Vec<f32> = Vec::new();
        let mut total: Option<usize> = None;
        let mut ted = 0f32;
        let mut mag = 0f32;
        let mut prev_soft = 0f32;
        let mut k = 0usize;
        loop {
            // Symbol k spans start + k·sps ..; its phase step is measured
            // between integrations centred on its two edges.
            let edge = (start + k * sps) as isize + drift;
            let a = integ(edge)?;
            let b = integ(edge + sps as isize)?;
            let m = integ(edge + half as isize)?;
            let v = (b * a.conj()).im;
            soft.push(v);
            mag += v.abs();
            // Zero crossing: the step centred on the previous boundary
            // should vanish when the neighbours differ.
            if k > 0 {
                let prev_mid = integ(edge - half as isize)?;
                let mid = (m * prev_mid.conj()).im;
                ted += mid * (prev_soft.signum() - v.signum());
            }
            prev_soft = v;
            k += 1;
            if k % 64 == 0 {
                if mag > 0.0 {
                    let e = ted / mag;
                    if e > 0.15 {
                        drift += 1;
                    } else if e < -0.15 {
                        drift -= 1;
                    }
                }
                ted = 0.0;
                mag = 0.0;
            }
            if total.is_none() && k == 2 * (16 + 16) {
                let scale = norm_scale(&soft);
                let s: Vec<f32> = soft.iter().map(|v| v * scale).collect();
                let (bits, _) = ll::fec_decode(&s, false);
                let mut hdr = ll::bits_to_bytes(&bits[..16]);
                ll::whiten(self.channel, &mut hdr);
                total = Some(((2 + hdr[1] as usize + 3) * 8 + 3) * 2);
            }
            if total == Some(k) {
                break;
            }
        }
        let end = (start + k * sps) as isize + drift;
        let (bytes, corrected) = finish_fec(&soft, self.channel);
        Some((bytes, corrected, end.max(0) as usize, cfo))
    }
}

fn norm_scale(soft: &[f32]) -> f32 {
    let m: f32 = soft.iter().map(|v| v.abs()).sum::<f32>() / soft.len().max(1) as f32;
    if m > 0.0 {
        1.0 / m
    } else {
        1.0
    }
}

/// Terminated Viterbi over the whole block, dewhitening, and a count of the
/// coded bits the decoder changed.
fn finish_fec(soft: &[f32], channel: u8) -> (Vec<u8>, u32) {
    let (bits, _) = ll::fec_decode(soft, true);
    let mut st = 0;
    let re = ll::fec_encode(&bits, &mut st);
    let corrected = re
        .iter()
        .zip(soft)
        .filter(|(b, s)| (**b == 1) != (**s > 0.0))
        .count() as u32;
    let mut bytes = ll::bits_to_bytes(&bits[..bits.len() - 3]);
    ll::whiten(channel, &mut bytes);
    (bytes, corrected)
}

#[inline]
fn corr1(seg: &[C], t: &[C]) -> C {
    let mut acc = Complex::new(0.0, 0.0);
    for (s, t) in seg.iter().zip(t) {
        acc += s * t.conj();
    }
    acc
}

#[inline]
fn correlate(seg: &[C], one: &[C], zero: &[C]) -> (C, C) {
    let mut a = Complex::new(0.0, 0.0);
    let mut b = Complex::new(0.0, 0.0);
    for ((s, o), z) in seg.iter().zip(one).zip(zero) {
        a += s * o.conj();
        b += s * z.conj();
    }
    (a, b)
}

/// Correlation of the first and second half of a pattern.
#[inline]
fn halves(seg: &[C], t: &[C]) -> (C, C) {
    let h = seg.len() / 2;
    (corr1(&seg[..h], &t[..h]), corr1(&seg[h..], &t[h..]))
}
