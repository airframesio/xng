//! Native ADS-L (EASA ADS-L 4 SRD860) decoder.
//!
//! ADS-L is the open, low-power direct-broadcast electronic-conspicuity
//! standard published by EASA (ED Decision 2022/024/R, "Technical
//! Specification for ADS-L transmissions using SRD860") for light aircraft,
//! gliders, paragliders and drones on the 868 MHz SRD860 band. This crate
//! decodes it from IQ to structured JSON, for both published issues of the
//! specification and all three radio channels:
//!
//! | band | frequency | modulation |
//! |---|---|---|
//! | M-band | 868.2 and 868.4 MHz | 2-GFSK, 100 kchip/s Manchester (50 kbit/s), ±50 kHz |
//! | O-band LDR | 869.525 MHz | 2-GFSK, 38.4 kbit/s NRZ, ±12.5 kHz |
//! | O-band HDR | 869.525 MHz | GMSK, 200 kbit/s NRZ, ±50 kHz |
//!
//! Pipeline:
//!
//! ```text
//! capture IQ → [Ddc] (mix + decimate to the band's channel rate)
//!            → [demod::BurstDemod] (discriminator, matched chip filter,
//!               soft sync correlation, soft bits, CRC-guided bit repair)
//!            → packet bytes → [Frame::parse] (CRC-24, XXTEA descramble)
//!            → [Frame::payload] (Traffic / Status / Traffic Uplink / …)
//!            → [to_messages] → [xng_types::Message]
//! ```
//!
//! See PROVENANCE.md for the clean-room sourcing of every protocol fact and
//! `docs/notes/ADSL.md` for the reference decoders this is measured against.

pub mod bits;
pub mod crc;
pub mod demod;
pub mod fec;
pub mod modulate;
pub mod payload;
pub mod vr;
pub mod xxtea;

use chrono::Utc;
use num_complex::Complex;
use serde_json::{json, Map, Value};
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

pub use demod::Phy;
pub use payload::{FisbUplink, Status, Traffic, UplinkTarget};

/// Capture-planning channel rate for the mode: the highest internal rate any
/// ADS-L band needs (O-band HDR at 5 samples per 200 kbit/s bit). Each band's
/// demodulator resamples to its own rate, see [`Phy::channel_rate`].
pub const CHANNEL_RATE: f64 = 1_000_000.0;
/// Capture-planning one-sided passband: the widest any ADS-L band needs.
pub const CHANNEL_PASSBAND_HZ: f64 = 150_000.0;

/// M-band channel frequencies (Hz). Traffic and Status alternate between
/// the two on every transmission (§C.2.5), so a receiver needs both.
pub const M_BAND_HZ: [u64; 2] = [868_200_000, 868_400_000];
/// O-band channel frequency (Hz), shared by the LDR and HDR modulations.
pub const O_BAND_HZ: u64 = 869_525_000;

/// XXTEA mixing rounds used for the ADS-L data scramble (§E.2).
pub const XXTEA_LOOPS: u32 = 6;
/// `Packet Length` of the common fixed-size packet: network header + 5-byte
/// ADS-L header + 15-byte payload + CRC-24 = 24 = 0x18.
pub const LENGTH_FIELD: u8 = 24;
/// ADS-L header length in bytes (§F.2).
pub const HEADER_BYTES: usize = 5;
/// Smallest packet: network header + ADS-L header + 3-byte payload + CRC-24.
pub const MIN_PACKET_BYTES: usize = 1 + HEADER_BYTES + 3 + 3;

/// Whether `len` is a `Packet Length` a CRC-protected packet can have: the
/// scrambled ADS-L data (header + payload) is a whole number of 32-bit words
/// (§F.2.5), plus the network header byte and three CRC bytes.
pub fn is_valid_packet_length(len: usize) -> bool {
    len >= MIN_PACKET_BYTES && len % 4 == 0
}

