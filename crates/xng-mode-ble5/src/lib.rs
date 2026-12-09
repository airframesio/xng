//! Bluetooth 5 extended advertising and LE Coded PHY ("long range").
//!
//! ```text
//! capture IQ → [Ddc] one LE channel (2 MHz raster) at 4 MS/s
//!            → [coded::CodedDemod]   LE Coded S=2 / S=8
//!            → [uncoded::GfskDemod]  LE 1M and LE 2M
//!            → advertising PDU, CRC-24
//!            → [pdu] extended header (AdvA, ADI, AuxPtr, SyncInfo, TxPower)
//!            → [chain::Assembler] AUX_ADV_IND + AUX_CHAIN_IND by ADI
//!            → [ExtAdvReport] → xng_types::Message
//! ```
//!
//! One decoder serves one LE channel. Extended advertising announces itself
//! on a primary channel (37, 38, 39) with an ADV_EXT_IND whose AuxPtr names
//! a secondary channel (0..36), where the AUX_ADV_IND with the address and
//! the data follows. xng does not hop: it decodes every LE channel that lies
//! inside the capture, all the time, and pairs the pieces afterwards. A
//! capture that covers one primary channel sees the announcements; the data
//! is seen for the share of secondary channels the capture also covers.
//!
//! Broadcast Remote ID (ASTM F3411) over Bluetooth 5 long range is an
//! AUX_ADV_IND on LE Coded S=8 with a message pack in service data; those
//! reports become drone messages through `xng-odid`.

pub mod capture;
pub mod chain;
pub mod coded;
pub mod ll;
pub mod modulate;
pub mod pcap;
pub mod pdu;
pub mod uncoded;

use chrono::{DateTime, Utc};
use ll::Phy;
use num_complex::Complex;
use pdu::{AdvHeader, ExtPayload, PduKind};
use serde_json::{json, Map, Value};
use std::sync::{Mutex, OnceLock};
use xng_dsp::Ddc;
use xng_mode_bluetooth::ble as bt;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// Decoder input rate: four samples per symbol at 1 Msym/s, two at LE 2M.
pub const CHANNEL_RATE: f64 = 4_000_000.0;
/// One-sided passband of one LE channel (LE 2M is the widest).
pub const CHANNEL_PASSBAND_HZ: f64 = 1_000_000.0;
/// The three primary advertising channels, Hz.
pub const PRIMARY_CHANNELS_HZ: [u64; 3] = [2_402_000_000, 2_426_000_000, 2_480_000_000];

/// One received packet, before the PDU is interpreted.
#[derive(Debug, Clone, PartialEq)]
pub struct RawPacket {
    pub phy: Phy,
    /// Link-layer channel index (0..=39).
    pub channel: u8,
    pub access_address: u32,
    /// Header + payload, dewhitened, without the CRC.
    pub pdu: Vec<u8>,
    pub crc_ok: bool,
    /// Mean power over the sync field, dB relative to full scale.
    pub rssi_dbfs: f32,
    pub snr_db: f32,
    /// Carrier offset from the channel centre, Hz.
    pub cfo_hz: f32,
    /// Coded bits the Viterbi decoder changed (LE Coded only).
    pub fec_corrected: Option<u32>,
    /// Channel-rate sample index of the packet start.
    pub sample: u64,
}

/// An advertising report: one PDU, or a whole AUX_ADV_IND + AUX_CHAIN_IND
/// train once its last PDU has arrived.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtAdvReport {
    pub packet: RawPacket,
    pub kind: PduKind,
    pub header: AdvHeader,
    /// The extended header (type-7 PDUs).
    pub ext: Option<ExtPayload>,
    /// Advertiser address, most significant byte first: this PDU's own, or
    /// for a continuation the one its train started with.
    pub adv_a: Option<[u8; 6]>,
    /// True when `adv_a` is a random address (TxAdd).
    pub adv_a_random: bool,
    /// Advertising data: this PDU's, or the reassembled train's.
    pub adv_data: Vec<u8>,
    /// PDUs in `adv_data` (1 unless a train was reassembled).
    pub fragments: u32,
    /// False while more data is announced by an AuxPtr and has not been seen.
    pub complete: bool,
}

