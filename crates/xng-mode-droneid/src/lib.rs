//! Native DJI DroneID decoder.
//!
//! DroneID is DJI's own identification broadcast, separate from standard
//! Remote ID: an unencrypted telemetry record with the airframe serial,
//! the drone's position and velocity, and the pilot's and home point's
//! positions. OcuSync drones send it as a short LTE-like OFDM burst about
//! every 600 ms on a 2.4 or 5.8 GHz channel ([`DroneIdDecoder`]); older
//! Wi-Fi drones put the same record in a beacon element ([`wifi`]).
//!
//! Sources for every protocol fact are in `PROVENANCE.md`.

pub mod demod;
pub mod frame;
pub mod gold;
pub mod modulate;
pub mod ofdm;
pub mod scan;
pub mod turbo;
pub mod wifi;

use chrono::{DateTime, Utc};
use std::collections::HashMap;
use demod::{BurstDemod, BLOCK, HOP};
use frame::{deframe, parse_record, FrameError, Record, Transport};
use num_complex::Complex;
use ofdm::{HALF_BANDWIDTH_HZ, SAMPLE_RATE};
use serde_json::{json, Value};
use turbo::TurboDecoder;
use xng_dsp::{lowpass_taps, Fir, Nco, Resampler};
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

type C32 = Complex<f32>;

/// Rate the runtime's stats attribute to a DroneID channel.
pub const CHANNEL_RATE: f64 = SAMPLE_RATE;
/// One-sided bandwidth a DroneID channel needs inside a capture.
pub const CHANNEL_PASSBAND_HZ: f64 = HALF_BANDWIDTH_HZ;
/// Lowest usable capture rate: the burst occupies just over 9 MHz.
pub const MIN_SAMPLE_RATE: f64 = 10_000_000.0;
/// `protocol` of the drone messages this crate emits.
pub const PROTOCOL: &str = "dji_droneid";

/// Center frequencies DroneID bursts are sent on, Hz. The drone picks one
/// and can move; it is often in the band the video link is *not* using.
pub const CHANNELS_HZ: [u64; 13] = [
    2_399_500_000,
    2_414_500_000,
    2_429_500_000,
    2_444_500_000,
    2_459_500_000,
    2_474_500_000,
    5_741_500_000,
    5_756_500_000,
    5_771_500_000,
    5_786_500_000,
    5_801_500_000,
    5_816_500_000,
    5_831_500_000,
];

/// One received OcuSync DroneID burst.
#[derive(Debug, Clone)]
pub struct Burst {
    /// The record, when the burst decoded and both checks passed.
    pub record: Option<Record>,
    /// Frame bytes (length, record, CRC-16) when decoded, else the raw
    /// transport block when only the turbo code's CRC passed.
    pub frame: Vec<u8>,
    /// Turbo decode converged (CRC-24A good).
    pub block_ok: bool,
    /// Why a converged block gave no record.
    pub frame_error: Option<FrameError>,
    /// Channel bit errors the turbo code corrected (of 7200).
    pub corrected_bits: u32,
    pub snr_db: f32,
    pub rssi_dbfs: f32,
    /// Carrier offset from the channel center, Hz.
    pub cfo_hz: f32,
    /// Position of the burst in the decoder's 15.36 MS/s stream.
    pub sample_index: u64,
}

impl Burst {
    /// Whether the burst produced a checked record.
    pub fn decoded(&self) -> bool {
        self.record.is_some()
    }
}

/// Brings a capture channel to 15.36 MS/s at baseband.
enum FrontEnd {
    Native,
    Convert {
        nco: Option<Nco>,
        fir: Option<Fir>,
        resampler: Option<Resampler>,
        scratch: Vec<C32>,
        mixed: Vec<C32>,
    },
}

/// Streaming DroneID decoder for one channel of a capture.
pub struct DroneIdDecoder {
    front: FrontEnd,
    demod: BurstDemod,
    turbo: TurboDecoder,
    /// Samples at 15.36 MS/s not yet fully searched.
    buf: Vec<C32>,
    /// Stream index of `buf[0]`.
    buf_start: u64,
    /// Stream index of the last burst reported, to drop repeats.
    last_burst: Option<u64>,
    level: f32,
    bursts_seen: u64,
    bursts_decoded: u64,
}

