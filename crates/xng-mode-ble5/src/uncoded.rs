//! LE 1M / LE 2M receiver for extended advertising on the uncoded PHYs.
//!
//! Symbol-differential GFSK detection: the phase step between two
//! one-symbol integrations half a symbol either side of each symbol. The
//! preamble and access address are found by a bit-pattern match at every
//! sample phase under a handful of carrier-offset hypotheses; the offset is
//! then fitted on those known bits before the payload is sliced.

use crate::ll::{self, Phy};
use crate::RawPacket;
use num_complex::Complex;

type C = Complex<f32>;

/// Carrier-offset hypotheses, as a fraction of the nominal ±π/2 phase step
/// per symbol (0.3 ≈ 75 kHz at 1 Msym/s).
const HYPOTHESES: [f32; 5] = [-0.6, -0.3, 0.0, 0.3, 0.6];
const MAX_PDU: usize = 257;
/// Power of a one-symbol integration, over its noise level, that opens the
/// pattern search.
const SQUELCH: f32 = 3.0;

pub struct GfskDemod {
    phy: Phy,
    rate: f64,
    /// Samples per symbol on this PHY.
    sps: usize,
    /// Samples in one edge integration.
    win: usize,
    /// Noiseless phase step of each preamble and access address symbol.
    expected: Vec<f32>,
    /// Noiseless phase step of a symbol by (previous, this, next) bit.
    table: [f32; 8],
    channel: u8,
    buf: Vec<C>,
    base: u64,
    pos: usize,
    /// Preamble + access address, first bit in the top used bit.
    pattern: u64,
    nbits: usize,
    max_errors: u32,
    /// Shift registers: per hypothesis, per sample phase.
    regs: Vec<u64>,
    rot: Vec<C>,
    noise: f64,
    /// Running level of one-symbol integrations of noise.
    floor: f32,
    /// A decode ran past the end of the buffer.
    starved: bool,
    /// The scan stopped on a sync that needs more samples.
    resume: bool,
    pub crc_failures: u64,
}

impl GfskDemod {
    /// `None` when the rate does not give this PHY at least two whole
    /// samples per symbol.
    pub fn new(phy: Phy, rate: f64, channel: u8) -> Option<Self> {
        let symbol_rate = if phy == Phy::Le2M { 2e6 } else { 1e6 };
        let sps = (rate / symbol_rate).round() as usize;
        if sps < 2 || (sps as f64 * symbol_rate - rate).abs() > 1.0 {
            return None;
        }
        let aa = ll::bytes_to_bits(&ll::ADV_ACCESS_ADDRESS.to_le_bytes());
        let pre = if phy == Phy::Le2M { 16 } else { 8 };
        let mut bits: Vec<u8> = (0..pre).map(|i| aa[0] ^ (i as u8 & 1)).collect();
        bits.extend(&aa);
        let nbits = bits.len();
        let pattern = bits.iter().fold(0u64, |a, &b| (a << 1) | b as u64);
        let measure = |x: &[C], e: usize| -> f32 {
            let w = (sps / 2).max(1);
            let h = w / 2;
            let a: C = x[e - h..e - h + w].iter().sum();
            let b: C = x[e + sps - h..e + sps - h + w].iter().sum();
            (b * a.conj()).arg()
        };
        let mut table = [0f32; 8];
        for (t, slot) in table.iter_mut().enumerate() {
            let b = |i: usize| ((t >> (2 - i)) & 1) as u8;
            // Average over the bits one further out.
            for outer in 0..4u8 {
                let seq = [
                    outer & 1,
                    outer & 1,
                    b(0),
                    b(1),
                    b(2),
                    outer >> 1,
                    outer >> 1,
                ];
                *slot += measure(&crate::modulate::gfsk(&seq, sps, 0.5), 3 * sps) / 4.0;
            }
        }
        // What the detector measures for these bits on a clean signal.
        let win = (sps / 2).max(1);
        let clean = crate::modulate::gfsk(&bits, sps, 0.5);
        let mut padded = vec![Complex::new(1.0, 0.0); sps];
        padded.extend(&clean);
        padded.extend(vec![*clean.last().unwrap(); 2 * sps]);
        let expected = (0..nbits)
            .map(|k| {
                let e = sps + k * sps;
                let h = win / 2;
                let a: C = padded[e - h..e - h + win].iter().sum();
                let b: C = padded[e + sps - h..e + sps - h + win].iter().sum();
                (b * a.conj()).arg()
            })
            .collect();
        let rot = HYPOTHESES
            .iter()
            .map(|h| {
                let th = h * std::f32::consts::FRAC_PI_2;
                Complex::new(th.cos(), -th.sin())
            })
            .collect();
        Some(GfskDemod {
            phy,
            rate,
            sps,
            win,
            expected,
            table,
            channel,
            buf: Vec::new(),
            base: 0,
            pos: 0,
            pattern,
            nbits,
            max_errors: if phy == Phy::Le2M { 3 } else { 2 },
            regs: vec![0; HYPOTHESES.len() * sps],
            rot,
            noise: 0.0,
            floor: 0.0,
            starved: false,
            resume: false,
            crc_failures: 0,
        })
    }