/// Whether `len` is a `Packet Length` a Reed-Solomon protected packet can
/// have (§E.3.2): network header, whole 32-bit words of scrambled data, 32
/// parity bytes. Never a multiple of four, so the length alone tells the two
/// error control modes apart.
pub fn is_valid_fec_length(len: usize) -> bool {
    len >= 1 + 8 + fec::PARITY_BYTES
        && len <= fec::MAX_PROTECTED_BYTES + fec::PARITY_BYTES
        && len % 4 == 1
}

/// Errors from frame parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    /// Fewer bytes than the smallest packet, or not a legal packet length.
    TooShort,
    /// CRC-24 residue was non-zero.
    BadCrc,
    /// A Reed-Solomon protected packet (§E.3.2) with more byte errors than
    /// the code corrects, or without the error control bit in its header.
    FecUncorrectable,
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::TooShort => write!(f, "frame too short"),
            FrameError::BadCrc => write!(f, "CRC-24 mismatch"),
            FrameError::FecUncorrectable => write!(f, "Reed-Solomon block not correctable"),
        }
    }
}

impl std::error::Error for FrameError {}

/// The one-byte network header in front of every packet (§E.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetHeader {
    /// Protocol version the payload is encoded with: 0 = Issue 1, 1 = Issue 2.
    pub protocol_version: u8,
    /// A 68-byte Ed25519 secure signature follows the packet (§E.4).
    pub signature: bool,
    /// Scrambling key index: 0 = the public zero key, 3 = not scrambled
    /// (Issue 2), 1..2 reserved.
    pub key_index: u8,
    /// Error control mode (Issue 2): false = CRC-24, true = Reed-Solomon.
    pub fec: bool,
}

impl NetHeader {
    pub fn from_byte(b: u8) -> Self {
        Self {
            protocol_version: b & 0x0F,
            signature: b & 0x10 != 0,
            key_index: (b >> 5) & 0x3,
            fec: b & 0x80 != 0,
        }
    }
}

/// A parsed ADS-L packet: the network header plus the descrambled ADS-L data
/// (5-byte header, then the payload). The 24-bit CRC has been verified.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    /// Raw network header byte.
    pub version: u8,
    /// Descrambled ADS-L data: header (5 bytes) + payload.
    pub data: Vec<u8>,
    /// False when the data could not be descrambled (reserved key index); the
    /// header and payload accessors are then meaningless.
    pub descrambled: bool,
}

/// A decoded application payload.
#[derive(Debug, Clone, PartialEq)]
pub enum Payload {
    /// Position report of the sender (type 2).
    Traffic(Traffic),
    /// Device capabilities (type 3).
    Status(Status),
    /// Traffic relayed by a ground station (type 4).
    TrafficUplink(Vec<UplinkTarget>),
    /// FIS-B data relayed by a ground station (type 5).
    FisbUplink(FisbUplink),
    /// Remote Identification (type 6): reserved by Issue 2 for a direct
    /// remote ID block of EN 4709-002, encapsulation not yet specified.
    RemoteId(Vec<u8>),
    /// OGN diagnostics (type 0x42), layout defined by the OGN tracker.
    OgnDiagnostics(Map<String, Value>),
    /// Any other payload type, carried as bytes.
    Unknown(Vec<u8>),
}

impl Frame {
    /// Parse a received ADS-L packet.
    ///
    /// `bytes` is the packet as counted by the `Packet Length` field: network
    /// header, scrambled ADS-L data, then CRC-24 or Reed-Solomon parity. A
    /// leading `Packet Length` byte is accepted and skipped when it matches
    /// the number of bytes that follow. Reed-Solomon packets are corrected.
    pub fn parse(bytes: &[u8]) -> Result<Frame, FrameError> {
        let valid = |n: usize| is_valid_packet_length(n) || is_valid_fec_length(n);
        let stripped = match bytes.split_first() {
            Some((&len, rest)) if len as usize == rest.len() && valid(rest.len()) => Some(rest),
            _ => None,
        };
        // A length-prefixed packet can be as long as a bare packet of the
        // other error control mode, so the bare reading is the fallback.
        match stripped.map(Self::parse_body) {
            Some(Ok(frame)) => Ok(frame),
            Some(Err(e)) if !valid(bytes.len()) => Err(e),
            _ => Self::parse_body(bytes),
        }
    }

