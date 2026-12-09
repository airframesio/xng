//! Bluetooth Classic (BR) receiver for one 1 MHz channel: finds access
//! codes of any LAP in the soft-symbol stream and hands the bits that
//! follow to the baseband decoder, then keeps per-piconet state.
//!
//! Search. A BR packet has only a four-bit preamble, so the slicing
//! threshold has to come from the sync word itself. For each sample the
//! receiver keeps the mean and variance of the last 64 symbol-spaced soft
//! values. Noise through a phase detector is uniform (variance π²/3 ≈ 3.3)
//! while a captured GFSK burst is two tight clusters, so a low variance
//! gates the expensive part: slice the 64 values about their mean (with a
//! correction for the word's imbalance), read the LAP out of the sliced
//! word, regenerate that LAP's sync word and count disagreements over the
//! 34 parity and 6 Barker bits plus the preamble.
//!
//! A piconet hops over 79 channels 1600 times a second, so one channel sees
//! about one packet in 79. That is enough to list the piconets in range
//! and, over time, recover each master's UAP.

use super::{decode_packet, is_inquiry_lap, packet_type_name, Decoded, Payload, SyncTable, DCI};
use crate::ble::ad::{describe_adv_data, hex};
use crate::ble::tables;
use crate::gfsk::{dbfs, offset_hz, Front};
use num_complex::Complex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};

const SYNC_SYMBOLS: u64 = 64;
/// Disagreements tolerated over parity, Barker bits and preamble (44 bits).
const MAX_AC_ERRORS: u32 = 3;
/// Soft-value variance below which a burst is assumed present.
const VARIANCE_GATE: f64 = 2.2;
/// Symbols needed after the sync word for the longest packet: trailer,
/// header and a DM5 payload.
const MAX_AFTER_SYNC: usize = 4 + 54 + 2745;
/// Per-phase running sums are rebuilt this often to stop rounding drift.
const RESUM_INTERVAL: u64 = 1 << 20;

/// One access code found on air, with the bits that followed it.
#[derive(Debug, Clone, PartialEq)]
pub struct RawClassic {
    pub lap: u32,
    /// Disagreements with the LAP's sync word and preamble.
    pub ac_errors: u32,
    /// Received bits after the 72-bit access code, for as long as the
    /// burst lasted. Empty for an ID packet.
    pub bits: Vec<u8>,
    pub rssi_dbfs: f32,
    pub snr_db: Option<f32>,
    pub freq_offset_hz: f32,
    /// Channel-rate sample index of the last sync-word symbol.
    pub sample_index: u64,
}

impl RawClassic {
    /// True when a packet header followed the access code.
    pub fn has_header(&self) -> bool {
        self.bits.len() >= 54
    }
}

#[derive(Debug, Clone, Copy)]
struct Candidate {
    n: u64,
    last_hit: u64,
    lap: u32,
    errs: u32,
    score: f32,
    dc: f32,
    amp: f32,
}

/// Streaming access-code searcher for one channel.
pub struct ClassicDemod {
    front: Front,
    table: SyncTable,
    next: u64,
    cand: Option<Candidate>,
    queue: VecDeque<Candidate>,
    /// Running sum and sum of squares of the last 64 symbols, per phase.
    sum: Vec<f64>,
    sumsq: Vec<f64>,
    /// Sample index from which the running sums are valid.
    sums_from: u64,
    /// Access codes found.
    pub ac_seen: u64,
}

impl ClassicDemod {
    pub fn new(sps: usize) -> Self {
        Self {
            front: Front::new(sps, 500_000.0),
            table: SyncTable::new(),
            next: 0,
            cand: None,
            queue: VecDeque::new(),
            sum: vec![0.0; sps],
            sumsq: vec![0.0; sps],
            sums_from: u64::MAX,
            ac_seen: 0,
        }
    }

    pub fn level_dbfs(&self) -> f32 {
        self.front.level_dbfs()
    }

    pub fn noise_dbfs(&self) -> Option<f32> {
        self.front.noise_power().map(dbfs)
    }