impl ExtAdvReport {
    /// Interpret a CRC-checked packet on its own (no train reassembly).
    pub fn from_packet(packet: RawPacket) -> Option<Self> {
        if packet.pdu.len() < 2 {
            return None;
        }
        let header = AdvHeader::parse([packet.pdu[0], packet.pdu[1]]);
        let payload = &packet.pdu[2..];
        if payload.len() != header.length as usize {
            return None;
        }
        let ext = if header.pdu_type == pdu::PDU_TYPE_EXT {
            Some(ExtPayload::parse(payload)?)
        } else {
            None
        };
        let kind = PduKind::classify(header.pdu_type, packet.channel, ext.as_ref());
        let (adv_a, adv_data, complete) = match &ext {
            Some(e) => (e.adv_a, e.adv_data.clone(), e.aux_ptr.is_none()),
            None => (None, Vec::new(), true),
        };
        Some(ExtAdvReport {
            packet,
            kind,
            header,
            ext,
            adv_a,
            adv_a_random: header.tx_add,
            adv_data,
            fragments: 1,
            complete,
        })
    }

    /// True for the traffic this mode reports: anything on LE Coded, the
    /// extended advertising PDU on any PHY, and every PDU on a secondary
    /// channel. Legacy advertising on LE 1M is the `ble` mode's.
    pub fn is_bt5(&self) -> bool {
        self.packet.phy.is_coded()
            || self.header.pdu_type == pdu::PDU_TYPE_EXT
            || !ll::is_primary(self.packet.channel)
    }

    /// Broadcast Remote ID carried by this report: (counter, message bytes).
    pub fn remote_id(&self) -> Option<(u8, &[u8])> {
        pdu::remote_id_payload(&self.adv_data)
    }

    /// The report in the shared Bluetooth form (`xng_mode_bluetooth`), with
    /// the address and (reassembled) advertising data of the extended
    /// header filled in. What consumers of legacy reports already read.
    pub fn to_adv_report(&self) -> Option<bt::AdvReport> {
        let phy = match self.packet.phy {
            Phy::Le1M => bt::Phy::Le1M,
            Phy::Le2M => bt::Phy::Le2M,
            Phy::CodedS2 => bt::Phy::LeCodedS2,
            Phy::CodedS8 => bt::Phy::LeCodedS8,
        };
        let mut r = bt::AdvReport::from_pdu(
            &self.packet.pdu,
            self.packet.channel,
            phy,
            self.packet.crc_ok,
            Some(self.packet.rssi_dbfs),
        )?;
        if self.ext.is_some() {
            r.adv_addr = self.adv_a;
            r.adv_addr_type = self
                .adv_a
                .map(|a| bt::AddrType::classify(self.adv_a_random, &a));
            r.adv_data = self.adv_data.clone();
        }
        Some(r)
    }