impl DroneIdDecoder {
    /// `sample_rate` is the capture rate and `offset_hz` the DroneID
    /// channel center relative to the capture center.
    pub fn new(sample_rate: f64, offset_hz: f64) -> Result<Self, String> {
        if sample_rate < MIN_SAMPLE_RATE {
            return Err(format!(
                "DJI DroneID needs at least {} MS/s (the burst is 9 MHz wide); got {:.3} MS/s",
                MIN_SAMPLE_RATE / 1e6,
                sample_rate / 1e6
            ));
        }
        if offset_hz.abs() + HALF_BANDWIDTH_HZ > sample_rate / 2.0 {
            return Err(format!(
                "DJI DroneID channel at {:+.3} MHz does not fit a {:.3} MS/s capture",
                offset_hz / 1e6,
                sample_rate / 1e6
            ));
        }
        let native_rate = (sample_rate - SAMPLE_RATE).abs() < 1.0;
        let front = if native_rate && offset_hz.abs() < 1.0 {
            FrontEnd::Native
        } else {
            let nco = (offset_hz.abs() >= 1.0).then(|| Nco::new(offset_hz, sample_rate));
            // Above the native rate, keep the neighbours out before the
            // interpolator folds them in.
            let fir = (sample_rate > SAMPLE_RATE * 1.02).then(|| {
                let cutoff = 0.5 * (HALF_BANDWIDTH_HZ + SAMPLE_RATE / 2.0) / sample_rate;
                let transition = (SAMPLE_RATE / 2.0 - HALF_BANDWIDTH_HZ) / sample_rate;
                let taps = ((3.3 / transition).ceil() as usize | 1).clamp(31, 255);
                Fir::new(lowpass_taps(cutoff, taps))
            });
            let resampler = (!native_rate).then(|| Resampler::new(sample_rate, SAMPLE_RATE));
            FrontEnd::Convert {
                nco,
                fir,
                resampler,
                scratch: Vec::new(),
                mixed: Vec::new(),
            }
        };
        Ok(Self {
            front,
            demod: BurstDemod::new(),
            turbo: TurboDecoder::new(),
            buf: Vec::with_capacity(BLOCK + 2 * HOP),
            buf_start: 0,
            last_burst: None,
            level: 0.0,
            bursts_seen: 0,
            bursts_decoded: 0,
        })
    }

    /// Smoothed channel power in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }

    /// Bursts found and bursts decoded since the decoder was made.
    pub fn counts(&self) -> (u64, u64) {
        (self.bursts_seen, self.bursts_decoded)
    }

    /// Feed capture samples; returns the bursts completed by them.
    pub fn process(&mut self, iq: &[C32]) -> Vec<Burst> {
        match &mut self.front {
            FrontEnd::Native => self.buf.extend_from_slice(iq),
            FrontEnd::Convert {
                nco,
                fir,
                resampler,
                scratch,
                mixed,
            } => {
                mixed.clear();
                mixed.extend_from_slice(iq);
                if let Some(nco) = nco {
                    nco.mix(mixed);
                }
                if let Some(fir) = fir {
                    scratch.clear();
                    fir.process(mixed, scratch);
                    std::mem::swap(mixed, scratch);
                }
                match resampler {
                    Some(r) => r.process(mixed, &mut self.buf),
                    None => self.buf.extend_from_slice(mixed),
                }
            }
        }
        self.drain(false)
    }

    /// Search what is still buffered at the end of a recording.
    pub fn flush(&mut self) -> Vec<Burst> {
        self.drain(true)
    }