    fn parse_body(body: &[u8]) -> Result<Frame, FrameError> {
        let corrected;
        let (body, check_bytes) = if is_valid_fec_length(body.len()) {
            let mut fixed = body.to_vec();
            fec::correct(&mut fixed).ok_or(FrameError::FecUncorrectable)?;
            if !NetHeader::from_byte(fixed[0]).fec {
                return Err(FrameError::FecUncorrectable);
            }
            corrected = fixed;
            (&corrected[..], fec::PARITY_BYTES)
        } else if is_valid_packet_length(body.len()) {
            // CRC-24 covers network header + scrambled data; with the three
            // CRC bytes run through as well the residue is zero.
            if crc::check(body) != 0 {
                return Err(FrameError::BadCrc);
            }
            (body, 3)
        } else {
            return Err(FrameError::TooShort);
        };
        let header = NetHeader::from_byte(body[0]);
        let scrambled = &body[1..body.len() - check_bytes];
        let (data, descrambled) = match header.key_index {
            0 => {
                let mut words: Vec<u32> = scrambled.chunks_exact(4).map(word_from_le).collect();
                xxtea::decrypt_key0(&mut words, XXTEA_LOOPS);
                let mut data = vec![0u8; scrambled.len()];
                for (i, &w) in words.iter().enumerate() {
                    word_to_le(w, &mut data[i * 4..]);
                }
                (data, true)
            }
            3 => (scrambled.to_vec(), true),
            _ => (scrambled.to_vec(), false),
        };
        Ok(Frame {
            version: body[0],
            data,
            descrambled,
        })
    }

    /// The decoded network header.
    pub fn header(&self) -> NetHeader {
        NetHeader::from_byte(self.version)
    }

    /// Payload Type Identifier (§F.2.1); bit 7 set marks a unicast payload.
    pub fn payload_type(&self) -> u8 {
        self.data[0]
    }

    /// 6-bit Address Mapping Table value (§F.2.2).
    pub fn address_table(&self) -> u8 {
        bits::get(&self.data, 8, 6) as u8
    }

    /// 24-bit sender address (§F.2.2).
    pub fn address(&self) -> u32 {
        bits::get(&self.data, 14, 24)
    }

    /// Relay flag (§F.2, bit 39): retransmitted on behalf of the sender.
    pub fn relay(&self) -> bool {
        bits::get(&self.data, 39, 1) != 0
    }

    /// The payload bytes after the ADS-L header.
    pub fn payload_bytes(&self) -> &[u8] {
        &self.data[HEADER_BYTES..]
    }

    /// Decode the application payload.
    pub fn payload(&self) -> Payload {
        let p = self.payload_bytes();
        let version = self.header().protocol_version;
        if !self.descrambled {
            return Payload::Unknown(p.to_vec());
        }
        match self.payload_type() {
            payload::TYPE_TRAFFIC if p.len() >= payload::TRAFFIC_BYTES => {
                Payload::Traffic(Traffic::decode(p, version))
            }
            payload::TYPE_STATUS if p.len() >= payload::STATUS_BYTES => {
                Payload::Status(Status::decode(p))
            }
            payload::TYPE_TRAFFIC_UPLINK if p.len() >= payload::UPLINK_RECORD_BYTES => {
                Payload::TrafficUplink(payload::decode_traffic_uplink(p, version))
            }
            payload::TYPE_FISB_UPLINK => match FisbUplink::decode(p) {
                Some(f) => Payload::FisbUplink(f),
                None => Payload::Unknown(p.to_vec()),
            },
            payload::TYPE_REMOTE_ID => Payload::RemoteId(p.to_vec()),
            payload::TYPE_OGN_DIAGNOSTICS if p.len() >= payload::TRAFFIC_BYTES => {
                Payload::OgnDiagnostics(payload::decode_ogn_diagnostics(p))
            }
            _ => Payload::Unknown(p.to_vec()),
        }
    }

    /// The Traffic payload, if this frame carries one.
    pub fn traffic(&self) -> Option<Traffic> {
        match self.payload() {
            Payload::Traffic(t) => Some(t),
            _ => None,
        }
    }