    pub fn noise_power(&self) -> f64 {
        self.noise
    }

    pub fn process(&mut self, x: &[C]) -> Vec<RawPacket> {
        self.buf.extend_from_slice(x);
        self.scan(false)
    }

    pub fn flush(&mut self) -> Vec<RawPacket> {
        self.scan(true)
    }

    /// Phase step of the symbol starting at buffer index `e`: between
    /// short integrations centred on its two edges. Half a symbol each
    /// keeps the neighbouring symbols out of the measurement.
    #[inline]
    fn step(&self, e: usize) -> C {
        let (w, h) = (self.win, self.win / 2);
        let a: C = self.buf[e - h..e - h + w].iter().sum();
        let b: C = self.buf[e + self.sps - h..e + self.sps - h + w]
            .iter()
            .sum();
        b * a.conj()
    }

    fn scan(&mut self, flushing: bool) -> Vec<RawPacket> {
        let mut out = Vec::new();
        let sps = self.sps;
        let mask = if self.nbits == 64 {
            u64::MAX
        } else {
            (1u64 << self.nbits) - 1
        };
        let tail = ((MAX_PDU + 3) * 8 + 2) * sps;
        let ahead = 3 * sps;
        let start = sps;
        if self.pos < start {
            self.pos = start;
        }
        let (w, h) = (self.win, self.win / 2);
        while self.pos + ahead < self.buf.len() {
            let e = self.pos;
            if self.resume {
                // Back at a sync that was waiting for the rest of its packet.
                self.resume = false;
                if self.try_packet(e, &mut out) {
                    continue;
                }
                if !flushing && self.buf.len() - e < tail + 3 * sps {
                    self.resume = true;
                    break;
                }
                self.pos += 1;
                continue;
            }
            // Squelch: a symbol's worth of signal integrates well above
            // what the noise does. Below that, skip the pattern search.
            let b: C = self.buf[e + sps - h..e + sps - h + w].iter().sum();
            let p = b.norm_sqr();
            if p < self.floor * SQUELCH {
                self.floor += (p - self.floor) * 0.001;
                self.pos += 1;
                continue;
            }
            if self.floor == 0.0 {
                self.floor = p;
            }
            // Let the floor creep up so a rising noise level reopens it.
            self.floor *= 1.0002;
            let a: C = self.buf[e - h..e - h + w].iter().sum();
            let d = b * a.conj();
            let phase = e % sps;
            let mut hit = false;
            for (hi, r) in self.rot.iter().enumerate() {
                let bit = ((d * r).im > 0.0) as u64;
                let reg = &mut self.regs[hi * sps + phase];
                *reg = ((*reg << 1) | bit) & mask;
                if (*reg ^ self.pattern).count_ones() <= self.max_errors {
                    hit = true;
                }
            }
            if e % (256 * sps) == 0 {
                let pw = self.buf[e - h..e - h + sps]
                    .iter()
                    .map(|v| v.norm_sqr() as f64)
                    .sum::<f64>()
                    / sps as f64;
                self.noise = if self.noise == 0.0 {
                    pw
                } else {
                    self.noise * 0.98 + pw * 0.02
                };
            }
            if !hit || e < (self.nbits - 1) * sps + sps {
                self.pos += 1;
                continue;
            }
            if self.try_packet(e, &mut out) {
                continue;
            }
            if self.starved && !flushing && self.buf.len() - e < tail + 3 * sps {
                self.resume = true;
                break;
            }
            self.pos += 1;
        }
        let keep_from = self.pos.saturating_sub((self.nbits + 2) * sps);
        // Keep sample phases aligned with the shift registers.
        let keep_from = keep_from - keep_from % sps;
        if keep_from > 0 {
            self.buf.drain(..keep_from);
            self.base += keep_from as u64;
            self.pos -= keep_from;
        }
        out
    }

