//! Aero R/T-channel burst decoding (C-band feeder side; ported from
//! JAERO `burstmskdemodulator.cpp` + `aerol.h` RTChannelDeleaveFECScram).
//!
//! Burst layout: unmodulated carrier section → alternating 1010 section →
//! data starting with the UW (within ~250 bits).
//! After the UW: one 64×5 interleaver section (→ 20 decoded bytes), then
//! 64×3 sections (→ 12 bytes each). The first section holds either one
//! 19-byte R-channel SU or a 6-byte T-burst header + the first 12-byte
//! P-style SU; T bursts continue with more SUs.

use crate::demod::MskDemod;
use crate::frame::{aero_viterbi, UW};
use crate::su;
use num_complex::Complex;
use xng_dsp::checksum::HDLC_FCS;
use xng_dsp::scramble::Lfsr15;
use xng_dsp::viterbi::Viterbi;
use xng_dsp::{lowpass_taps, Fir};

/// Lowpass ahead of the burst-start and CFO measurement.
const CFO_LPF_HZ: f64 = 1_500.0;
const CFO_LPF_TAPS: usize = 101;

const UW_TOLERANCE: u32 = 4;
/// UW must appear within this many bits of burst start.
const UW_SEARCH_BITS: usize = 300;
const SECTION1_CODED: usize = 64 * 5; // 320 coded → 20 bytes
const GROUP_CODED: usize = 64 * 3; // 192 coded → 12 bytes

/// Deinterleave one 64×cols section (same row order as the P channel).
fn deinterleave(soft: &[f32], cols: usize, out: &mut Vec<f32>) {
    for j in 0..cols {
        for i in 0..64 {
            out.push(soft[((27 * i) % 64) * cols + j]);
        }
    }
}

/// Interleave one section (transmit side, used by loopback tests).
pub fn interleave(bits: &[u8], cols: usize, out: &mut Vec<u8>) {
    let mut block = vec![0u8; 64 * cols];
    for (k, &b) in bits.iter().enumerate() {
        block[((27 * (k % 64)) % 64) * cols + k / 64] = b;
    }
    out.extend_from_slice(&block);
}

/// One decoded R or T burst.
pub struct BurstResult {
    /// Completed user-data units (T bursts feed the P-style reassembler,
    /// R bursts the R-channel reassembler).
    pub users: Vec<su::AeroUserData>,
    /// Named control/signalling SUs decoded from this burst (R-channel
    /// access-request / call-progress / telephony-ack / RQA / ACK etc.,
    /// or T-burst P-style control SUs) — see [`su::parse_r_su`] /
    /// [`su::parse_p_su`].
    pub su_events: Vec<serde_json::Value>,
    pub is_t: bool,
    /// Coded-bit errors the Viterbi FEC corrected on this burst (AERO-6):
    /// re-encode the decoded bits and count disagreements with the received
    /// hard decisions. Genuine, never fabricated.
    pub fec_corrected: u32,
}

/// Packet layer shared by both burst rates.
pub struct BurstPacketizer {
    viterbi: Viterbi,
    t_reasm: su::Reassembler,
    r_reasm: su::RIsuReassembler,
}

impl BurstPacketizer {
    pub fn new() -> Self {
        Self {
            viterbi: aero_viterbi(),
            t_reasm: su::Reassembler::new(),
            r_reasm: su::RIsuReassembler::new(),
        }
    }