    pub fn process(&mut self, iq: &[Complex<f32>]) -> Vec<RawClassic> {
        self.front.push(iq);
        self.search();
        let mut out = Vec::new();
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
        let before = self.front.base();
        self.front.trim(keep.saturating_sub((SYNC_SYMBOLS + 8) * s));
        if self.front.base() != before && self.sums_from < self.front.base() {
            self.sums_from = u64::MAX;
        }
        out
    }

    /// Decode what is still pending at the end of a stream.
    pub fn flush(&mut self) -> Vec<RawClassic> {
        if let Some(c) = self.cand.take() {
            self.queue.push_back(c);
        }
        let mut out = Vec::new();
        self.drain(true, &mut out);
        out
    }

    /// Rebuild the per-phase window sums so they describe the `sps`
    /// samples ending at `n - 1`.
    fn rebuild_sums(&mut self, n: u64) {
        let s = self.front.sps() as u64;
        for phase in 0..s {
            // Newest sample with this phase strictly before n.
            let newest = n - 1 - ((n - 1 + s - phase) % s);
            let (mut a, mut b) = (0f64, 0f64);
            for k in 0..SYNC_SYMBOLS {
                let v = self.front.mf(newest - k * s) as f64;
                a += v;
                b += v * v;
            }
            self.sum[phase as usize] = a;
            self.sumsq[phase as usize] = b;
        }
        self.sums_from = n;
    }

    fn search(&mut self) {
        let s = self.front.sps() as u64;
        let end = self.front.end();
        // Room for the sync word, the preamble and one window of sums.
        let first = self.front.base() + (SYNC_SYMBOLS + 5) * s;
        if self.next < first {
            self.next = first;
            self.sums_from = u64::MAX;
        }
        while self.next < end {
            let n = self.next;
            if self.sums_from == u64::MAX || n - self.sums_from >= RESUM_INTERVAL {
                self.rebuild_sums(n);
            }
            self.next += 1;
            let phase = (n % s) as usize;
            let v = self.front.mf(n) as f64;
            let old = self.front.mf(n - SYNC_SYMBOLS * s) as f64;
            self.sum[phase] += v - old;
            self.sumsq[phase] += v * v - old * old;

            if let Some(c) = self.cand {
                if n > c.last_hit + s {
                    self.queue.push_back(c);
                    self.cand = None;
                }
            }
            let mean = self.sum[phase] / SYNC_SYMBOLS as f64;
            if self.sumsq[phase] / SYNC_SYMBOLS as f64 - mean * mean > VARIANCE_GATE {
                continue;
            }
            let Some(hit) = self.sync_at(n) else { continue };
            match &mut self.cand {
                // A different LAP one sample later is a different packet
                // only in theory; keep the better reading.
                Some(c) => {
                    c.last_hit = n;
                    if (hit.errs, -hit.score) < (c.errs, -c.score) {
                        let last_hit = c.last_hit;
                        *c = hit;
                        c.last_hit = last_hit;
                    }
                }
                None => self.cand = Some(hit),
            }
        }
    }

    /// Test the 64 symbols ending at sample `n` for an access code.
    fn sync_at(&self, n: u64) -> Option<Candidate> {
        let s = self.front.sps();
        let m = self.front.mf_from(n - (SYNC_SYMBOLS + 3) * s as u64);
        // m[(4 + i) * s] is sync symbol i; m[k * s], k < 4, the preamble.
        let sym = |i: usize| m[(4 + i) * s];
        let mut mean = 0.0;
        for i in 0..64 {
            mean += sym(i);
        }
        mean /= 64.0;
        // First pass about the mean, to learn amplitude and imbalance.
        let (mut ones, mut amp) = (0i32, 0.0);
        for i in 0..64 {
            let d = sym(i) - mean;
            ones += (d > 0.0) as i32;
            amp += d.abs();
        }
        amp /= 64.0;
        let dc = mean - amp * (2 * ones - 64) as f32 / 64.0;
        let mut word = 0u64;
        for i in 0..64 {
            word |= ((sym(i) > dc) as u64) << i;
        }
        let (lap, mut errs) = self.table.check(word);
        if errs > MAX_AC_ERRORS {
            return None;
        }
        // Preamble: alternates, ending opposite to the first sync bit.
        let s0 = word & 1 == 1;
        for k in 0..4 {
            let expect = s0 ^ (k & 1 == 1);
            if (m[k * s] > dc) != expect {
                errs += 1;
            }
        }
        if errs > MAX_AC_ERRORS {
            return None;
        }
        // Refine threshold and amplitude against the regenerated word.
        let good = self.table.sync_word(lap);
        let bit = |i: usize| if (good >> i) & 1 == 1 { 1.0f32 } else { -1.0 };
        let mut a = 0.0;
        for i in 0..64 {
            a += bit(i) * (sym(i) - dc);
        }
        let a = (a / 64.0).max(1e-3);
        let mut dc2 = 0.0;
        let mut score = 0.0;
        for i in 0..64 {
            dc2 += sym(i) - a * bit(i);
            score += bit(i) * (sym(i) - dc);
        }
        Some(Candidate { n, last_hit: n, lap, errs, score, dc: dc2 / 64.0, amp: a })
    }

