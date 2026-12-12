//! Native Bluetooth receiver for xng: BLE advertising and Bluetooth
//! Classic (BR/EDR) baseband, from IQ or from capture files.
//!
//! ```text
//! capture IQ → [Ddc] (mix + decimate to 2 or 4 MS/s, one 1 MHz channel)
//!            → [gfsk::Front] (channel filter, one-symbol differential detector)
//!            ├→ [ble::demod::BleDemod]   preamble + access address search,
//!            │     de-whitening, CRC-24  → [ble::AdvReport] → JSON details
//!            └→ [classic::demod::ClassicDemod]  access-code (LAP) search,
//!                  header FEC/HEC, UAP recovery, FHS → [classic::Sighting]
//! pcap / pcapng (link types 251, 256, 272) → [pcap] → [ble::AdvReport]
//! ```
//!
//! [`ble::AdvReport`] is the interface other crates build on: the Remote ID
//! decoder reads ASTM F3411 service data out of it and the long-range
//! receiver produces the same struct for Coded PHY and extended
//! advertising. See PROVENANCE.md for sourcing and `docs/notes/BLUETOOTH.md`
//! for the protocol notes and the reference-decoder comparison.

pub mod ble;
pub mod classic;
pub mod gfsk;
pub mod pcap;

use ble::demod::BleDemod;
use ble::{AdvReport, Phy};
use chrono::Utc;
use num_complex::Complex;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// Lowest channel rate the receivers run at: two samples per symbol.
pub const CHANNEL_RATE: f64 = 2_000_000.0;
/// Preferred channel rate (four samples per symbol), used whenever the
/// capture is at least this fast.
pub const CHANNEL_RATE_HI: f64 = 4_000_000.0;
/// One-sided DDC passband of one Bluetooth channel.
pub const CHANNEL_PASSBAND_HZ: f64 = 650_000.0;

/// Channel rate used for a capture at `input_rate`.
pub fn channel_rate_for(input_rate: f64) -> Result<f64, String> {
    if input_rate + 1e-6 >= CHANNEL_RATE_HI {
        Ok(CHANNEL_RATE_HI)
    } else if input_rate + 1e-6 >= CHANNEL_RATE {
        Ok(CHANNEL_RATE)
    } else {
        Err(format!(
            "Bluetooth needs a capture rate of at least {} MS/s (got {} MS/s)",
            CHANNEL_RATE / 1e6,
            input_rate / 1e6
        ))
    }
}

/// Mixes one channel out of the capture at 2 or 4 MS/s.
struct ChannelTuner {
    ddc: Option<Ddc>,
    buf: Vec<Complex<f32>>,
    rate: f64,
}

impl ChannelTuner {
    fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        let rate = channel_rate_for(input_rate)?;
        let ddc = if (input_rate - rate).abs() < 1e-6 && freq_offset_hz.abs() < 1e-6 {
            None
        } else {
            Some(Ddc::new(input_rate, rate, freq_offset_hz, CHANNEL_PASSBAND_HZ)?)
        };
        Ok(Self { ddc, buf: Vec::new(), rate })
    }

    fn sps(&self) -> usize {
        (self.rate / gfsk::SYMBOL_RATE).round() as usize
    }

    fn tune<'a>(&'a mut self, input: &'a [Complex<f32>]) -> &'a [Complex<f32>] {
        match &mut self.ddc {
            Some(ddc) => {
                self.buf.clear();
                ddc.process(input, &mut self.buf);
                &self.buf
            }
            None => input,
        }
    }
}

/// One decoded BLE advertising packet with its radio measurements.
#[derive(Debug, Clone, PartialEq)]
pub struct BleFrame {
    pub report: AdvReport,
    /// Packet power over the noise floor, dB.
    pub snr_db: Option<f32>,
    /// Carrier offset from the channel centre, Hz.
    pub freq_offset_hz: f32,
    /// Bits recovered by CRC-guided repair (0 = clean).
    pub repaired_bits: u8,
    /// Channel-rate sample index of the end of the access address.
    pub sample_index: u64,
}

/// BLE receiver for one advertising channel: capture IQ in, verified
/// advertising packets out.
pub struct BleChannelDecoder {
    tuner: ChannelTuner,
    demod: BleDemod,
    channel: u8,
    /// Packets whose access address matched, CRC good or bad.
    pub frames_seen: u64,
    /// Channel-rate sample index of the last drone sighting per address.
    drone_seen: std::collections::HashMap<[u8; 6], u64>,
}

