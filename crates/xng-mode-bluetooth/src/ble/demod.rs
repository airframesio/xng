//! LE 1M advertising-channel receiver: soft symbols → packets.
//!
//! Search: at every sample, take the eight symbols a preamble would occupy
//! as the carrier-offset reference (an alternating preamble averages to
//! zero deviation), slice the following 32 symbols against it and compare
//! with the advertising access address. A hit is refined over one symbol
//! period to the sampling phase with the widest eye. The PDU is then
//! sliced at that fixed phase, de-whitened for the channel and checked
//! with the CRC-24.
//!
//! When the CRC fails the receiver retries the neighbouring sampling phase
//! and then tries flipping the least reliable soft decisions (at most two
//! of the eight weakest bits). A packet recovered that way is reported
//! with `repaired_bits` set.

use super::ll::{self, Whitener, ADV_ACCESS_ADDRESS, ADV_CRC_INIT};
use crate::gfsk::{dbfs, offset_hz, Front};
use num_complex::Complex;
use std::collections::VecDeque;

/// Preamble (8) + access address (32) symbols.
const SYNC_SYMBOLS: u64 = 40;
/// Bit errors tolerated across preamble + access address.
const MAX_SYNC_ERRORS: u32 = 2;
/// Largest PDU: 2 header bytes + 255 payload bytes.
const MAX_PDU: usize = 257;
/// Weakest soft decisions considered for CRC-guided repair.
const REPAIR_CANDIDATES: usize = 8;

/// One demodulated advertising-channel packet.
#[derive(Debug, Clone, PartialEq)]
pub struct RawPacket {
    /// De-whitened PDU: header + payload, without the CRC.
    pub pdu: Vec<u8>,
    pub crc_ok: bool,
    /// Bits flipped by CRC-guided repair (0 for a clean decode).
    pub repaired_bits: u8,
    /// Mean power over the packet, dBFS.
    pub rssi_dbfs: f32,
    /// Packet power over the noise floor, dB, once the floor is known.
    pub snr_db: Option<f32>,
    /// Carrier offset from the channel centre, Hz.
    pub freq_offset_hz: f32,
    /// Absolute channel-rate sample index of the last access-address symbol.
    pub sample_index: u64,
}

#[derive(Debug, Clone, Copy)]
struct Candidate {
    /// Sample index of the last access-address symbol at the best phase.
    n: u64,
    /// Sample index of the latest hit belonging to this candidate.
    last_hit: u64,
    score: f32,
}

/// Streaming LE 1M packet receiver for one advertising channel.
pub struct BleDemod {
    front: Front,
    channel: u8,
    next: u64,
    cand: Option<Candidate>,
    queue: VecDeque<Candidate>,
    skip_until: u64,
    /// Packets whose access address matched (CRC good or bad).
    pub packets_seen: u64,
    /// Whether CRC-guided repair is attempted.
    pub repair: bool,
}

enum Attempt {
    NeedMore,
    Done(Option<RawPacket>, u64),
}

impl BleDemod {
    /// `sps` samples per symbol of the channel-rate IQ fed to
    /// [`Self::process`]; `channel` is the link-layer channel index, which
    /// seeds the whitener.
    pub fn new(sps: usize, channel: u8) -> Self {
        Self {
            // GFSK at BT 0.5 and h 0.5 fits within ±600 kHz, which also
            // leaves room for the ±150 kHz carrier tolerance.
            front: Front::new(sps, 650_000.0),
            channel,
            next: 0,
            cand: None,
            queue: VecDeque::new(),
            skip_until: 0,
            packets_seen: 0,
            repair: true,
        }
    }

    pub fn level_dbfs(&self) -> f32 {
        self.front.level_dbfs()
    }

    /// Noise floor in dBFS, once known.
    pub fn noise_dbfs(&self) -> Option<f32> {
        self.front.noise_power().map(dbfs)
    }

