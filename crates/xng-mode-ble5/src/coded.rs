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
/// Coded bits gathered before the PDU header (16 bits) is read: the header
/// plus enough of what follows for the Viterbi decoder to settle.
const HEADER_LOOK: usize = 2 * (16 + 40);
/// Patterns either side that form the carrier phase reference of one.
const REF_SPAN: usize = 6;

/// Detector settings; the defaults suit a 2.4 GHz capture with other
/// traffic on the channel.
#[derive(Debug, Clone, Copy)]
pub struct CodedParams {
    /// Normalised preamble periodicity (0..1) that starts a sync attempt.
    pub trigger: f32,
    /// Share of the energy (0..1) that must match the preamble waveform.
    pub preamble: f32,
    /// Normalised access-address correlation (−1..1) needed to decode.
    pub sync: f32,
}

impl Default for CodedParams {
    fn default() -> Self {
        CodedParams {
            trigger: 0.03,
            preamble: 0.2,
            sync: 0.23,
        }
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
    /// One period of the preamble (`00111100`) in mid-train.
    unit: Vec<C>,
    /// The 64 coded bits of the advertising access address.
    aa_coded: Vec<u8>,
    /// Block 1 coded bits for S=8 and for S=2.
    block1: [Vec<u8>; 2],
    noise: f64,
    /// The last decode attempt ran past the end of the buffer.
    starved: bool,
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
        let three = modulate::gfsk(&[0u8, 0, 1, 1, 1, 1, 0, 0].repeat(3), sps, 0.5);
        let unit = three[8 * sps..16 * sps].to_vec();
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
            unit,
            aa_coded,
            block1: [block1(true), block1(false)],
            noise: 0.0,
            starved: false,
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
        let one = self
            .tmpl
            .iter()
            .enumerate()
            .map(|(j, t)| t * rot(j))
            .collect();
        let zero = self
            .tmpl
            .iter()
            .enumerate()
            .map(|(j, t)| t.conj() * rot(j))
            .collect();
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
        // A packet found near the end of the buffer waits for the rest of
        // its samples rather than holding every decode back by the longest
        // packet.
        let ahead = sync_ahead;
        let full = sync_ahead + self.max_tail();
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
            let rho = if e > 0.0 {
                (p.norm_sqr() / (e * e)) as f32
            } else {
                0.0
            };
            if rho < self.params.trigger {
                if i % (64 * sps) == 0 {
                    let pw = e / win as f64;
                    self.noise = if self.noise == 0.0 {
                        pw
                    } else {
                        self.noise * 0.98 + pw * 0.02
                    };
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
                let r = if ee > 0.0 {
                    (pp.norm_sqr() / (ee * ee)) as f32
                } else {
                    0.0
                };
                if r > best_rho {
                    best_rho = r;
                    best_i = k;
                    best_p = pp;
                }
            }
            primed = false;
            let coarse = best_p.arg() / (2.0 * std::f64::consts::PI * 8e-6);
            self.starved = false;
            let decoded = self.sync(best_i, coarse).and_then(|s| self.decode(&s));
            if self.starved && !flushing && self.buf.len() - i < full {
                // Come back to this trigger when more samples are in.
                break;
            }
            self.triggers += 1;
            match decoded {
                Some((pkt, end)) if pkt.crc_ok => {
                    out.push(pkt);
                    self.pos = end.max(best_i + 1);
                }
                // A failed CRC may be a false sync with a made-up length:
                // do not skip what it claimed to cover.
                Some(_) => {
                    self.crc_failures += 1;
                    self.pos = best_i + 40 * sps;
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
    ///
    /// Two steps. A matched filter for one preamble period, run over one
    /// period of timing and the offset aliases, settles the alias and the
    /// timing modulo 8 µs, and turns away most false triggers cheaply. The
    /// access address correlation then only has to pick the period.
    fn sync(&self, peak: usize, coarse: f64) -> Option<Sync> {
        let sps = self.sps;
        let blk = self.block();
        let unit = 8 * sps;
        let span = 40 * sps;
        if peak < 76 * sps || peak + span + 65 * blk + 2 > self.buf.len() {
            return None;
        }
        // Nine periods ending near the detector's peak.
        let base = peak - 76 * sps;
        let energy: f32 = self.buf[base..base + 10 * unit]
            .iter()
            .map(|v| v.norm_sqr())
            .sum();
        let mut pre: Option<(f32, usize, f64)> = None;
        for k in -2i32..=2 {
            let cfo = coarse + k as f64 * 125e3;
            let w = 2.0 * std::f64::consts::PI * cfo / self.rate;
            let t: Vec<C> = self
                .unit
                .iter()
                .enumerate()
                .map(|(j, u)| {
                    u * Complex::new((w * j as f64).cos() as f32, (w * j as f64).sin() as f32)
                })
                .collect();
            let score = |o: usize| -> f32 {
                (0..9)
                    .map(|u| {
                        let a = base + o + u * unit;
                        corr1(&self.buf[a..a + unit], &t).norm_sqr()
                    })
                    .sum()
            };
            // Every other sample first, then the neighbours of the best.
            let mut local: Option<(f32, usize)> = None;
            for o in (0..unit).step_by(2) {
                let m = score(o);
                if local.map_or(true, |p| m > p.0) {
                    local = Some((m, o));
                }
            }
            let (mut m, mut o) = local.expect("unit is not empty");
            for n in [o + 1, (o + unit - 1) % unit] {
                let v = score(n);
                if v > m {
                    (m, o) = (v, n);
                }
            }
            if pre.map_or(true, |p| m > p.0) {
                pre = Some((m, o, cfo));
            }
        }
        let (m, o, cfo) = pre?;
        // Share of the energy that is preamble (1 for a clean signal).
        let fit = m / (unit as f32 * energy * 0.9).max(1e-20);
        if fit < self.params.preamble {
            return None;
        }
        let (one, zero) = self.rotated(cfo);
        let mut best: Option<Sync> = None;
        let first = base + o;
        for period in 0..=(peak + span - first) / unit {
            for fine in -1isize..=1 {
                let start = (first + period * unit) as isize + fine;
                if start + (span as isize) < peak as isize {
                    continue;
                }
                let start = start as usize;
                let (mut m, mut t) = (0f32, 0f32);
                for (b, &bit) in self.aa_coded.iter().enumerate() {
                    let seg = &self.buf[start + b * blk..start + (b + 1) * blk];
                    let (c1, c0) = correlate(seg, &one, &zero);
                    let (a1, a0) = (c1.norm(), c0.norm());
                    m += if bit == 1 { a1 - a0 } else { a0 - a1 };
                    t += a1 + a0;
                }
                let q = if t > 0.0 { m / t } else { 0.0 };
                if best.as_ref().map_or(true, |s| q > s.quality) {
                    best = Some(Sync {
                        start,
                        cfo_hz: cfo,
                        quality: q,
                    });
                }
            }
        }
        let mut s = best.filter(|s| s.quality >= self.params.sync)?;
        // Refine the offset on the known patterns: first from the phase
        // step between the two halves of each (2 µs apart, wide range),
        // then from pattern to pattern (4 µs apart, all the energy).
        let block_s = blk as f64 / self.rate;
        for pass in 0..4 {
            let (one, zero) = self.rotated(s.cfo_hz);
            let mut z = Complex::<f32>::new(0.0, 0.0);
            let mut prev: Option<C> = None;
            for (b, &bit) in self.aa_coded.iter().enumerate() {
                let seg = &self.buf[s.start + b * blk..s.start + (b + 1) * blk];
                let t = if bit == 1 { &one } else { &zero };
                if pass < 2 {
                    let (ca, cb) = halves(seg, t);
                    z += cb * ca.conj();
                } else {
                    // The templates restart their rotation every block:
                    // take out the carrier's advance since the first one.
                    let ph = 2.0 * std::f64::consts::PI * s.cfo_hz * block_s * b as f64;
                    let c = corr1(seg, t) * Complex::new(ph.cos() as f32, -ph.sin() as f32);
                    if let Some(p) = prev {
                        z += c * p.conj();
                    }
                    prev = Some(c);
                }
            }
            let lag = if pass < 2 { block_s / 2.0 } else { block_s };
            s.cfo_hz += z.arg() as f64 / (2.0 * std::f64::consts::PI * lag);
        }
        Some(s)
    }

    /// Decode from a sync. Returns the packet and the buffer index after it.
    fn decode(&mut self, s: &Sync) -> Option<(RawPacket, usize)> {
        let sps = self.sps;
        let blk = self.block();
        let (one, zero) = self.rotated(s.cfo_hz);
        // Block 1 (always S=8) is one of two known 74-bit codewords: the
        // access address with either coding indicator. Pick the likelier.
        let mut soft = Vec::with_capacity(74);
        let mut sig = 0f64;
        for b in 0..74 {
            let seg = &self.buf[s.start + b * blk..s.start + (b + 1) * blk];
            let (c1, c0) = correlate(seg, &one, &zero);
            soft.push(c1.norm() - c0.norm());
            sig += seg.iter().map(|v| v.norm_sqr() as f64).sum::<f64>();
        }
        let score = |code: &[u8]| -> f32 {
            code.iter()
                .zip(&soft)
                .map(|(&b, &v)| if b == 1 { v } else { -v })
                .sum()
        };
        let phy = if score(&self.block1[0]) >= score(&self.block1[1]) {
            Phy::CodedS8
        } else {
            Phy::CodedS2
        };
        self.synced += 1;
        let power = sig / (74 * blk) as f64;
        let start2 = s.start + BLOCK1_SYMBOLS * sps;
        let avail = self.buf.len() - start2;
        let tail: Vec<u8> = self.block1[(phy == Phy::CodedS2) as usize][74 - REF_SPAN..].to_vec();
        let block2 = if phy == Phy::CodedS8 {
            self.block2_s8(start2, avail, s.cfo_hz, &tail)
        } else {
            self.block2_s2(start2, avail, s.cfo_hz)
        };
        let Some((softs, end, cfo)) = block2 else {
            // The only way block 2 fails is running out of samples.
            self.starved = true;
            return None;
        };
        // The coherent soft bits first; the noncoherent ones are the
        // fallback when the carrier phase would not hold still.
        let mut best: Option<(Vec<u8>, u32, bool)> = None;
        for soft in &softs {
            let (bytes, corrected) = finish_fec(soft, self.channel);
            let n = bytes.len();
            let ok = ll::crc_ok(ll::ADV_CRC_INIT, &bytes[..n - 3], &bytes[n - 3..]);
            if ok || best.is_none() {
                best = Some((bytes, corrected, ok));
            }
            if ok {
                break;
            }
        }
        let (bytes, corrected, crc_ok) = best?;
        let pdu = &bytes[..bytes.len() - 3];
        let noise = self.noise.max(1e-12);
        let snr = if power > noise {
            10.0 * ((power - noise) / noise).log10()
        } else {
            -20.0
        };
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
    /// decision-directed carrier tracking. Returns two soft-bit sequences:
    /// coherent (each pattern pair measured against a carrier phase taken
    /// from its neighbours) and noncoherent (magnitudes only).
    ///
    /// Both patterns return the carrier to the phase they started from
    /// whatever the modulation index, so the phase at every pattern
    /// boundary is the same but for the residual offset, and the
    /// neighbours' winning correlations make a reference for it.
    /// `known` are the last coded bits of block 1, which seed it.
    #[allow(clippy::type_complexity)]
    fn block2_s8(
        &self,
        start: usize,
        avail: usize,
        cfo0: f64,
        known: &[u8],
    ) -> Option<(Vec<Vec<f32>>, usize, f64)> {
        let blk = self.block();
        let block_s = blk as f64 / self.rate;
        let lead = known.len();
        let mut cfo = cfo0;
        let (mut one, mut zero) = self.rotated(cfo);
        let mut drift: isize = 0;
        // Per pattern: both correlations with the carrier rotation since
        // the first one removed.
        let mut c1s: Vec<C> = Vec::new();
        let mut c0s: Vec<C> = Vec::new();
        let mut phase = 0f64;
        let (mut early, mut prompt, mut late) = (0f32, 0f32, 0f32);
        let mut z = Complex::<f32>::new(0.0, 0.0);
        let mut prev: Option<C> = None;
        let mut total: Option<usize> = None;
        let mut k = 0usize;
        loop {
            // Index `k` counts from `lead` patterns before block 2.
            let at = start as isize + (k as isize - lead as isize) * blk as isize + drift;
            if at < 1 || (at as usize + blk + 1) > start + avail {
                return None;
            }
            let at = at as usize;
            let seg = &self.buf[at..at + blk];
            let (c1, c0) = correlate(seg, &one, &zero);
            let derot = Complex::new(phase.cos() as f32, -phase.sin() as f32);
            let (c1, c0) = (c1 * derot, c0 * derot);
            let is_one = if k < lead {
                known[k] == 1
            } else {
                c1.norm_sqr() >= c0.norm_sqr()
            };
            let (t, w) = if is_one { (&one, c1) } else { (&zero, c0) };
            c1s.push(c1);
            c0s.push(c0);
            prompt += w.norm();
            early += corr1(&self.buf[at - 1..at - 1 + blk], t).norm();
            late += corr1(&self.buf[at + 1..at + 1 + blk], t).norm();
            if let Some(p) = prev {
                z += w * p.conj();
            }
            prev = Some(w);
            phase += 2.0 * std::f64::consts::PI * cfo * block_s;
            k += 1;
            if k % 32 == 0 {
                if early > prompt * 1.01 && early > late {
                    drift -= 1;
                } else if late > prompt * 1.01 && late > early {
                    drift += 1;
                }
                early = 0.0;
                prompt = 0.0;
                late = 0.0;
                cfo += 0.3 * z.arg() as f64 / (2.0 * std::f64::consts::PI * block_s);
                z = Complex::new(0.0, 0.0);
                (one, zero) = self.rotated(cfo);
            }
            let n = k.saturating_sub(lead);
            if total.is_none() && n == HEADER_LOOK {
                let soft = coherent_soft(&c1s, &c0s, known);
                let (bits, _) = ll::fec_decode(&soft, false);
                let mut hdr = ll::bits_to_bytes(&bits[..16]);
                ll::whiten(self.channel, &mut hdr);
                total = Some(((2 + hdr[1] as usize + 3) * 8 + 3) * 2);
            }
            if total.is_some_and(|t| n >= t) {
                c1s.truncate(lead + total.unwrap());
                c0s.truncate(lead + total.unwrap());
                break;
            }
        }
        let n = c1s.len() - lead;
        let end = (start + n * blk) as isize + drift;
        let coherent = coherent_soft(&c1s, &c0s, known);
        let noncoherent = c1s[lead..]
            .iter()
            .zip(&c0s[lead..])
            .map(|(a, b)| a.norm() - b.norm())
            .collect();
        Some((vec![coherent, noncoherent], end.max(0) as usize, cfo))
    }

    /// S=2 payload: one symbol per coded bit, detected from the phase step
    /// between half-symbol-offset integrations, with zero-crossing timing
    /// recovery.
    #[allow(clippy::type_complexity)]
    fn block2_s2(
        &self,
        start: usize,
        avail: usize,
        cfo: f64,
    ) -> Option<(Vec<Vec<f32>>, usize, f64)> {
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
            if total.is_none() && k == HEADER_LOOK {
                let (bits, _) = ll::fec_decode(&soft, false);
                let mut hdr = ll::bits_to_bytes(&bits[..16]);
                ll::whiten(self.channel, &mut hdr);
                total = Some(((2 + hdr[1] as usize + 3) * 8 + 3) * 2);
            }
            if total.is_some_and(|t| k >= t) {
                soft.truncate(total.unwrap());
                k = soft.len();
                break;
            }
        }
        let end = (start + k * sps) as isize + drift;
        Some((vec![soft], end.max(0) as usize, cfo))
    }
}

/// Coherent soft bits: each pattern's correlations projected on the phase
/// of the winning correlations of its `REF_SPAN` neighbours either side.
/// The first `known.len()` entries are block 1 patterns whose bits are
/// known; they only serve as reference and are not returned.
fn coherent_soft(c1: &[C], c0: &[C], known: &[u8]) -> Vec<f32> {
    let lead = known.len();
    let win: Vec<C> = (0..c1.len())
        .map(|k| {
            let one = if k < lead {
                known[k] == 1
            } else {
                c1[k].norm_sqr() >= c0[k].norm_sqr()
            };
            if one {
                c1[k]
            } else {
                c0[k]
            }
        })
        .collect();
    (lead..c1.len())
        .map(|k| {
            let lo = k.saturating_sub(REF_SPAN);
            let hi = (k + REF_SPAN + 1).min(win.len());
            let mut r = Complex::<f32>::new(0.0, 0.0);
            for (j, w) in win[lo..hi].iter().enumerate() {
                if lo + j != k {
                    r += w;
                }
            }
            let n = r.norm();
            if n > 0.0 {
                ((c1[k] - c0[k]) * r.conj()).re / n
            } else {
                c1[k].norm() - c0[k].norm()
            }
        })
        .collect()
}

/// The 74 coded bits of FEC block 1 for the advertising access address.
fn block1(s8: bool) -> Vec<u8> {
    let mut bits = ll::bytes_to_bits(&ll::ADV_ACCESS_ADDRESS.to_le_bytes());
    bits.extend([(!s8) as u8, 0, 0, 0, 0]);
    let mut st = 0;
    ll::fec_encode(&bits, &mut st)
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