impl BleChannelDecoder {
    /// * `input_rate` — capture rate, at least 2 MS/s.
    /// * `freq_offset_hz` — channel centre relative to the capture centre.
    /// * `channel_freq_hz` — the channel's own carrier; it must be one of
    ///   the 40 BLE channels because the channel index seeds the whitener.
    pub fn new(input_rate: f64, freq_offset_hz: f64, channel_freq_hz: u64) -> Result<Self, String> {
        let channel = ble::channel_for_freq(channel_freq_hz).ok_or_else(|| {
            format!(
                "{:.3} MHz is not a BLE channel: the advertising channels are 2402, 2426 and 2480 MHz",
                channel_freq_hz as f64 / 1e6
            )
        })?;
        Self::for_channel(input_rate, freq_offset_hz, channel)
    }

    /// As [`Self::new`], naming the link-layer channel index directly.
    pub fn for_channel(input_rate: f64, freq_offset_hz: f64, channel: u8) -> Result<Self, String> {
        if channel > 39 {
            return Err(format!("BLE channel index {channel} is out of range (0-39)"));
        }
        let tuner = ChannelTuner::new(input_rate, freq_offset_hz)?;
        let demod = BleDemod::new(tuner.sps(), channel);
        Ok(Self { tuner, demod, channel, frames_seen: 0, drone_seen: Default::default() })
    }

    pub fn channel(&self) -> u8 {
        self.channel
    }

    pub fn channel_rate(&self) -> f64 {
        self.tuner.rate
    }

    pub fn level_dbfs(&self) -> f32 {
        self.demod.level_dbfs()
    }

    pub fn noise_dbfs(&self) -> Option<f32> {
        self.demod.noise_dbfs()
    }

    /// Enable or disable CRC-guided repair of one or two weak bits.
    pub fn set_repair(&mut self, on: bool) {
        self.demod.repair = on;
    }

    /// A drone sighting for `f`, when it advertises a drone maker's device
    /// name (see [`ble_drone_sighting`]) and this address was not reported
    /// on this channel in the last [`DRONE_REPORT_S`] seconds.
    pub fn drone_sighting(
        &mut self,
        f: &BleFrame,
        frequency_hz: u64,
        noise_dbfs: Option<f32>,
        source: Provenance,
    ) -> Option<Message> {
        let addr = f.report.adv_addr?;
        let msg = ble_drone_sighting(&f.report, frequency_hz, frame_signal(f, noise_dbfs), source)?;
        let hold = (DRONE_REPORT_S * self.tuner.rate) as u64;
        if let Some(&last) = self.drone_seen.get(&addr) {
            if f.sample_index >= last && f.sample_index - last < hold {
                return None;
            }
        }
        if self.drone_seen.len() > 1024 {
            self.drone_seen.clear();
        }
        self.drone_seen.insert(addr, f.sample_index);
        Some(msg)
    }

    /// Feed capture IQ; returns the packets whose CRC verified.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<BleFrame> {
        let iq = self.tuner.tune(input);
        let raw = self.demod.process(iq);
        self.collect(raw)
    }

    /// Decode what is pending at the end of a recording.
    pub fn flush(&mut self) -> Vec<BleFrame> {
        let raw = self.demod.flush();
        self.collect(raw)
    }

    fn collect(&mut self, raw: Vec<ble::demod::RawPacket>) -> Vec<BleFrame> {
        self.frames_seen += raw.len() as u64;
        raw.into_iter()
            .filter(|p| p.crc_ok)
            .filter_map(|p| {
                let report = AdvReport::from_pdu(&p.pdu, self.channel, Phy::Le1M, true, Some(p.rssi_dbfs))?;
                Some(BleFrame {
                    report,
                    snr_db: p.snr_db,
                    freq_offset_hz: p.freq_offset_hz,
                    repaired_bits: p.repaired_bits,
                    sample_index: p.sample_index,
                })
            })
            .collect()
    }
}

/// Normalized message for a BLE advertising report.
pub fn ble_report_to_message(
    report: &AdvReport,
    frequency_hz: u64,
    signal: SignalQuality,
    fec_corrected: Option<u32>,
    source: Provenance,
) -> Message {
    Message {
        mode: Mode::Ble,
        timestamp: Utc::now(),
        frequency_hz,
        signal,
        decode: DecodeQuality { crc_ok: report.crc_ok, fec_corrected, errors: None },
        body: MessageBody::Bluetooth {
            kind: report.pdu_type.as_str().to_string(),
            details: ble::ad::describe(report),
        },
        raw: Some(report.pdu.clone()),
        source,
    }
}

