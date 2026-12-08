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

pub struct GfskDemod {
    phy: Phy,
    rate: f64,
    /// Samples per symbol on this PHY.
    sps: usize,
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

    /// Phase step of the symbol starting at buffer index `e`.
    #[inline]
    fn step(&self, e: usize) -> C {
        let sps = self.sps;
        let h = sps / 2;
        let a: C = self.buf[e - h..e - h + sps].iter().sum();
        let b: C = self.buf[e + sps - h..e + 2 * sps - h].iter().sum();
        b * a.conj()
    }

    fn scan(&mut self, flushing: bool) -> Vec<RawPacket> {
        let mut out = Vec::new();
        let sps = self.sps;
        let mask = if self.nbits == 64 { u64::MAX } else { (1u64 << self.nbits) - 1 };
        let tail = ((MAX_PDU + 3) * 8 + 2) * sps;
        let ahead = if flushing { 3 * sps } else { tail + 3 * sps };
        let start = sps;
        if self.pos < start {
            self.pos = start;
        }
        // Sliding one-symbol integrations either side of the symbol.
        let h = sps / 2;
        while self.pos + ahead < self.buf.len() {
            let e = self.pos;
            let d = self.step(e);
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
                let pw = self.buf[e - h..e - h + sps].iter().map(|v| v.norm_sqr() as f64).sum::<f64>()
                    / sps as f64;
                self.noise = if self.noise == 0.0 { pw } else { self.noise * 0.98 + pw * 0.02 };
            }
            if !hit || e < (self.nbits - 1) * sps + sps {
                self.pos += 1;
                continue;
            }
            // `e` is the last access-address symbol; pick the best of the
            // next sample phases, then decode.
            let best = (e..e + sps)
                .filter_map(|c| self.fit(c).map(|f| (c, f)))
                .max_by(|a, b| a.1 .2.total_cmp(&b.1 .2));
            let decoded = best.and_then(|(c, (dc, _gain, _q))| self.decode(c, dc));
            match decoded {
                Some((pkt, end)) if pkt.crc_ok => {
                    out.push(pkt);
                    for r in &mut self.regs {
                        *r = 0;
                    }
                    self.pos = end;
                }
                other => {
                    if other.is_some() {
                        self.crc_failures += 1;
                    }
                    self.pos += 1;
                }
            }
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

    /// Least-squares fit of the known bits ending at symbol `last`: the
    /// phase step is `dc + gain·(±1)`. Returns (dc, gain, quality).
    fn fit(&self, last: usize) -> Option<(f32, f32, f32)> {
        let sps = self.sps;
        let n = self.nbits;
        if last < (n - 1) * sps + sps || last + 2 * sps > self.buf.len() {
            return None;
        }
        let first = last - (n - 1) * sps;
        let (mut sv, mut sp, mut svp) = (0f32, 0f32, 0f32);
        let mut vals = Vec::with_capacity(n);
        for k in 0..n {
            let v = self.step(first + k * sps).arg();
            let p = if (self.pattern >> (n - 1 - k)) & 1 == 1 { 1.0 } else { -1.0 };
            sv += v;
            sp += p;
            svp += v * p;
            vals.push((v, p));
        }
        let nf = n as f32;
        let var_p = nf - sp * sp / nf;
        let gain = (svp - sv * sp / nf) / var_p;
        if gain <= 0.2 {
            return None;
        }
        let dc = (sv - gain * sp) / nf;
        let resid: f32 = vals.iter().map(|(v, p)| (v - dc - gain * p).powi(2)).sum::<f32>() / nf;
        Some((dc, gain, gain * gain / resid.max(1e-6)))
    }

    fn decode(&self, last: usize, dc: f32) -> Option<(RawPacket, usize)> {
        let sps = self.sps;
        let first_data = last + sps;
        let bit_at = |k: usize| -> Option<u8> {
            let e = first_data + k * sps;
            (e + 2 * sps <= self.buf.len()).then(|| (self.step(e).arg() > dc) as u8)
        };
        let mut w = ll::Whitener::new(self.channel);
        let mut hdr = [0u8; 2];
        for k in 0..16 {
            hdr[k / 8] |= (bit_at(k)? ^ w.next_bit()) << (k % 8);
        }
        let total = 2 + hdr[1] as usize + 3;
        let mut bytes = vec![0u8; total];
        bytes[..2].copy_from_slice(&hdr);
        for k in 16..total * 8 {
            bytes[k / 8] |= (bit_at(k)? ^ w.next_bit()) << (k % 8);
        }
        let (pdu, crc) = bytes.split_at(total - 3);
        let crc_ok = ll::crc_ok(ll::ADV_CRC_INIT, pdu, crc);
        let n = self.nbits;
        let a = last - (n - 1) * sps;
        let power = self.buf[a..last + sps].iter().map(|v| v.norm_sqr() as f64).sum::<f64>()
            / (n * sps) as f64;
        let noise = self.noise.max(1e-12);
        let snr = if power > noise { 10.0 * ((power - noise) / noise).log10() } else { -20.0 };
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