    /// Message details: the shared Bluetooth fields (address, vendor,
    /// decoded advertising data, tags) plus the Bluetooth 5 ones: PHY,
    /// extended header, train reassembly and signal measurements.
    pub fn details(&self) -> Value {
        let mut m = match self.to_adv_report().map(|r| bt::ad::describe(&r)) {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        m.insert("pdu_type".into(), json!(self.kind.slug()));
        m.insert("phy".into(), json!(self.packet.phy.name()));
        m.insert("long_range".into(), json!(self.packet.phy.is_coded()));
        m.insert("channel".into(), json!(self.packet.channel));
        m.insert("primary".into(), json!(ll::is_primary(self.packet.channel)));
        if let Some(e) = &self.ext {
            pdu::describe_ext(e, self.header.rx_add, &mut m);
        }
        if self.fragments > 1 {
            m.insert("fragments".into(), json!(self.fragments));
        }
        if !self.adv_data.is_empty() {
            m.insert("adv_data_len".into(), json!(self.adv_data.len()));
        }
        m.insert("complete".into(), json!(self.complete));
        m.insert(
            "snr_db".into(),
            json!((self.packet.snr_db as f64 * 10.0).round() / 10.0),
        );
        m.insert("cfo_hz".into(), json!(self.packet.cfo_hz.round()));
        if let Some(c) = self.packet.fec_corrected {
            m.insert("fec_corrected".into(), json!(c));
        }
        Value::Object(m)
    }
}

/// Session-wide settings, set once from the command line.
#[derive(Debug, Clone)]
pub struct Ble5Config {
    /// Decode LE 1M and LE 2M extended advertising as well as LE Coded.
    pub uncoded: bool,
    pub coded: coded::CodedParams,
}

impl Default for Ble5Config {
    fn default() -> Self {
        Ble5Config {
            uncoded: true,
            coded: Default::default(),
        }
    }
}

static CONFIG: OnceLock<Ble5Config> = OnceLock::new();

/// Install the session config (first call wins).
pub fn set_config(c: Ble5Config) {
    let _ = CONFIG.set(c);
}

pub fn config() -> Ble5Config {
    CONFIG.get().cloned().unwrap_or_default()
}

/// Every LE channel centre (Hz) that fits a capture of `rate_hz` centred on
/// `center_hz`, primary channels first.
pub fn channels_in_capture(center_hz: u64, rate_hz: f64) -> Vec<u64> {
    let half = rate_hz * 0.45;
    let mut v: Vec<(u8, u64)> = (0u8..40)
        .filter_map(|i| ll::channel_freq_hz(i).map(|f| (i, f)))
        .filter(|(_, f)| {
            (*f as f64 - center_hz as f64).abs() + CHANNEL_PASSBAND_HZ
                <= half.max(CHANNEL_PASSBAND_HZ)
        })
        .collect();
    v.sort_by_key(|(i, f)| (!ll::is_primary(*i), *f));
    v.into_iter().map(|(_, f)| f).collect()
}

/// Decodes one LE channel out of a wideband capture.
pub struct Ble5ChannelDecoder {
    ddc: Option<Ddc>,
    buf: Vec<Complex<f32>>,
    channel: u8,
    rate: f64,
    coded: coded::CodedDemod,
    uncoded: Vec<uncoded::GfskDemod>,
    /// Address of the last AUX_SCAN_REQ target, to name the AUX_SCAN_RSP.
    scan_req: Option<[u8; 6]>,
    /// Packets that synchronised but failed the CRC.
    pub crc_failures: u64,
    /// CRC-valid packets left to the `ble` mode (legacy advertising).
    pub legacy_skipped: u64,
}

impl Ble5ChannelDecoder {
    pub fn new(input_rate: f64, freq_offset_hz: f64, carrier_hz: f64) -> Result<Self, String> {
        Self::with_config(input_rate, freq_offset_hz, carrier_hz, &config())
    }