/// `protocol` of the drone sightings made from Bluetooth device names.
pub const PROTOCOL_BLE_DRONE: &str = "ble_drone";
/// Seconds between repeated sightings of one address on one channel.
pub const DRONE_REPORT_S: f64 = 5.0;

/// A drone sighting for an advertising report whose device name is one a
/// drone maker uses (`Mambo_675393`): the drone model in
/// `xng_types::drone_maker`. Small drones flown over a Bluetooth LE
/// connection carry no Remote ID and their radio signal is ordinary
/// Bluetooth, so the advertised name is what tells them from a headset. A
/// name can be set by anyone: this is a sighting with a confidence, not
/// proof. `None` for every other report.
pub fn ble_drone_sighting(
    report: &AdvReport,
    frequency_hz: u64,
    signal: SignalQuality,
    source: Provenance,
) -> Option<Message> {
    if !report.crc_ok {
        return None;
    }
    let addr = report.adv_addr?;
    let name = ble::ad::local_name(&report.adv_data)?;
    let m = xng_types::drone_maker::identify_name(&name)?;
    let id = ble::format_addr(&addr).to_ascii_lowercase();
    let product = match m.model {
        Some(model) => format!("{} {}", m.manufacturer, model),
        None => format!("{} device", m.manufacturer),
    };
    let mut d = serde_json::Map::new();
    d.insert("id".into(), id.clone().into());
    d.insert("transport".into(), "bt_legacy".into());
    d.insert("sender".into(), id.into());
    d.insert("description".into(), format!("{product} (Bluetooth name {name})").into());
    d.insert("manufacturer".into(), m.manufacturer.into());
    if let Some(model) = m.model {
        d.insert("model".into(), model.into());
    }
    d.insert("matched_by".into(), m.matched_by.into());
    d.insert("confidence".into(), m.confidence.into());
    d.insert("emergency".into(), false.into());
    d.insert(
        "link".into(),
        serde_json::json!({
            "name": name,
            "channel": report.channel,
            "pdu_type": report.pdu_type.as_str(),
            "address_type": report.adv_addr_type.map(|t| t.as_str()),
        }),
    );
    Some(Message {
        mode: Mode::Ble,
        timestamp: Utc::now(),
        frequency_hz,
        signal,
        decode: DecodeQuality { crc_ok: true, fec_corrected: None, errors: None },
        body: MessageBody::Drone {
            protocol: PROTOCOL_BLE_DRONE.to_string(),
            kind: "sighting".to_string(),
            details: serde_json::Value::Object(d),
        },
        // The packet itself goes out as the Bluetooth message; a second
        // copy of its bytes here would be dropped as a duplicate frame.
        raw: None,
        source,
    })
}

fn frame_signal(f: &BleFrame, noise_dbfs: Option<f32>) -> SignalQuality {
    SignalQuality {
        rssi_db: f.report.rssi_db,
        snr_db: f.snr_db,
        noise_db: noise_dbfs,
        freq_skew_hz: Some(f.freq_offset_hz),
        ..Default::default()
    }
}

/// Normalized message for a BLE packet decoded from IQ.
pub fn ble_to_message(f: &BleFrame, frequency_hz: u64, noise_dbfs: Option<f32>, source: Provenance) -> Message {
    let signal = frame_signal(f, noise_dbfs);
    let fec = (f.repaired_bits > 0).then_some(f.repaired_bits as u32);
    ble_report_to_message(&f.report, frequency_hz, signal, fec, source)
}

/// BR channel number (0–78, `2402 + k` MHz) for a carrier within ±300 kHz
/// of a channel centre.
pub fn classic_channel_for_freq(freq_hz: u64) -> Option<u8> {
    let k = ((freq_hz as f64 - 2_402_000_000.0) / 1e6).round();
    let centre = 2_402_000_000.0 + k * 1e6;
    ((0.0..=78.0).contains(&k) && (freq_hz as f64 - centre).abs() <= 300_000.0).then_some(k as u8)
}