    /// `e` is the last access-address symbol of a pattern match: pick the
    /// best of the next sample phases and decode. True when a packet with a
    /// good CRC was emitted (and the scan position moved past it).
    fn try_packet(&mut self, e: usize, out: &mut Vec<RawPacket>) -> bool {
        let sps = self.sps;
        self.starved = false;
        let best = (e..e + sps)
            .filter_map(|c| self.fit(c).map(|f| (c, f)))
            .max_by(|a, b| a.1 .2.total_cmp(&b.1 .2));
        let Some((c, (dc, gain, _))) = best else {
            return false;
        };
        match self.decode(c, dc, gain) {
            Some((pkt, end)) if pkt.crc_ok => {
                out.push(pkt);
                for r in &mut self.regs {
                    *r = 0;
                }
                self.pos = end;
                true
            }
            Some(_) => {
                self.crc_failures += 1;
                false
            }
            None => {
                self.starved = true;
                false
            }
        }
    }

    /// Least-squares fit of the known bits ending at symbol `last` to the
    /// phase steps the modulator gives for them (which carry the Gaussian
    /// filter's intersymbol interference): `dc + gain·expected`.
    /// Returns (dc, gain, quality).
    fn fit(&self, last: usize) -> Option<(f32, f32, f32)> {
        let sps = self.sps;
        let n = self.nbits;
        if last < (n - 1) * sps + sps || last + 2 * sps > self.buf.len() {
            return None;
        }
        let first = last - (n - 1) * sps;
        let (mut sv, mut sp, mut svp, mut spp) = (0f32, 0f32, 0f32, 0f32);
        let mut vals = Vec::with_capacity(n);
        for (k, &p) in self.expected.iter().enumerate() {
            let v = self.step(first + k * sps).arg();
            sv += v;
            sp += p;
            svp += v * p;
            spp += p * p;
            vals.push((v, p));
        }
        let nf = n as f32;
        let var_p = spp - sp * sp / nf;
        let gain = (svp - sv * sp / nf) / var_p;
        if !(0.4..=2.5).contains(&gain) {
            return None;
        }
        let dc = (sv - gain * sp) / nf;
        let resid: f32 = vals
            .iter()
            .map(|(v, p)| (v - dc - gain * p).powi(2))
            .sum::<f32>()
            / nf;
        Some((dc, gain, gain * gain * var_p / nf / resid.max(1e-6)))
    }