    pub fn with_config(
        input_rate: f64,
        freq_offset_hz: f64,
        carrier_hz: f64,
        cfg: &Ble5Config,
    ) -> Result<Self, String> {
        let channel = ll::channel_index(carrier_hz.round() as u64).ok_or_else(|| {
            format!(
                "{:.3} MHz is not a Bluetooth LE channel (2402..2480 MHz, 2 MHz apart)",
                carrier_hz / 1e6
            )
        })?;
        // Four samples per symbol when the capture allows, else two (LE
        // Coded and LE 1M only).
        let rate = if input_rate >= CHANNEL_RATE - 1.0 {
            CHANNEL_RATE
        } else if input_rate >= 2_000_000.0 - 1.0 {
            2_000_000.0
        } else {
            return Err(format!(
                "Bluetooth LE needs at least 2 MS/s (4 MS/s for LE 2M), capture is {input_rate}"
            ));
        };
        // Always filter, even at the channel rate: the detectors count on
        // the noise outside the channel being gone. LE 2M (secondary
        // channels only) needs the full ±1 MHz; elsewhere 1 Msym/s GFSK
        // with its carrier offset fits ±700 kHz.
        let wide = cfg.uncoded && !ll::is_primary(channel) && rate >= CHANNEL_RATE;
        let passband = if wide {
            CHANNEL_PASSBAND_HZ
        } else {
            700_000.0_f64.min(rate * 0.35)
        };
        let ddc = Some(Ddc::new(input_rate, rate, freq_offset_hz, passband)?);
        let mut uncoded = Vec::new();
        if cfg.uncoded {
            uncoded.extend(uncoded::GfskDemod::new(Phy::Le1M, rate, channel));
            // LE 2M is never used on a primary channel.
            if !ll::is_primary(channel) {
                uncoded.extend(
                    uncoded::GfskDemod::new(Phy::Le2M, rate, channel)
                        .filter(|_| rate >= CHANNEL_RATE),
                );
            }
        }
        Ok(Ble5ChannelDecoder {
            ddc,
            buf: Vec::new(),
            channel,
            rate,
            coded: coded::CodedDemod::new(rate, channel, cfg.coded),
            uncoded,
            scan_req: None,
            crc_failures: 0,
            legacy_skipped: 0,
        })
    }

    /// LE Coded detector counters: (preamble triggers, access address
    /// syncs, CRC failures).
    pub fn coded_stats(&self) -> (u64, u64, u64) {
        (
            self.coded.triggers,
            self.coded.synced,
            self.coded.crc_failures,
        )
    }

    /// Link-layer channel index this decoder listens on.
    pub fn channel(&self) -> u8 {
        self.channel
    }

    pub fn channel_rate(&self) -> f64 {
        self.rate
    }

    /// Channel noise level, dB relative to full scale.
    pub fn level_dbfs(&self) -> f32 {
        (10.0 * self.coded.noise_power().max(1e-12).log10()) as f32
    }

    /// Feed capture IQ; returns the CRC-valid Bluetooth 5 reports.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<ExtAdvReport> {
        let channel: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                self.buf.clear();
                ddc.process(input, &mut self.buf);
                &self.buf
            }
            None => input,
        };
        let mut raw = self.coded.process(channel);
        for d in &mut self.uncoded {
            raw.extend(d.process(channel));
        }
        self.reports(raw)
    }

    /// Decode what is still buffered at the end of a recording.
    pub fn flush(&mut self) -> Vec<ExtAdvReport> {
        let mut raw = self.coded.flush();
        for d in &mut self.uncoded {
            raw.extend(d.flush());
        }
        self.reports(raw)
    }

    fn reports(&mut self, mut raw: Vec<RawPacket>) -> Vec<ExtAdvReport> {
        self.crc_failures =
            self.coded.crc_failures + self.uncoded.iter().map(|d| d.crc_failures).sum::<u64>();
        raw.sort_by_key(|p| p.sample);
        let mut out = Vec::new();
        for p in raw {
            if !p.crc_ok {
                continue;
            }
            let Some(mut r) = ExtAdvReport::from_packet(p) else {
                continue;
            };
            if !r.is_bt5() {
                self.legacy_skipped += 1;
                continue;
            }
            // An AUX_SCAN_RSP is told from an AUX_ADV_IND by the request
            // that precedes it on the same channel.
            match r.kind {
                PduKind::AuxScanReq => {
                    self.scan_req = scan_target(&r.packet.pdu);
                }
                PduKind::AuxAdvInd => {
                    if self.scan_req.is_some() && self.scan_req == r.adv_a {
                        r.kind = PduKind::AuxScanRsp;
                    }
                    self.scan_req = None;
                }
                _ => {}
            }
            out.extend(chain::assembler().lock().unwrap().push(r));
        }
        out
    }
}

/// AdvA of an AUX_SCAN_REQ / AUX_CONNECT_REQ (ScanA or InitA, then AdvA).
pub(crate) fn scan_target(pdu: &[u8]) -> Option<[u8; 6]> {
    let s = pdu.get(8..14)?;
    let mut a = [0u8; 6];
    for (i, b) in s.iter().rev().enumerate() {
        a[i] = *b;
    }
    Some(a)
}