/// Bluetooth Classic receiver for one 1 MHz channel: capture IQ in,
/// rate-limited sightings out (see [`classic::demod::ClassicTracker`]).
pub struct ClassicChannelDecoder {
    tuner: ChannelTuner,
    demod: classic::demod::ClassicDemod,
    tracker: classic::demod::ClassicTracker,
    /// Access codes found (any LAP), including unconfirmed ones.
    pub frames_seen: u64,
    /// Sightings reported.
    pub frames_ok: u64,
}

impl ClassicChannelDecoder {
    /// `channel_freq_hz` only labels the sightings with the BR channel
    /// number; any frequency can be watched.
    pub fn new(input_rate: f64, freq_offset_hz: f64, channel_freq_hz: u64) -> Result<Self, String> {
        let tuner = ChannelTuner::new(input_rate, freq_offset_hz)?;
        let demod = classic::demod::ClassicDemod::new(tuner.sps());
        let tracker = classic::demod::ClassicTracker::new(tuner.rate, classic_channel_for_freq(channel_freq_hz));
        Ok(Self { tuner, demod, tracker, frames_seen: 0, frames_ok: 0 })
    }

    pub fn channel_rate(&self) -> f64 {
        self.tuner.rate
    }

    pub fn level_dbfs(&self) -> f32 {
        self.demod.level_dbfs()
    }

    pub fn noise_dbfs(&self) -> Option<f32> {
        self.demod.noise_dbfs()
    }

    /// Seconds between repeated reports of one piconet (default 5).
    pub fn set_report_interval(&mut self, seconds: f64) {
        self.tracker.report_interval_s = seconds;
    }

    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<classic::demod::Sighting> {
        let iq = self.tuner.tune(input);
        let raw = self.demod.process(iq);
        self.collect(raw)
    }

    pub fn flush(&mut self) -> Vec<classic::demod::Sighting> {
        let raw = self.demod.flush();
        self.collect(raw)
    }

    fn collect(&mut self, raw: Vec<classic::demod::RawClassic>) -> Vec<classic::demod::Sighting> {
        self.frames_seen += raw.len() as u64;
        let out: Vec<_> = raw.iter().flat_map(|r| self.tracker.observe(r)).collect();
        self.frames_ok += out.len() as u64;
        out
    }
}

/// Normalized message for a Bluetooth Classic sighting. `crc_ok` is set
/// when a payload CRC verified the content; a piconet known only from
/// repeated access codes is reported with `crc_ok` false.
pub fn classic_to_message(
    s: &classic::demod::Sighting,
    frequency_hz: u64,
    noise_dbfs: Option<f32>,
    source: Provenance,
) -> Message {
    Message {
        mode: Mode::BtClassic,
        timestamp: Utc::now(),
        frequency_hz,
        signal: SignalQuality {
            rssi_db: Some(s.rssi_dbfs),
            snr_db: s.snr_db,
            noise_db: noise_dbfs,
            freq_skew_hz: Some(s.freq_offset_hz),
            ..Default::default()
        },
        decode: DecodeQuality { crc_ok: s.verified, fec_corrected: None, errors: None },
        body: MessageBody::Bluetooth { kind: s.kind.to_string(), details: s.details.clone() },
        raw: None,
        source,
    }
}

/// Read interleaved IQ in one of the common recording formats.
/// `format`: `cs8`, `cu8`, `cs16`, `cf32` or `txt` (signed integers
/// separated by commas or whitespace, I then Q).
pub fn read_iq(bytes: &[u8], format: &str) -> Result<Vec<Complex<f32>>, String> {
    let pairs = |v: Vec<f32>| v.chunks_exact(2).map(|c| Complex::new(c[0], c[1])).collect::<Vec<_>>();
    Ok(match format {
        "cs8" => pairs(bytes.iter().map(|&b| b as i8 as f32 / 128.0).collect()),
        "cu8" => pairs(bytes.iter().map(|&b| (b as f32 - 127.5) / 127.5).collect()),
        "cs16" => pairs(
            bytes.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect(),
        ),
        "cf32" => pairs(
            bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect(),
        ),
        "txt" => {
            let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
            let mut v = Vec::new();
            for tok in text.split(|c: char| c == ',' || c.is_whitespace()).filter(|t| !t.is_empty()) {
                v.push(tok.parse::<f32>().map_err(|e| format!("bad sample {tok:?}: {e}"))? / 128.0);
            }
            pairs(v)
        }
        other => return Err(format!("unknown IQ format {other:?} (cs8, cu8, cs16, cf32, txt)")),
    })
}