    fn drain(&mut self, flush: bool) -> Vec<Burst> {
        let mut out = Vec::new();
        if flush && !self.buf.is_empty() {
            // Pad so a burst at the very end is still inside a block.
            let padded = self.buf.len().div_ceil(HOP) * HOP + BLOCK;
            self.buf.resize(padded, C32::new(0.0, 0.0));
        }
        let mut pos = 0;
        while self.buf.len() - pos >= BLOCK {
            let block = &self.buf[pos..pos + BLOCK];
            let power = block[demod::PRE..demod::PRE + HOP]
                .iter()
                .map(|v| v.norm_sqr())
                .sum::<f32>()
                / HOP as f32;
            self.level = if self.level == 0.0 {
                power
            } else {
                0.9 * self.level + 0.1 * power
            };
            for soft in self.demod.search(block) {
                let index = self.buf_start + (pos + soft.zc_index) as u64;
                // Re-centering can move a hit into the next block's range.
                if self
                    .last_burst
                    .is_some_and(|l| index.abs_diff(l) < ofdm::SYMBOL_LEN as u64)
                {
                    continue;
                }
                self.last_burst = Some(index);
                let mut decoded = self.turbo.decode(&soft.llr);
                if !decoded.crc_ok && !soft.alt_last.is_empty() {
                    let mut llr = soft.llr.clone();
                    let at = llr.len() - soft.alt_last.len();
                    llr[at..].copy_from_slice(&soft.alt_last);
                    let second = self.turbo.decode(&llr);
                    if second.crc_ok {
                        decoded = second;
                    }
                }
                // Without a converged block, only a strong, coherent pair
                // of sync symbols counts as a sighting.
                if !decoded.crc_ok && (soft.coherence < 0.6 || soft.metric < 0.1) {
                    continue;
                }
                self.bursts_seen += 1;
                let mut burst = Burst {
                    record: None,
                    frame: Vec::new(),
                    block_ok: decoded.crc_ok,
                    frame_error: None,
                    corrected_bits: decoded.channel_errors,
                    snr_db: soft.snr_db,
                    rssi_dbfs: 10.0 * soft.power.max(1e-12).log10(),
                    cfo_hz: soft.cfo_hz,
                    sample_index: index,
                };
                if decoded.crc_ok {
                    let block = &decoded.bytes[..turbo::BLOCK_BYTES - 3];
                    match deframe(block) {
                        Ok(framed) => {
                            burst.frame = framed.to_vec();
                            burst.record = parse_record(&framed[1..framed.len() - 2]);
                            self.bursts_decoded += 1;
                        }
                        Err(e) => {
                            burst.frame = block.to_vec();
                            burst.frame_error = Some(e);
                        }
                    }
                }
                out.push(burst);
            }
            pos += HOP;
        }
        self.buf.drain(..pos);
        self.buf_start += pos as u64;
        out
    }
}

fn message(
    kind: &str,
    details: Value,
    crc_ok: bool,
    raw: Option<Vec<u8>>,
    frequency_hz: u64,
    signal: SignalQuality,
    fec_corrected: Option<u32>,
    source: Provenance,
) -> Message {
    Message {
        mode: Mode::DjiDroneid,
        timestamp: Utc::now(),
        frequency_hz,
        signal,
        decode: DecodeQuality {
            crc_ok,
            fec_corrected,
            errors: None,
        },
        body: MessageBody::Drone {
            protocol: PROTOCOL.to_string(),
            kind: kind.to_string(),
            details,
        },
        raw,
        source,
    }
}