fn tracker() -> &'static Mutex<xng_odid::Tracker> {
    static T: OnceLock<Mutex<xng_odid::Tracker>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(xng_odid::Tracker::default()))
}

/// Convert a report into the normalized message model. A report carrying
/// broadcast Remote ID becomes a drone message (protocol `open_drone_id`)
/// with the Bluetooth link under `link`; everything else is a Bluetooth
/// advertising message.
pub fn to_message(r: &ExtAdvReport, timestamp: DateTime<Utc>, source: Provenance) -> Message {
    let frequency_hz = ll::channel_freq_hz(r.packet.channel).unwrap_or(0);
    let signal = SignalQuality {
        rssi_db: Some(r.packet.rssi_dbfs),
        snr_db: Some(r.packet.snr_db),
        freq_skew_hz: Some(r.packet.cfo_hz),
        ..Default::default()
    };
    let decode = DecodeQuality {
        crc_ok: r.packet.crc_ok,
        fec_corrected: r.packet.fec_corrected,
        errors: None,
    };
    let details = r.details();
    // A reassembled train is its first PDU plus the data that followed (so
    // it is not taken for a repeat of that PDU by the duplicate filter).
    let raw = if r.fragments > 1 {
        let own = r.ext.as_ref().map_or(0, |e| e.adv_data.len());
        let mut v = r.packet.pdu.clone();
        v.extend(&r.adv_data[own.min(r.adv_data.len())..]);
        v
    } else {
        r.packet.pdu.clone()
    };
    if let Some((counter, bytes)) = r.remote_id() {
        let transport = if r.packet.phy.is_coded() {
            xng_odid::Transport::BtLongRange
        } else {
            xng_odid::Transport::BtLegacy
        };
        if let Ok(frame) = xng_odid::Frame::parse(transport, r.adv_a, Some(counter), bytes) {
            let state = tracker().lock().unwrap().update(&frame, timestamp);
            let mut msg = xng_odid::to_message(
                Mode::Ble5,
                &frame,
                &state,
                timestamp,
                frequency_hz,
                Some(r.packet.rssi_dbfs),
                Some(raw),
                source,
            );
            msg.signal = signal;
            msg.decode = decode;
            if let MessageBody::Drone { details: d, .. } = &mut msg.body {
                if let Some(o) = d.as_object_mut() {
                    let mut link = details;
                    if let Some(l) = link.as_object_mut() {
                        // The advertising data is the Remote ID itself.
                        for k in ["adv_data", "service_data", "ad_other"] {
                            l.remove(k);
                        }
                    }
                    o.insert("link".into(), link);
                }
            }
            return msg;
        }
    }
    Message {
        mode: Mode::Ble5,
        timestamp,
        frequency_hz,
        signal,
        decode,
        body: MessageBody::Bluetooth {
            kind: r.kind.slug(),
            details,
        },
        raw: Some(raw),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_channel_plan() {
        // 20 MS/s on channel 38: 2418..2434 MHz fit, the primary first.
        let v = channels_in_capture(2_426_000_000, 20e6);
        assert_eq!(v[0], 2_426_000_000);
        assert_eq!(v.len(), 9);
        assert!(v.contains(&2_418_000_000) && v.contains(&2_434_000_000));
        // A 4 MS/s capture holds its one channel.
        assert_eq!(channels_in_capture(2_402_000_000, 4e6), vec![2_402_000_000]);
    }

    #[test]
    fn rejects_non_channel_frequencies() {
        assert!(Ble5ChannelDecoder::new(4e6, 0.0, 2_403_000_000.0).is_err());
        assert!(Ble5ChannelDecoder::new(1e6, 0.0, 2_402_000_000.0).is_err());
        assert_eq!(
            Ble5ChannelDecoder::new(8e6, 2e6, 2_404_000_000.0)
                .unwrap()
                .channel(),
            0
        );
    }
}