    fn drain(&mut self, flushing: bool, out: &mut Vec<RawClassic>) {
        let s = self.front.sps() as u64;
        while let Some(&c) = self.queue.front() {
            let avail = (self.front.end() - 1).saturating_sub(c.n) / s;
            if (avail as usize) < MAX_AFTER_SYNC && !flushing {
                break;
            }
            self.queue.pop_front();
            self.ac_seen += 1;
            out.push(self.extract(&c, avail as usize));
        }
    }

    fn extract(&self, c: &Candidate, avail: usize) -> RawClassic {
        let s = self.front.sps();
        let su = s as u64;
        let sync_start = c.n - (SYNC_SYMBOLS - 1) * su;
        let sync_power = self.front.mean_power(sync_start, c.n + 1);
        let count = avail.min(MAX_AFTER_SYNC);
        // The burst lasts while the power stays near the sync word's.
        let mut len = 0;
        let mut k = 0;
        while k < count {
            let from = c.n + 1 + (k as u64) * su;
            let p = self.front.mean_power(from, from + 8 * su);
            if p < 0.25 * sync_power {
                break;
            }
            k += 8;
            len = k.min(count);
        }
        let mut bits = Vec::new();
        // Trailer (4) + header (54) present?
        if len >= 58 {
            let data = self.front.mf_from(c.n + su);
            let mut dc = c.dc;
            // Skip the four trailer symbols but let them steer the threshold.
            for i in 0..len {
                let v = data[i * s] - dc;
                let b = v > 0.0;
                if i >= 4 {
                    bits.push(b as u8);
                }
                let e = v - if b { c.amp } else { -c.amp };
                dc += 0.01 * e.clamp(-c.amp, c.amp);
            }
        }
        let burst_end = c.n + 1 + (len.max(4) as u64) * su;
        let power = self.front.mean_power(sync_start, burst_end);
        RawClassic {
            lap: c.lap,
            ac_errors: c.errs,
            bits,
            rssi_dbfs: dbfs(power),
            snr_db: self
                .front
                .noise_power()
                .map(|nf| 10.0 * ((power / nf.max(1e-12)) - 1.0).max(1e-3).log10()),
            freq_offset_hz: offset_hz(c.dc),
            sample_index: c.n,
        }
    }
}

/// One reportable Bluetooth Classic observation.
#[derive(Debug, Clone, PartialEq)]
pub struct Sighting {
    /// `inquiry` (a device is scanning), `fhs` (inquiry response with the
    /// responder's full address), `eir` (extended inquiry response data) or
    /// `piconet` (traffic on a piconet, identified by its master's LAP).
    pub kind: &'static str,
    pub lap: u32,
    pub details: Value,
    pub rssi_dbfs: f32,
    pub snr_db: Option<f32>,
    pub freq_offset_hz: f32,
    /// True when a CRC or the sync-word parity vouches for the content.
    pub verified: bool,
    pub sample_index: u64,
}

#[derive(Debug, Default)]
struct Piconet {
    packets: u64,
    first_seen: u64,
    last_seen: u64,
    last_emit: Option<u64>,
    uap: Option<u8>,
    uap_votes: HashMap<u8, u32>,
    /// Packets seen since the last report.
    pending: u64,
}