    /// The fields every message carries: who sent it and how it was framed.
    fn envelope(&self) -> Map<String, Value> {
        let h = self.header();
        let amt = self.address_table();
        let mut o = Map::new();
        o.insert("address".into(), json!(format!("{:06X}", self.address())));
        o.insert(
            "address_type".into(),
            json!(payload::address_type_name(amt)),
        );
        o.insert("address_table".into(), json!(amt));
        if amt >= 9 {
            o.insert("manufacturer_page".into(), json!(amt - 9));
        }
        o.insert("relay".into(), json!(self.relay()));
        o.insert("protocol_version".into(), json!(h.protocol_version));
        if h.signature {
            o.insert("signed".into(), json!(true));
        }
        if self.payload_type() & 0x80 != 0 {
            o.insert("unicast".into(), json!(true));
        }
        o
    }

    /// Decode into `(kind, details)` records, one per reported entity: a
    /// Traffic Uplink yields one record per relayed target, everything else
    /// yields exactly one.
    pub fn records(&self) -> Vec<(&'static str, Value)> {
        let env = self.envelope();
        let with = |env: &Map<String, Value>, v: Value| {
            let mut o = env.clone();
            if let Value::Object(m) = v {
                o.extend(m);
            }
            Value::Object(o)
        };
        match self.payload() {
            Payload::Traffic(t) => vec![(KIND_TRAFFIC, with(&env, ser(&t)))],
            Payload::Status(s) => vec![(KIND_STATUS, with(&env, ser(&s)))],
            Payload::TrafficUplink(targets) => targets
                .iter()
                .map(|t| {
                    // The record describes the relayed aircraft; the ground
                    // station that sent the packet is kept as `uplink_station`.
                    let mut o = Map::new();
                    o.insert("uplink_station".into(), env["address"].clone());
                    o.insert("protocol_version".into(), env["protocol_version"].clone());
                    (KIND_TRAFFIC_UPLINK, with(&o, ser(t)))
                })
                .collect(),
            Payload::FisbUplink(f) => vec![(KIND_FISB_UPLINK, with(&env, ser(&f)))],
            Payload::RemoteId(b) => {
                vec![(
                    KIND_REMOTE_ID,
                    with(&env, json!({ "data": payload::hex(&b) })),
                )]
            }
            Payload::OgnDiagnostics(o) => {
                vec![(KIND_OGN_DIAGNOSTICS, with(&env, Value::Object(o)))]
            }
            Payload::Unknown(b) => vec![(
                KIND_UNKNOWN,
                with(
                    &env,
                    json!({
                        "payload_type": self.payload_type() & 0x7F,
                        "scrambling_key": self.header().key_index,
                        "data": payload::hex(&b),
                    }),
                ),
            )],
        }
    }
}

fn ser<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).expect("payload serializes")
}

/// Read four bytes little-endian into a 32-bit word.
#[inline]
pub fn word_from_le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Write a 32-bit word as four little-endian bytes.
#[inline]
pub fn word_to_le(w: u32, out: &mut [u8]) {
    out[..4].copy_from_slice(&w.to_le_bytes());
}

/// Message kinds, one per payload type.
pub const KIND_TRAFFIC: &str = "traffic";
pub const KIND_STATUS: &str = "status";
pub const KIND_TRAFFIC_UPLINK: &str = "traffic_uplink";
pub const KIND_FISB_UPLINK: &str = "fisb_uplink";
pub const KIND_REMOTE_ID: &str = "remote_id";
pub const KIND_OGN_DIAGNOSTICS: &str = "ogn_diagnostics";
pub const KIND_UNKNOWN: &str = "unknown";

/// A demodulated ADS-L packet with its reception details.
#[derive(Debug, Clone)]
pub struct AdslFrame {
    /// Packet bytes as received (network header + scrambled data + CRC-24),
    /// after any bit repair.
    pub wire_bytes: Vec<u8>,
    /// The parsed, descrambled packet.
    pub frame: Frame,
    /// Band and modulation it arrived on.
    pub phy: Phy,
    /// Mean power over the burst, dBFS.
    pub rssi_dbfs: f32,
    /// Burst power over the channel noise floor, dB.
    pub snr_db: f32,
    /// Carrier offset from the channel center, Hz.
    pub freq_offset_hz: f32,
    /// Bits repaired with the CRC before the packet verified; for a
    /// Reed-Solomon packet, the bytes the code corrected.
    pub corrected_bits: u32,
    /// O-band LDR only: whether the outer CRC-8 also matched.
    pub crc8_ok: Option<bool>,
}