    /// Feed channel-rate IQ; returns every packet completed by this block
    /// (both CRC-good and CRC-bad).
    pub fn process(&mut self, iq: &[Complex<f32>]) -> Vec<RawPacket> {
        self.front.push(iq);
        let mut out = Vec::new();
        self.search();
        self.drain(false, &mut out);
        let keep = self
            .queue
            .front()
            .map(|c| c.n)
            .into_iter()
            .chain(self.cand.map(|c| c.n))
            .chain(std::iter::once(self.next))
            .min()
            .unwrap_or(self.next);
        let s = self.front.sps() as u64;
        self.front.trim(keep.saturating_sub((SYNC_SYMBOLS + 2) * s));
        out
    }

    /// Decode whatever is still pending at the end of a stream.
    pub fn flush(&mut self) -> Vec<RawPacket> {
        let mut out = Vec::new();
        if let Some(c) = self.cand.take() {
            self.queue.push_back(c);
        }
        self.drain(true, &mut out);
        out
    }

    fn search(&mut self) {
        let s = self.front.sps() as u64;
        let end = self.front.end();
        let first = self.front.base() + (SYNC_SYMBOLS - 1) * s;
        if self.next < first {
            self.next = first;
        }
        while self.next < end {
            let n = self.next;
            self.next += 1;
            if let Some(c) = self.cand {
                if n > c.last_hit + s {
                    self.queue.push_back(c);
                    self.cand = None;
                }
            }
            if n < self.skip_until {
                continue;
            }
            let Some(score) = self.sync_score(n) else { continue };
            match &mut self.cand {
                Some(c) => {
                    c.last_hit = n;
                    if score > c.score {
                        c.score = score;
                        c.n = n;
                    }
                }
                None => self.cand = Some(Candidate { n, last_hit: n, score }),
            }
        }
    }

    /// If the 40 symbols ending at `n` look like preamble + access address,
    /// return the eye opening (higher is a better sampling phase).
    #[inline]
    fn sync_score(&self, n: u64) -> Option<f32> {
        let s = self.front.sps();
        let m = self.front.mf_from(n - (SYNC_SYMBOLS - 1) * s as u64);
        // m[k * s] is symbol k of the 40 (k = 0 is the first preamble bit).
        let mut dc = 0.0;
        for k in 0..8 {
            dc += m[k * s];
        }
        dc /= 8.0;
        let mut errs = 0;
        // Newest symbols first: random data fails within a few compares.
        for i in (0..32).rev() {
            let bit = (ADV_ACCESS_ADDRESS >> i) & 1 == 1;
            if (m[(8 + i) * s] > dc) != bit {
                errs += 1;
                if errs > MAX_SYNC_ERRORS {
                    return None;
                }
            }
        }
        // The advertising access address starts with a zero, so the
        // preamble is 0,1,0,1,0,1,0,1 in transmit order.
        for k in 0..8 {
            if (m[k * s] > dc) != (k & 1 == 1) {
                errs += 1;
                if errs > MAX_SYNC_ERRORS {
                    return None;
                }
            }
        }
        let mut score = 0.0;
        for k in 0..SYNC_SYMBOLS as usize {
            score += (m[k * s] - dc).abs();
        }
        Some(score)
    }

    fn drain(&mut self, flushing: bool, out: &mut Vec<RawPacket>) {
        while let Some(&c) = self.queue.front() {
            if c.n < self.skip_until {
                self.queue.pop_front();
                continue;
            }
            match self.attempt(&c, flushing) {
                Attempt::NeedMore => break,
                Attempt::Done(pkt, end) => {
                    self.queue.pop_front();
                    if let Some(p) = pkt {
                        self.packets_seen += 1;
                        if p.crc_ok {
                            // Nothing else can start inside a good packet.
                            self.skip_until = end;
                            if self.cand.is_some_and(|k| k.n < end) {
                                self.cand = None;
                            }
                        }
                        out.push(p);
                    }
                }
            }
        }
    }