/// Convert an OcuSync burst to the normalized message. A burst that was
/// seen but not decoded becomes a position-less sighting on its channel.
pub fn to_message(b: &Burst, frequency_hz: u64, source: Provenance) -> Message {
    let signal = SignalQuality {
        rssi_db: Some(b.rssi_dbfs),
        snr_db: Some(b.snr_db),
        freq_skew_hz: Some(b.cfo_hz),
        ..Default::default()
    };
    let raw = (!b.frame.is_empty()).then(|| b.frame.clone());
    match &b.record {
        Some(r) => message(
            r.kind(),
            r.to_json(Transport::OcuSync),
            true,
            raw,
            frequency_hz,
            signal,
            Some(b.corrected_bits),
            source,
        ),
        None => {
            let reason = match (&b.frame_error, b.block_ok) {
                (Some(e), _) => e.to_string(),
                (None, true) => "unrecognized record".to_string(),
                (None, false) => "burst did not decode (weak, interfered or encrypted)".to_string(),
            };
            let details = json!({
                "id": format!("undecoded-{:.1}MHz", frequency_hz as f64 / 1e6),
                "transport": Transport::OcuSync.as_str(),
                "description": "DJI DroneID burst, not decoded",
                "reason": reason,
            });
            // Marked good so the sighting still shows as a (list-only)
            // drone: the sync symbols identify the signal on their own.
            message(
                "burst",
                details,
                true,
                raw,
                frequency_hz,
                signal,
                None,
                source,
            )
        }
    }
}

/// Convert a DroneID record found in a Wi-Fi beacon to the normalized
/// message. `frequency_hz` is the Wi-Fi channel center, 0 if unknown.
pub fn wifi_to_message(
    w: &wifi::WifiDroneId,
    timestamp: DateTime<Utc>,
    frequency_hz: u64,
    rssi_db: Option<f32>,
    source: Provenance,
) -> Message {
    let mut details = w.record.to_json(Transport::Wifi);
    let sender = w.sender_string();
    if let Some(o) = details.as_object_mut() {
        if o.get("id").and_then(Value::as_str) == Some("unknown") {
            o.insert("id".into(), json!(sender));
        }
        o.insert("sender".into(), json!(sender));
    }
    let signal = SignalQuality { rssi_db, ..Default::default() };
    let mut m = message(w.record.kind(), details, true, None, frequency_hz, signal, None, source);
    m.timestamp = timestamp;
    m
}

/// Counters of a [`WifiDroneIdDecoder`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WifiStats {
    /// DroneID elements found in beacons.
    pub elements: u64,
    /// Elements dropped as repeats of the one before from the same sender.
    pub repeats: u64,
    /// Messages produced.
    pub messages: u64,
}

/// DroneID from 802.11 frames: finds the DroneID element in beacons and
/// probe responses and turns each new record into a message. A drone
/// repeats a record in many beacons before its sequence number moves, so
/// repeats from the same transmitter are dropped unless asked for.
pub struct WifiDroneIdDecoder {
    last: HashMap<[u8; 6], Record>,
    report_repeats: bool,
    stats: WifiStats,
}

impl Default for WifiDroneIdDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl WifiDroneIdDecoder {
    pub fn new() -> Self {
        Self { last: HashMap::new(), report_repeats: false, stats: WifiStats::default() }
    }

    /// Report every element, including unchanged repeats.
    pub fn set_report_repeats(&mut self, on: bool) {
        self.report_repeats = on;
    }

    pub fn stats(&self) -> WifiStats {
        self.stats
    }

    /// Transmitters heard so far.
    pub fn drones(&self) -> usize {
        self.last.len()
    }

    /// Handle one 802.11 frame (from Frame Control, FCS removed).
    /// `frequency_hz` is the channel center when the source knows it.
    pub fn handle_frame(
        &mut self,
        frame: &[u8],
        timestamp: DateTime<Utc>,
        frequency_hz: Option<u64>,
        rssi_dbm: Option<f32>,
        source: &Provenance,
    ) -> Vec<Message> {
        let mut out = Vec::new();
        for found in wifi::parse_frame(frame) {
            self.stats.elements += 1;
            if self.last.get(&found.sender) == Some(&found.record) {
                self.stats.repeats += 1;
                if !self.report_repeats {
                    continue;
                }
            }
            // Keep the table bounded against address-randomizing senders.
            if self.last.len() >= 4096 && !self.last.contains_key(&found.sender) {
                self.last.clear();
            }
            self.last.insert(found.sender, found.record.clone());
            self.stats.messages += 1;
            out.push(wifi_to_message(&found, timestamp, frequency_hz.unwrap_or(0), rssi_dbm, source.clone()));
        }
        out
    }
}