impl AdslFrame {
    /// A packet (without its length byte) from a radio that demodulates by
    /// itself, such as the SX1262 of an xng-mini board. The radio knows its
    /// signal strength in dBm and nothing else about it.
    pub fn from_radio(packet: Vec<u8>, phy: Phy, rssi_dbm: f32) -> Result<Self, FrameError> {
        Ok(Self {
            frame: Frame::parse(&packet)?,
            wire_bytes: packet,
            phy,
            rssi_dbfs: rssi_dbm,
            snr_db: 0.0,
            freq_offset_hz: 0.0,
            corrected_bits: 0,
            crc8_ok: None,
        })
    }
}

struct Branch {
    ddc: Option<Ddc>,
    demod: demod::BurstDemod,
    buf: Vec<Complex<f32>>,
}

/// Decodes one ADS-L channel out of a wideband 868 MHz capture.
///
/// One channel can carry more than one modulation (869.525 MHz carries both
/// O-band LDR and HDR), so the decoder runs one [`demod::BurstDemod`] per
/// modulation, each behind its own [`Ddc`] to that modulation's rate.
pub struct AdslChannelDecoder {
    branches: Vec<Branch>,
}

impl AdslChannelDecoder {
    /// M-band decoder. `input_rate` is the capture rate and `freq_offset_hz`
    /// the channel center relative to the capture center.
    pub fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        Self::with_phys(input_rate, freq_offset_hz, &[Phy::MBand])
    }

    /// Decoder for the modulations used on `freq_hz`: O-band LDR and HDR on
    /// 869.525 MHz, M-band elsewhere.
    pub fn for_frequency(
        input_rate: f64,
        freq_offset_hz: f64,
        freq_hz: u64,
    ) -> Result<Self, String> {
        Self::with_phys(input_rate, freq_offset_hz, Phy::for_frequency(freq_hz))
    }

    /// Decoder for an explicit set of modulations. A modulation whose channel
    /// rate is above `input_rate` is skipped; it is an error if none fit.
    pub fn with_phys(input_rate: f64, freq_offset_hz: f64, phys: &[Phy]) -> Result<Self, String> {
        let mut branches = Vec::new();
        for &phy in phys {
            let rate = phy.channel_rate();
            if input_rate < rate - 1e-6 {
                continue;
            }
            // Always filter, even at the exact channel rate: the FM
            // discriminator needs the out-of-channel noise removed first.
            let ddc = Some(Ddc::new(
                input_rate,
                rate,
                freq_offset_hz,
                phy.passband_hz(),
            )?);
            branches.push(Branch {
                ddc,
                demod: demod::BurstDemod::new(phy),
                buf: Vec::new(),
            });
        }
        if branches.is_empty() {
            return Err(format!(
                "capture rate {input_rate} Hz is too low for ADS-L on this channel"
            ));
        }
        Ok(Self { branches })
    }

    /// Feed capture IQ; returns every packet whose CRC-24 verifies.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<AdslFrame> {
        let mut out = Vec::new();
        for br in &mut self.branches {
            let channel: &[Complex<f32>] = match &mut br.ddc {
                Some(ddc) => {
                    br.buf.clear();
                    ddc.process(input, &mut br.buf);
                    &br.buf
                }
                None => input,
            };
            out.extend(br.demod.process(channel));
        }
        out
    }

    /// Smoothed channel power level in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        self.branches
            .iter()
            .map(|b| b.demod.level_dbfs())
            .fold(f32::NEG_INFINITY, f32::max)
    }
}