    /// Slice `count` symbols following the sync at phase `n`; returns hard
    /// bits and the distance of each soft value from the threshold.
    fn slice(&self, n: u64, count: usize) -> (Vec<u8>, Vec<f32>, f32) {
        let s = self.front.sps();
        let sync = self.front.mf_from(n - (SYNC_SYMBOLS - 1) * s as u64);
        // Reference from all 40 known symbols: amplitude first (against the
        // preamble mean), then the offset with the data removed.
        let mut pre = 0.0;
        for k in 0..8 {
            pre += sync[k * s];
        }
        pre /= 8.0;
        let known = |k: usize| -> f32 {
            let bit = if k < 8 { k & 1 == 1 } else { (ADV_ACCESS_ADDRESS >> (k - 8)) & 1 == 1 };
            if bit { 1.0 } else { -1.0 }
        };
        let mut amp = 0.0;
        for k in 0..40 {
            amp += known(k) * (sync[k * s] - pre);
        }
        amp = (amp / 40.0).max(1e-3);
        let mut dc = 0.0;
        for k in 0..40 {
            dc += sync[k * s] - amp * known(k);
        }
        dc /= 40.0;
        let start_dc = dc;

        let data = self.front.mf_from(n + s as u64);
        let mut bits = Vec::with_capacity(count);
        let mut rel = Vec::with_capacity(count);
        for k in 0..count {
            let v = data[k * s] - dc;
            let bit = v > 0.0;
            bits.push(bit as u8);
            rel.push(v.abs());
            // Decision-directed offset tracking for carrier drift.
            let e = v - if bit { amp } else { -amp };
            dc += 0.01 * e.clamp(-amp, amp);
        }
        (bits, rel, start_dc)
    }

    fn attempt(&self, c: &Candidate, flushing: bool) -> Attempt {
        let s = self.front.sps() as u64;
        let end = self.front.end();
        // One spare symbol so the ±1 sample retries stay inside history.
        let avail = ((end - 1).saturating_sub(c.n + s) / s) as usize;
        if avail < 16 {
            return if flushing { Attempt::Done(None, c.n) } else { Attempt::NeedMore };
        }
        // Read the length from the header at the best phase.
        let (hdr_bits, _, _) = self.slice(c.n, 16);
        let mut hdr = pack(&hdr_bits);
        ll::whiten(self.channel, &mut hdr);
        let total_bits = (2 + hdr[1] as usize + 3) * 8;
        if avail < total_bits {
            return if flushing { Attempt::Done(None, c.n) } else { Attempt::NeedMore };
        }
        let pkt_end = c.n + (total_bits as u64 + 1) * s;
        let start = c.n - (SYNC_SYMBOLS - 1) * s;
        let power = self.front.mean_power(start, pkt_end);
        let snr_db = self
            .front
            .noise_power()
            .map(|nf| 10.0 * ((power / nf.max(1e-12)) - 1.0).max(1e-3).log10());

        let mut first: Option<RawPacket> = None;
        // Best phase, then its neighbours.
        for dn in [0i64, -1, 1] {
            let n = (c.n as i64 + dn) as u64;
            let (bits, rel, dc) = self.slice(n, total_bits);
            // The length may differ at another phase; only accept the same
            // framing so the retry cannot run past the samples checked.
            let (bytes, repaired) = match self.check(&bits, &rel, total_bits) {
                Some(v) => v,
                None => {
                    if first.is_none() {
                        let mut bytes = pack(&bits);
                        ll::whiten(self.channel, &mut bytes);
                        bytes.truncate(bytes.len() - 3);
                        first = Some(RawPacket {
                            pdu: bytes,
                            crc_ok: false,
                            repaired_bits: 0,
                            rssi_dbfs: dbfs(power),
                            snr_db,
                            freq_offset_hz: offset_hz(dc),
                            sample_index: c.n,
                        });
                    }
                    continue;
                }
            };
            return Attempt::Done(
                Some(RawPacket {
                    pdu: bytes,
                    crc_ok: true,
                    repaired_bits: repaired,
                    rssi_dbfs: dbfs(power),
                    snr_db,
                    freq_offset_hz: offset_hz(dc),
                    sample_index: n,
                }),
                pkt_end,
            );
        }
        Attempt::Done(first, pkt_end)
    }