/// Turns access-code hits into sightings: confirms piconets, votes on
/// UAPs, decodes inquiry responses and rate-limits the reports.
pub struct ClassicTracker {
    rate: f64,
    channel: Option<u8>,
    piconets: HashMap<u32, Piconet>,
    /// Address from the most recent FHS and when it was heard, to label
    /// the extended inquiry response that follows it.
    last_fhs: Option<(u64, String)>,
    /// Seconds between repeated reports of the same piconet.
    pub report_interval_s: f64,
}

impl ClassicTracker {
    /// `rate` is the channel sample rate the sample indexes count in;
    /// `channel` the BR channel number (0–78) if known.
    pub fn new(rate: f64, channel: Option<u8>) -> Self {
        Self { rate, channel, piconets: HashMap::new(), last_fhs: None, report_interval_s: 5.0 }
    }

    /// Number of piconets (non-inquiry LAPs) seen at least twice or
    /// verified by a payload CRC.
    pub fn confirmed_piconets(&self) -> usize {
        self.piconets.values().filter(|p| p.last_emit.is_some()).count()
    }

    fn base_details(&self, raw: &RawClassic) -> Map<String, Value> {
        let mut d = Map::new();
        d.insert("lap".into(), format!("{:06X}", raw.lap).into());
        if let Some(c) = self.channel {
            d.insert("channel".into(), c.into());
        }
        d.insert("ac_errors".into(), raw.ac_errors.into());
        d
    }

    fn sighting(&self, kind: &'static str, raw: &RawClassic, d: Map<String, Value>, verified: bool) -> Sighting {
        Sighting {
            kind,
            lap: raw.lap,
            details: Value::Object(d),
            rssi_dbfs: raw.rssi_dbfs,
            snr_db: raw.snr_db,
            freq_offset_hz: raw.freq_offset_hz,
            verified,
            sample_index: raw.sample_index,
        }
    }

    pub fn observe(&mut self, raw: &RawClassic) -> Vec<Sighting> {
        let now = raw.sample_index;
        let interval = (self.report_interval_s * self.rate) as u64;
        // Forget unconfirmed LAPs (mostly noise) after a minute, and cap
        // the table.
        if self.piconets.len() > 4096 {
            let horizon = now.saturating_sub((60.0 * self.rate) as u64);
            self.piconets.retain(|_, p| p.last_emit.is_some() || p.last_seen >= horizon);
        }
        if is_inquiry_lap(raw.lap) {
            return self.observe_inquiry(raw, interval);
        }

        let p = self.piconets.entry(raw.lap).or_insert_with(|| Piconet { first_seen: now, ..Default::default() });
        // A lone hit from long ago does not corroborate this one.
        if p.last_emit.is_none() && now.saturating_sub(p.last_seen) > (60.0 * self.rate) as u64 {
            p.packets = 0;
            p.uap_votes.clear();
        }
        p.packets += 1;
        p.pending += 1;
        p.last_seen = now;

        let mut header: Option<Decoded> = None;
        let mut crc_verified = false;
        let mut uap_new = false;
        if raw.has_header() {
            let found = decode_packet(&raw.bits, p.uap);
            match p.uap {
                Some(_) => {
                    // With the UAP known, a single consistent seed (or a
                    // verified payload) pins the header down.
                    if found.first().is_some_and(|d| d.crc_ok) || found.len() == 1 {
                        crc_verified = found[0].crc_ok;
                        header = Some(found[0].clone());
                    }
                }
                None => {
                    let good: Vec<&Decoded> = found.iter().filter(|d| d.crc_ok).collect();
                    if good.len() == 1 {
                        crc_verified = true;
                        let votes = p.uap_votes.entry(good[0].uap).or_insert(0);
                        *votes += 1;
                        // Two agreeing CRCs: a chance match is ~1e-6.
                        if *votes >= 2 {
                            p.uap = Some(good[0].uap);
                            uap_new = true;
                        }
                        header = Some(good[0].clone());
                    }
                }
            }
        }

        let confirmed = p.packets >= 2 || crc_verified;
        let due = match p.last_emit {
            None => confirmed,
            Some(t) => uap_new || now.saturating_sub(t) >= interval,
        };
        if !due {
            return Vec::new();
        }
        p.last_emit = Some(now);
        let (packets, pending, uap, first_seen) = (p.packets, p.pending, p.uap, p.first_seen);
        p.pending = 0;

        let mut d = self.base_details(raw);
        d.insert("packets".into(), packets.into());
        d.insert("packets_since_report".into(), pending.into());
        d.insert("tracked_s".into(), (((now - first_seen) as f64 / self.rate * 10.0).round() / 10.0).into());
        match uap {
            Some(u) => {
                d.insert("uap".into(), format!("{u:02X}").into());
                d.insert(
                    "bd_addr".into(),
                    format!(
                        "??:??:{u:02X}:{:02X}:{:02X}:{:02X}",
                        (raw.lap >> 16) & 0xFF,
                        (raw.lap >> 8) & 0xFF,
                        raw.lap & 0xFF
                    )
                    .into(),
                );
            }
            None => {
                d.insert(
                    "bd_addr".into(),
                    format!(
                        "??:??:??:{:02X}:{:02X}:{:02X}",
                        (raw.lap >> 16) & 0xFF,
                        (raw.lap >> 8) & 0xFF,
                        raw.lap & 0xFF
                    )
                    .into(),
                );
            }
        }
        if let Some(h) = &header {
            d.insert("packet_type".into(), packet_type_name(h.header.packet_type).into());
            d.insert("lt_addr".into(), h.header.lt_addr.into());
            d.insert("clk6".into(), h.clk6.into());
            if let Payload::Acl { llid, data } = &h.payload {
                d.insert("llid".into(), (*llid).into());
                d.insert("payload_len".into(), data.len().into());
            }
        }
        d.insert("has_header".into(), raw.has_header().into());
        vec![self.sighting("piconet", raw, d, crc_verified)]
    }