/// Convert a demodulated ADS-L packet into normalized messages: one per
/// reported entity (see [`Frame::records`]). `frequency_hz` is the absolute
/// channel frequency and `source` the provenance.
pub fn to_messages(f: &AdslFrame, frequency_hz: u64, source: Provenance) -> Vec<Message> {
    let now = Utc::now();
    f.frame
        .records()
        .into_iter()
        .map(|(kind, mut details)| {
            if let Value::Object(o) = &mut details {
                o.insert("band".into(), json!(f.phy.name()));
                if let Some(ok) = f.crc8_ok {
                    o.insert("crc8_ok".into(), json!(ok));
                }
            }
            Message {
                mode: Mode::AdsL,
                timestamp: now,
                frequency_hz,
                signal: SignalQuality {
                    rssi_db: Some(f.rssi_dbfs),
                    snr_db: Some(f.snr_db),
                    freq_skew_hz: Some(f.freq_offset_hz),
                    ..Default::default()
                },
                decode: DecodeQuality {
                    crc_ok: true,
                    fec_corrected: (f.corrected_bits > 0).then_some(f.corrected_bits),
                    errors: None,
                },
                body: MessageBody::AdsL {
                    kind: kind.to_string(),
                    details,
                },
                raw: Some(f.wire_bytes.clone()),
                source: source.clone(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_lengths() {
        assert!(is_valid_packet_length(24), "Traffic");
        assert!(is_valid_packet_length(16), "Status");
        assert!(is_valid_packet_length(12), "smallest payload");
        assert!(!is_valid_packet_length(8));
        assert!(!is_valid_packet_length(25));
    }

    #[test]
    fn too_short_is_error() {
        assert!(matches!(
            Frame::parse(&[0u8; 10]),
            Err(FrameError::TooShort)
        ));
    }

    #[test]
    fn net_header_bits() {
        let h = NetHeader::from_byte(0b1111_0001);
        assert_eq!(h.protocol_version, 1);
        assert!(h.signature);
        assert_eq!(h.key_index, 3);
        assert!(h.fec);
        assert_eq!(NetHeader::from_byte(0).key_index, 0);
    }

    #[test]
    fn length_classes_do_not_overlap() {
        assert!(is_valid_fec_length(41));
        assert!(is_valid_fec_length(97));
        assert!(is_valid_fec_length(253));
        assert!(!is_valid_fec_length(37));
        assert!(!is_valid_fec_length(255));
        for len in 0..=255 {
            assert!(!(is_valid_fec_length(len) && is_valid_packet_length(len)));
        }
    }

    #[test]
    fn fec_packet_round_trip_and_correction() {
        // A 64-byte Traffic Uplink (header + three targets, zero filled).
        let mut data = vec![0u8; 64];
        data[0] = payload::TYPE_TRAFFIC_UPLINK;
        data[2] = 0x12;
        let packet = modulate::build_packet(0x81, &data);
        assert_eq!(packet.len(), 1 + 64 + fec::PARITY_BYTES);
        let frame = Frame::parse(&packet).unwrap();
        assert_eq!(frame.data, data);
        assert!(frame.header().fec);

        let mut hit = packet.clone();
        for i in 0..fec::MAX_CORRECTABLE {
            hit[3 + i * 5] ^= 0xFF;
        }
        assert_eq!(Frame::parse(&hit).unwrap(), frame);
        hit[95] ^= 0x01;
        assert_eq!(Frame::parse(&hit), Err(FrameError::FecUncorrectable));

        // Behind its Packet Length byte as well.
        let mut with_len = vec![packet.len() as u8];
        with_len.extend(&packet);
        assert_eq!(Frame::parse(&with_len).unwrap(), frame);
    }

    #[test]
    fn fec_flag_without_parity_is_not_misread() {
        // CRC-sized packet with the error control bit set and no valid CRC.
        let mut body = vec![0u8; 24];
        body[0] = 0x81;
        assert_eq!(Frame::parse(&body), Err(FrameError::BadCrc));
        // Parity-sized valid codeword whose header says CRC.
        let mut p = vec![0x01u8; 65];
        let par = fec::parity(&p);
        p.extend(par);
        assert_eq!(Frame::parse(&p), Err(FrameError::FecUncorrectable));
    }
}