    /// De-whiten and CRC-check `bits`; on failure try flipping the weakest
    /// decisions. Returns the PDU and the number of repaired bits.
    fn check(&self, bits: &[u8], rel: &[f32], total_bits: usize) -> Option<(Vec<u8>, u8)> {
        let mut white = vec![0u8; bits.len()];
        let mut w = Whitener::new(self.channel);
        for b in white.iter_mut() {
            *b = w.next_bit();
        }
        let verify = |bits: &[u8]| -> Option<Vec<u8>> {
            let plain: Vec<u8> = bits.iter().zip(&white).map(|(a, b)| a ^ b).collect();
            let bytes = pack(&plain);
            // A repair must not change the framing it was sliced for.
            if (2 + bytes[1] as usize + 3) * 8 != total_bits {
                return None;
            }
            let n = bytes.len() - 3;
            ll::crc_ok(ADV_CRC_INIT, &bytes[..n], &bytes[n..]).then(|| bytes[..n].to_vec())
        };
        if let Some(pdu) = verify(bits) {
            return Some((pdu, 0));
        }
        if !self.repair || bits.len() > (MAX_PDU + 3) * 8 {
            return None;
        }
        let mut order: Vec<usize> = (0..bits.len()).collect();
        order.sort_by(|&a, &b| rel[a].total_cmp(&rel[b]));
        order.truncate(REPAIR_CANDIDATES);
        let mut trial = bits.to_vec();
        for &i in &order {
            trial[i] ^= 1;
            if let Some(pdu) = verify(&trial) {
                return Some((pdu, 1));
            }
            trial[i] ^= 1;
        }
        for (a, &i) in order.iter().enumerate() {
            for &j in &order[a + 1..] {
                trial[i] ^= 1;
                trial[j] ^= 1;
                if let Some(pdu) = verify(&trial) {
                    return Some((pdu, 2));
                }
                trial[i] ^= 1;
                trial[j] ^= 1;
            }
        }
        None
    }
}

/// Pack bits (transmit order, LSB first) into bytes; a trailing partial
/// byte is dropped.
pub fn pack(bits: &[u8]) -> Vec<u8> {
    bits.chunks_exact(8)
        .map(|c| c.iter().enumerate().fold(0u8, |acc, (i, &b)| acc | (b << i)))
        .collect()
}

/// Unpack bytes to bits in transmit order (LSB first).
pub fn unpack(bytes: &[u8]) -> Vec<u8> {
    bytes.iter().flat_map(|&b| (0..8).map(move |i| (b >> i) & 1)).collect()
}