    /// Process one demodulated burst bit stream (soft, hard).
    pub fn process(&mut self, bits: &[(f32, u8)]) -> Option<BurstResult> {
        // UW hunt in both polarities: the demod itself has no polarity
        // ambiguity, but a C-band LNB's high-side LO (5 150 MHz minus the
        // 3.6 GHz downlink) inverts the spectrum, so off-air bursts arrive
        // with every bit inverted (JAERO's real 1200 bps burst samples).
        let mut shift: u32 = 0;
        let mut found = None;
        for (i, &(_, hard)) in bits.iter().enumerate().take(UW_SEARCH_BITS + 32) {
            shift = (shift << 1) | hard as u32;
            if i >= 31 {
                if (shift ^ UW).count_ones() <= UW_TOLERANCE {
                    found = Some((i + 1, false));
                    break;
                }
                if (!shift ^ UW).count_ones() <= UW_TOLERANCE {
                    found = Some((i + 1, true));
                    break;
                }
            }
        }
        let (start, inverted) = found?;
        let coded: Vec<f32> =
            bits[start..].iter().map(|&(s, _)| if inverted { -s } else { s }).collect();
        if coded.len() < SECTION1_CODED {
            return None;
        }

        // Deinterleave: one 5-col section, then as many 3-col groups as fit.
        let mut deleaved = Vec::with_capacity(coded.len());
        deinterleave(&coded[..SECTION1_CODED], 5, &mut deleaved);
        let mut off = SECTION1_CODED;
        while off + GROUP_CODED <= coded.len() {
            deinterleave(&coded[off..off + GROUP_CODED], 3, &mut deleaved);
            off += GROUP_CODED;
        }

        let mut decoded = self.viterbi.decode(&deleaved);
        // Genuine FEC-correction count (AERO-6): re-encode the decoded bits
        // and count coded-bit disagreements with the received hard decisions.
        let reencoded = self.viterbi.encode(&decoded);
        let fec_corrected = reencoded
            .iter()
            .zip(&deleaved)
            .filter(|(&re, &rx)| re != (rx >= 0.0) as u8)
            .count() as u32;
        Lfsr15::new().apply(&mut decoded);
        let bytes: Vec<u8> = decoded
            .chunks_exact(8)
            .map(|c| c.iter().enumerate().fold(0u8, |b, (i, &v)| b | (v << i)))
            .collect();

        // T burst: 6-byte header (AES 3 + GES 1 + CRC 2)?
        if bytes.len() >= 6 && HDLC_FCS.checksum(&bytes[..4]) == u16::from_le_bytes([bytes[4], bytes[5]]) {
            let mut users = Vec::new();
            let mut su_events = Vec::new();
            let mut p = 6;
            while p + su::SU_LEN <= bytes.len() {
                let su_bytes = &bytes[p..p + su::SU_LEN];
                if !su::su_crc_ok(su_bytes) {
                    break;
                }
                if let Some(a) = su::parse_p_su(su_bytes) {
                    su_events.push(a);
                }
                if let Some(u) = self.t_reasm.push(su_bytes) {
                    users.push(u);
                }
                p += su::SU_LEN;
            }
            return Some(BurstResult { users, su_events, is_t: true, fec_corrected });
        }

        // R burst: one 19-byte SU.
        if bytes.len() >= su::R_SU_LEN {
            let su_bytes = &bytes[..su::R_SU_LEN];
            if su::r_su_crc_ok(su_bytes) {
                let mut su_events = Vec::new();
                if let Some(a) = su::parse_r_su(su_bytes) {
                    su_events.push(a);
                }
                let users = self.r_reasm.push(su_bytes).into_iter().collect();
                return Some(BurstResult { users, su_events, is_t: false, fec_corrected });
            }
        }
        None
    }
}

impl Default for BurstPacketizer {
    fn default() -> Self {
        Self::new()
    }
}

/// Noise-floor training length at the channel rate (about 21 ms at 24 kHz),
/// in blocks of [`GATE_BLOCK`] samples.
const GATE_WARMUP: usize = 512;
const GATE_BLOCK: usize = 64;
/// Power smoothing (one pole, ~8 ms at 24 kHz): long enough that noise
/// alone never reaches the trigger, short next to the ~100 ms preamble.
const GATE_ALPHA: f32 = 0.005;
/// Trigger: smoothed power 4 dB over the noise floor. Off-air C-band bursts
/// are often only a few dB over the floor in the 5 kHz channel.
const GATE_ON: f32 = 2.5;
/// Samples kept from before the trigger, so the burst's leading carrier is
/// not lost to the smoothing delay.
const GATE_PREROLL: usize = 1_024;

/// Burst gate: collects samples while energy is present, then hands the
/// whole burst to a fresh demod pass (CFO measured from the carrier
/// section, timing locked on the alternating section).
pub struct BurstGate {
    noise: f32,
    /// Samples seen so far; the first [`GATE_WARMUP`] only train the noise
    /// floor (a fixed starting guess either fires on the first noise sample
    /// or misses weak bursts, depending on the input scaling).
    seen: usize,
    block_sum: f32,
    power_ma: f32,
    /// Slow average of the in-burst power; the burst ends when the power
    /// falls back to within a quarter of the way from the floor to it.
    burst_power: f32,
    active: Option<Vec<Complex<f32>>>,
    history: std::collections::VecDeque<Complex<f32>>,
    quiet: u32,
    max_samples: usize,
}

impl BurstGate {
    pub fn new(max_samples: usize) -> Self {
        Self {
            noise: 0.0,
            seen: 0,
            block_sum: 0.0,
            power_ma: 0.0,
            burst_power: 0.0,
            active: None,
            history: std::collections::VecDeque::with_capacity(GATE_PREROLL + 1),
            quiet: 0,
            max_samples,
        }
    }

    /// Push samples; returns completed bursts.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<Vec<Complex<f32>>> {
        let mut out = Vec::new();
        for &x in input {
            let p = x.norm_sqr();
            if self.seen < GATE_WARMUP {
                // Noise floor = quietest 64-sample block of the warm-up, so a
                // burst that starts inside it does not raise the floor.
                self.seen += 1;
                self.block_sum += p;
                if self.seen.is_multiple_of(GATE_BLOCK) {
                    let mean = self.block_sum / GATE_BLOCK as f32;
                    self.block_sum = 0.0;
                    if self.seen == GATE_BLOCK || mean < self.noise {
                        self.noise = mean;
                    }
                }
                self.power_ma = self.noise;
                self.history.push_back(x);
                if self.history.len() > GATE_PREROLL {
                    self.history.pop_front();
                }
                continue;
            }
            self.power_ma += GATE_ALPHA * (p - self.power_ma);
            match &mut self.active {
                None => {
                    self.history.push_back(x);
                    if self.history.len() > GATE_PREROLL {
                        self.history.pop_front();
                    }
                    self.noise += 2e-4 * (self.power_ma - self.noise);
                    if self.power_ma > self.noise * GATE_ON {
                        let mut buf = Vec::with_capacity(16_384);
                        buf.extend(self.history.drain(..));
                        self.active = Some(buf);
                        self.burst_power = self.power_ma;
                        self.quiet = 0;
                    }
                }
                Some(buf) => {
                    buf.push(x);
                    self.burst_power += 0.002 * (self.power_ma - self.burst_power).max(0.0);
                    let end = self.noise + 0.25 * (self.burst_power - self.noise);
                    if self.power_ma < end {
                        self.quiet += 1;
                    } else {
                        self.quiet = 0;
                    }
                    if self.quiet > 256 || buf.len() > self.max_samples {
                        out.push(self.active.take().unwrap());
                    }
                }
            }
        }
        out
    }
}