    fn observe_inquiry(&mut self, raw: &RawClassic, interval: u64) -> Vec<Sighting> {
        let now = raw.sample_index;
        if raw.has_header() {
            // Inquiry responses use the default check initialization.
            let found = decode_packet(&raw.bits, Some(DCI));
            let Some(best) = found.first().filter(|d| d.crc_ok) else {
                return Vec::new();
            };
            let mut d = self.base_details(raw);
            match &best.payload {
                Payload::Fhs(f) => {
                    let addr = f.bd_addr();
                    d.insert("bd_addr".into(), addr.clone().into());
                    d.insert("uap".into(), format!("{:02X}", f.uap).into());
                    d.insert("nap".into(), format!("{:04X}", f.nap).into());
                    d.insert("device_lap".into(), format!("{:06X}", f.lap).into());
                    d.insert("class_of_device".into(), super::class_of_device_json(f.class_of_device));
                    d.insert("eir_follows".into(), f.eir.into());
                    d.insert("clk27_2".into(), f.clk27_2.into());
                    d.insert("page_scan_repetition".into(), f.sr.into());
                    let oui = [(f.nap >> 8) as u8, f.nap as u8, f.uap, 0, 0, 0];
                    if let Some(v) = tables::drone_oui(&oui) {
                        d.insert("vendor".into(), v.into());
                        d.insert("tags".into(), json!(["drone_vendor"]));
                    }
                    self.last_fhs = Some((now, addr));
                    vec![self.sighting("fhs", raw, d, true)]
                }
                Payload::Acl { data, .. } => {
                    // The extended inquiry response follows its FHS by one
                    // slot (1250 µs) on the same channel.
                    if let Some((t, addr)) = &self.last_fhs {
                        if now.saturating_sub(*t) < (0.002 * self.rate) as u64 {
                            d.insert("bd_addr".into(), addr.clone().into());
                        }
                    }
                    let mut tags = Vec::new();
                    describe_adv_data(data, &mut d, &mut tags);
                    d.insert("eir_data".into(), hex(data).into());
                    if !tags.is_empty() {
                        d.insert("tags".into(), tags.into());
                    }
                    vec![self.sighting("eir", raw, d, true)]
                }
                Payload::None => Vec::new(),
            }
        } else {
            // ID packets: someone is running an inquiry. Report the first
            // and then a count at intervals.
            let p = self.piconets.entry(raw.lap).or_insert_with(|| Piconet { first_seen: now, ..Default::default() });
            p.packets += 1;
            p.pending += 1;
            p.last_seen = now;
            let due = match p.last_emit {
                None => p.packets >= 2,
                Some(t) => now.saturating_sub(t) >= interval,
            };
            if !due {
                return Vec::new();
            }
            p.last_emit = Some(now);
            let (packets, pending) = (p.packets, p.pending);
            p.pending = 0;
            let mut d = self.base_details(raw);
            d.insert(
                "access_code".into(),
                if raw.lap == super::GIAC_LAP { "general inquiry" } else if raw.lap == super::LIAC_LAP { "limited inquiry" } else { "dedicated inquiry" }.into(),
            );
            d.insert("packets".into(), packets.into());
            d.insert("packets_since_report".into(), pending.into());
            vec![self.sighting("inquiry", raw, d, false)]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{encode_packet, id_packet, Fhs, Header, GIAC_LAP};
    use super::*;
    use crate::gfsk::{modulate, testing::*};

    fn run(sps: usize, iq: &[Complex<f32>], chunk: usize) -> Vec<RawClassic> {
        let mut d = ClassicDemod::new(sps);
        let mut out = Vec::new();
        for c in iq.chunks(chunk) {
            out.extend(d.process(c));
        }
        out.extend(d.flush());
        out
    }

    fn dm1(lap: u32, uap: u8, clk6: u8, tag: u8) -> Vec<u8> {
        let header = Header { lt_addr: 1, packet_type: 3, flow: true, arqn: false, seqn: tag & 1 == 1 };
        let data: Vec<u8> = (0..12u8).map(|i| i.wrapping_mul(29).wrapping_add(tag)).collect();
        encode_packet(lap, uap, clk6, header, &Payload::Acl { llid: 2, data })
    }

    #[test]
    fn finds_any_lap_with_offset_and_noise() {
        let mut rng = Rng(7);
        for sps in [2usize, 4] {
            let rate = sps as f64 * 1e6;
            for (cfo, h) in [(0.0, 0.32), (60_000.0, 0.28), (-75_000.0, 0.35)] {
                let mut iq = noise(3000, 1e-4, &mut rng);
                let laps = [0x5F2A1Cu32, 0x000000, 0xFFFFFF, 0xC0FFEE, GIAC_LAP];
                for (i, &lap) in laps.iter().enumerate() {
                    let bits = if lap == GIAC_LAP { id_packet(lap) } else { dm1(lap, 0x4E, 9 + i as u8, i as u8) };
                    let mut burst = modulate(&bits, sps, h, 0.1);
                    shift(&mut burst, cfo, rate);
                    add_noise(&mut burst, 1e-4, &mut rng);
                    iq.extend(burst);
                    iq.extend(noise(900, 1e-4, &mut rng));
                }
                let got = run(sps, &iq, 4099);
                let seen: Vec<u32> = got.iter().map(|r| r.lap).collect();
                assert_eq!(seen, laps, "sps {sps} cfo {cfo}");
                for r in &got {
                    assert!(r.ac_errors <= 1);
                    assert!((r.freq_offset_hz - cfo as f32).abs() < 30_000.0, "{} vs {cfo}", r.freq_offset_hz);
                    if r.lap == GIAC_LAP {
                        assert!(!r.has_header());
                    } else {
                        let best = &decode_packet(&r.bits, None)[0];
                        assert!(best.crc_ok, "lap {:06x} sps {sps} cfo {cfo}", r.lap);
                        assert_eq!(best.uap, 0x4E);
                    }
                }
            }
        }
    }

    #[test]
    fn noise_alone_finds_almost_nothing() {
        let mut rng = Rng(99);
        let iq = noise(4_000_000, 0.01, &mut rng);
        let got = run(4, &iq, 16_384);
        // One second of noise: random hits are rare and never repeat a LAP.
        assert!(got.len() <= 3, "{} false access codes", got.len());
    }

    #[test]
    fn tracker_confirms_piconet_and_recovers_uap() {
        let mut t = ClassicTracker::new(4e6, Some(24));
        t.report_interval_s = 0.5;
        let mk = |i: u64, bits: Vec<u8>| RawClassic {
            lap: 0x5F2A1C,
            ac_errors: 0,
            bits,
            rssi_dbfs: -30.0,
            snr_db: Some(20.0),
            freq_offset_hz: 0.0,
            sample_index: i * 400_000,
        };
        // A header-only packet alone is not reported.
        let null = encode_packet(0x5F2A1C, 0x4E, 3, Header { lt_addr: 1, packet_type: 0, flow: true, arqn: false, seqn: false }, &Payload::None);
        assert!(t.observe(&mk(0, null[72..].to_vec())).is_empty());
        // Second sighting confirms the LAP; its CRC is the first UAP vote.
        let s = t.observe(&mk(1, dm1(0x5F2A1C, 0x4E, 5, 1)[72..].to_vec()));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].kind, "piconet");
        assert_eq!(s[0].details["lap"], "5F2A1C");
        assert_eq!(s[0].details["packet_type"], "DM1");
        assert!(s[0].details.get("uap").is_none());
        assert_eq!(s[0].details["bd_addr"], "??:??:??:5F:2A:1C");
        assert!(s[0].verified);
        // Second CRC with the same UAP settles it and is reported at once.
        let s = t.observe(&mk(2, dm1(0x5F2A1C, 0x4E, 40, 2)[72..].to_vec()));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].details["uap"], "4E");
        assert_eq!(s[0].details["bd_addr"], "??:??:4E:5F:2A:1C");
        assert_eq!(s[0].details["channel"], 24);
        // Inside the interval nothing more is said; after it, a summary.
        assert!(t.observe(&mk(2, null[72..].to_vec())).is_empty());
        let s = t.observe(&mk(8, null[72..].to_vec()));
        assert_eq!(s[0].details["packets"], 5);
        assert_eq!(t.confirmed_piconets(), 1);
    }

    #[test]
    fn inquiry_scan_and_response_end_to_end() {
        let fhs = Fhs {
            lap: 0x1F_2A3B,
            uap: 0x1F,
            nap: 0x6060,
            eir: true,
            sr: 1,
            class_of_device: 0x5A_020C,
            lt_addr: 0,
            clk27_2: 0x0ABC_DEF,
            page_scan_mode: 0,
        };
        let h = |t: u8| Header { lt_addr: 0, packet_type: t, flow: false, arqn: false, seqn: false };
        let fhs_bits = encode_packet(GIAC_LAP, DCI, 0x13, h(2), &Payload::Fhs(fhs.clone()));
        let mut eir = vec![0x09, 0x09];
        eir.extend(b"Mavic RC");
        eir.extend([0x02, 0x0A, 0x04]);
        let eir_bits = encode_packet(GIAC_LAP, DCI, 0x15, h(3), &Payload::Acl { llid: 2, data: eir });

        let mut rng = Rng(5);
        let mut iq = noise(2000, 1e-4, &mut rng);
        for _ in 0..3 {
            iq.extend(modulate(&id_packet(GIAC_LAP), 4, 0.32, 0.1));
            iq.extend(noise(2000, 1e-4, &mut rng));
        }
        let fhs_iq = modulate(&fhs_bits, 4, 0.32, 0.1);
        let fhs_len = fhs_iq.len();
        iq.extend(fhs_iq);
        // The EIR packet starts one slot (1250 µs) after the FHS started.
        iq.extend(noise(5000 - fhs_len, 1e-4, &mut rng));
        iq.extend(modulate(&eir_bits, 4, 0.32, 0.1));
        iq.extend(noise(3000, 1e-4, &mut rng));
        add_noise(&mut iq, 1e-4, &mut rng);

        let mut t = ClassicTracker::new(4e6, None);
        let mut kinds = Vec::new();
        let mut all = Vec::new();
        for r in run(4, &iq, 8192) {
            for s in t.observe(&r) {
                kinds.push(s.kind);
                all.push(s);
            }
        }
        assert_eq!(kinds, ["inquiry", "fhs", "eir"]);
        assert_eq!(all[0].details["access_code"], "general inquiry");
        assert_eq!(all[1].details["bd_addr"], "60:60:1F:1F:2A:3B");
        assert_eq!(all[1].details["vendor"], "DJI");
        assert_eq!(all[1].details["class_of_device"]["major"], "phone");
        assert_eq!(all[1].details["eir_follows"], true);
        assert_eq!(all[2].details["name"], "Mavic RC");
        assert_eq!(all[2].details["bd_addr"], "60:60:1F:1F:2A:3B");
        assert_eq!(all[2].details["tx_power_dbm"], 4);
    }
}