/// The on-air bit sequence of an advertising packet on `channel`: preamble,
/// access address, whitened PDU and CRC. For modulators and tests.
pub fn air_bits(channel: u8, pdu: &[u8]) -> Vec<u8> {
    let mut body = pdu.to_vec();
    body.extend(ll::crc24_wire(ADV_CRC_INIT, pdu));
    ll::whiten(channel, &mut body);
    let mut bytes = vec![0xAA];
    bytes.extend(ADV_ACCESS_ADDRESS.to_le_bytes());
    bytes.extend(body);
    unpack(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ble::{build_adv_pdu, PduType};
    use crate::gfsk::{modulate, testing::*};

    fn sample_pdu(tag: u8) -> Vec<u8> {
        let mut data = vec![0x02, 0x01, 0x06, 0x09, 0x09];
        data.extend(b"xng-test");
        data.extend([0x03, 0x03, tag, 0xFE]);
        build_adv_pdu(PduType::AdvInd, true, &[0xC0, tag, 2, 3, 4, 5], &data)
    }

    fn run(sps: usize, channel: u8, iq: &[Complex<f32>], chunk: usize) -> Vec<RawPacket> {
        let mut d = BleDemod::new(sps, channel);
        let mut out = Vec::new();
        for c in iq.chunks(chunk) {
            out.extend(d.process(c));
        }
        out.extend(d.flush());
        out
    }

    #[test]
    fn clean_loopback_all_adv_channels_and_rates() {
        for sps in [2usize, 4, 8] {
            for channel in [37u8, 38, 39] {
                let pdu = sample_pdu(channel);
                let mut iq = vec![Complex::new(0.0, 0.0); 300];
                iq.extend(modulate(&air_bits(channel, &pdu), sps, 0.5, 0.5));
                iq.extend(vec![Complex::new(0.0, 0.0); 300]);
                let got = run(sps, channel, &iq, 4096);
                assert_eq!(got.len(), 1, "sps {sps} ch {channel}");
                assert!(got[0].crc_ok);
                assert_eq!(got[0].repaired_bits, 0);
                assert_eq!(got[0].pdu, pdu);
            }
        }
    }

    #[test]
    fn wrong_channel_fails_crc() {
        let pdu = sample_pdu(1);
        let iq = modulate(&air_bits(37, &pdu), 4, 0.5, 0.5);
        let got = run(4, 38, &iq, 4096);
        assert!(got.iter().all(|p| !p.crc_ok));
    }

    #[test]
    fn carrier_offset_noise_and_chunking() {
        let mut rng = Rng(0x1234_5678_9ABC_DEF1);
        for (cfo, chunk) in [(-120_000.0, 97usize), (0.0, 1000), (150_000.0, 65_536)] {
            let mut iq = noise(2000, 1e-4, &mut rng);
            let mut sent = Vec::new();
            for tag in 0..6u8 {
                let pdu = sample_pdu(tag);
                // Modulation index anywhere in the allowed 0.45–0.55.
                let h = 0.45 + 0.02 * tag as f64;
                let mut burst = modulate(&air_bits(37, &pdu), 4, h, 0.1);
                shift(&mut burst, cfo, 4e6);
                // 20 dB SNR in the 4 MHz capture bandwidth.
                add_noise(&mut burst, 1e-4, &mut rng);
                iq.extend(burst);
                iq.extend(noise(700 + 13 * tag as usize, 1e-4, &mut rng));
                sent.push(pdu);
            }
            let got: Vec<_> = run(4, 37, &iq, chunk).into_iter().filter(|p| p.crc_ok).collect();
            assert_eq!(got.len(), sent.len(), "cfo {cfo}");
            for (g, s) in got.iter().zip(&sent) {
                assert_eq!(&g.pdu, s);
                assert!((g.freq_offset_hz - cfo as f32).abs() < 25_000.0, "{} vs {cfo}", g.freq_offset_hz);
                assert!((g.rssi_dbfs + 20.0).abs() < 2.0, "rssi {}", g.rssi_dbfs);
            }
        }
    }

    #[test]
    fn noise_alone_yields_no_good_packets() {
        let mut rng = Rng(42);
        let iq = noise(2_000_000, 0.01, &mut rng);
        let got = run(4, 37, &iq, 8192);
        assert!(got.iter().all(|p| !p.crc_ok));
        assert!(got.len() < 20, "{} false syncs in 0.5 s of noise", got.len());
    }

    #[test]
    fn repairs_weak_bits_guided_by_the_crc() {
        let pdu = sample_pdu(9);
        let d = BleDemod::new(4, 37);
        let clean = air_bits(37, &pdu)[40..].to_vec();
        let total = clean.len();
        for flips in [vec![57usize], vec![20, 133]] {
            let mut bits = clean.clone();
            let mut rel = vec![1.0f32; total];
            for &i in &flips {
                bits[i] ^= 1;
                rel[i] = 0.05;
            }
            // A few other weak but correct decisions.
            rel[3] = 0.1;
            rel[77] = 0.2;
            let (got, n) = d.check(&bits, &rel, total).expect("repairable");
            assert_eq!(got, pdu);
            assert_eq!(n as usize, flips.len());
        }
        // A confident error is not searched for.
        let mut bits = clean.clone();
        bits[57] ^= 1;
        let mut rel = vec![1.0f32; total];
        rel[57] = 2.0;
        assert!(d.check(&bits, &rel, total).is_none());
        assert_eq!(d.check(&clean, &rel, total).unwrap().1, 0);
    }

    #[test]
    fn pack_unpack() {
        let b = [0xD6, 0xBE, 0x89, 0x8E, 0x01];
        assert_eq!(pack(&unpack(&b)), b);
        assert_eq!(unpack(&[0x01])[0], 1);
    }
}