    /// Slice `n` symbols after the access address by maximum-likelihood
    /// sequence detection: each measured step is compared with what the
    /// modulator gives for a bit and its two neighbours.
    fn slice(&self, last: usize, dc: f32, gain: f32, n: usize) -> Option<Vec<u8>> {
        let sps = self.sps;
        if last + (n + 3) * sps > self.buf.len() {
            return None;
        }
        // Start from the last access address symbol, whose neighbours are
        // known but for the first data bit.
        let nb = self.nbits;
        let known = |k: usize| ((self.pattern >> (nb - 1 - k)) & 1) as usize;
        let init = (known(nb - 2) << 1) | known(nb - 1);
        const BIG: f32 = 1.0e30;
        let mut metric = [BIG; 4];
        metric[init] = 0.0;
        let mut surv: Vec<u8> = Vec::with_capacity(n + 1);
        for k in 0..=n {
            let v = self.step(last + k * sps).arg();
            let mut next = [BIG; 4];
            let mut dec = 0u8;
            for ns in 0..4usize {
                // New state (b_k, b_k+1); the survivor bit is b_k-1.
                for old in 0..2usize {
                    let ps = (old << 1) | (ns >> 1);
                    if metric[ps] >= BIG {
                        continue;
                    }
                    let e = v - dc - gain * self.table[(ps << 1) | (ns & 1)];
                    let m = metric[ps] + e * e;
                    if m < next[ns] {
                        next[ns] = m;
                        dec = (dec & !(1 << ns)) | ((old as u8) << ns);
                    }
                }
            }
            metric = next;
            surv.push(dec);
        }
        let mut state = (0..4)
            .min_by(|&a, &b| metric[a].total_cmp(&metric[b]))
            .unwrap();
        // Step k decided b_k+1: walk back collecting b_n .. b_0.
        let mut bits = vec![0u8; n + 1];
        for k in (0..=n).rev() {
            bits[k] = (state & 1) as u8;
            let old = ((surv[k] >> state) & 1) as usize;
            state = (old << 1) | (state >> 1);
        }
        bits.truncate(n);
        Some(bits)
    }

    fn decode(&self, last: usize, dc: f32, gain: f32) -> Option<(RawPacket, usize)> {
        let sps = self.sps;
        let first_data = last + sps;
        // The header first (with a few symbols more to settle it), for the
        // length; then the whole packet.
        let head = self.slice(last, dc, gain, 16 + 6)?;
        let mut w = ll::Whitener::new(self.channel);
        let mut hdr = [0u8; 2];
        for k in 0..16 {
            hdr[k / 8] |= (head[k] ^ w.next_bit()) << (k % 8);
        }
        let total = 2 + hdr[1] as usize + 3;
        let bits = self.slice(last, dc, gain, total * 8)?;
        let mut bytes = ll::bits_to_bytes(&bits);
        ll::whiten(self.channel, &mut bytes);
        let (pdu, crc) = bytes.split_at(total - 3);
        let crc_ok = ll::crc_ok(ll::ADV_CRC_INIT, pdu, crc);
        let n = self.nbits;
        let a = last - (n - 1) * sps;
        let power = self.buf[a..last + sps]
            .iter()
            .map(|v| v.norm_sqr() as f64)
            .sum::<f64>()
            / (n * sps) as f64;
        let noise = self.noise.max(1e-12);
        let snr = if power > noise {
            10.0 * ((power - noise) / noise).log10()
        } else {
            -20.0
        };
        let symbol_rate = self.rate / sps as f64;
        Some((
            RawPacket {
                phy: self.phy,
                channel: self.channel,
                access_address: ll::ADV_ACCESS_ADDRESS,
                pdu: pdu.to_vec(),
                crc_ok,
                rssi_dbfs: (10.0 * power.max(1e-12).log10()) as f32,
                snr_db: snr as f32,
                cfo_hz: (dc as f64 / (2.0 * std::f64::consts::PI) * symbol_rate) as f32,
                fec_corrected: None,
                sample: self.base + a as u64,
            },
            first_data + total * 8 * sps,
        ))
    }
}