/// Locate the burst start by power and estimate + remove the CFO from the
/// leading carrier section, returning the mixed-down (and tail-padded) IQ
/// ready for a per-bit demod. Shared by the discriminator and coherent
/// burst entry points.
fn cfo_remove(samples: &[Complex<f32>], channel_rate: f64, bit_rate: f64) -> Option<Vec<Complex<f32>>> {
    let spb = channel_rate / bit_rate;
    let window = (30.0 * spb) as usize;
    if samples.len() < window + 16 {
        return None;
    }

    // Measure on a lowpassed copy (±1.5 kHz, zero delay): anything else in
    // the 5 kHz channel (a neighbouring carrier, or the mirror image when
    // the input is real audio from an SSB receiver) otherwise pulls the
    // carrier estimate off and leaves every bit with a frequency bias.
    let taps = lowpass_taps(CFO_LPF_HZ / channel_rate, CFO_LPF_TAPS);
    let mut lpf = Fir::new(taps);
    let mut padded = samples.to_vec();
    padded.extend(std::iter::repeat_n(Complex::new(0.0, 0.0), CFO_LPF_TAPS / 2));
    let mut filtered = Vec::with_capacity(padded.len());
    lpf.process(&padded, &mut filtered);
    let filtered = &filtered[CFO_LPF_TAPS / 2..];

    // The gate may include leading noise (cold-start): locate the actual
    // signal by power — first point reaching half the burst's smoothed
    // peak — and measure the CFO on the carrier section right after it.
    let mut ma = 0.0f32;
    let mut smoothed = Vec::with_capacity(samples.len());
    for x in filtered {
        ma += 0.1 * (x.norm_sqr() - ma);
        smoothed.push(ma);
    }
    let peak = smoothed.iter().cloned().fold(0.0f32, f32::max);
    let start = smoothed.iter().position(|&p| p > 0.5 * peak).unwrap_or(0);
    let skip = (start + (2.0 * spb) as usize).min(samples.len().saturating_sub(window));

    let mut sum = Complex::new(0.0f32, 0.0);
    for w in filtered[skip..skip + window].windows(2) {
        sum += w[1] * w[0].conj();
    }
    let cfo = sum.arg(); // radians per sample

    // Mix down by the CFO and demod from just before the signal start;
    // pad the tail so the demod's filter flushes the final bits through.
    let from = start.saturating_sub((2.0 * spb) as usize);
    let mut shifted: Vec<Complex<f32>> = Vec::with_capacity(samples.len() - from + 256);
    let mut phase = 0.0f32;
    for &x in &samples[from..] {
        shifted.push(x * Complex::from_polar(1.0, -phase));
        phase += cfo;
    }
    shifted.extend(std::iter::repeat(Complex::new(0.0, 0.0)).take(256));
    Some(shifted)
}

/// Demodulate one collected burst at a fixed bit rate: estimate the CFO
/// from the leading carrier section, then run the discriminator demod.
pub fn demod_burst(samples: &[Complex<f32>], channel_rate: f64, bit_rate: f64) -> Vec<(f32, u8)> {
    let Some(shifted) = cfo_remove(samples, channel_rate, bit_rate) else {
        return Vec::new();
    };
    let mut demod = MskDemod::new(channel_rate, bit_rate);
    let mut bits = Vec::new();
    demod.process(&shifted, &mut bits);
    bits
}

/// Demodulate one collected burst with the coherent (decision-directed /
/// Costas) detector (AERO-6): same CFO-removal front end as [`demod_burst`],
/// but the carrier-coherent per-bit correlator instead of the frequency
/// discriminator — it recovers the burst at a ~1 dB lower SNR (verified by
/// `tests/coherent_ber.rs`).
pub fn demod_burst_coherent(
    samples: &[Complex<f32>],
    channel_rate: f64,
    bit_rate: f64,
) -> Vec<(f32, u8)> {
    let Some(shifted) = cfo_remove(samples, channel_rate, bit_rate) else {
        return Vec::new();
    };
    let mut demod = crate::coherent::CoherentMskDemod::new(channel_rate, bit_rate);
    let mut bits = Vec::new();
    demod.process(&shifted, &mut bits);
    bits
}
