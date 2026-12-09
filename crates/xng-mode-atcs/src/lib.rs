//! Native ATCS (Advanced Train Control System, AAR S-5800, formerly
//! Specification 200) decoder.
//!
//! ATCS links railroad dispatch and the ground network to locomotives,
//! wayside equipment and other mobiles over 900 MHz channel pairs at
//! 4800 bit/s FSK. The chain is:
//!
//! * [`demod`]: IQ (or scanner discriminator audio) to tone levels.
//! * [`radio`]: bit and frame sync, busy-bit removal, the Reed-Solomon
//!   (16,12) block code ([`rs`]), the frame header and both CRCs.
//! * [`spec200`]: the datagram header (sequence numbers, channel group,
//!   destination and source addresses) and its user data.
//! * [`address`]: ATCS address types and railroad numbers.
//!
//! The application messages inside the user data (codeline controls and
//! indications, locomotive messages) are surfaced as raw bytes plus any
//! printable text; they are not decoded further.

pub mod address;
pub mod demod;
pub mod modulate;
pub mod radio;
pub mod rs;
pub mod spec200;

use chrono::Utc;
use num_complex::Complex;
use serde_json::json;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

pub use address::{AddressType, AtcsAddress};
pub use radio::{FrameDecoder, RadioFrame};
pub use spec200::{decode_datagram, Datagram};

/// Internal demod sample rate: 5 samples per bit at 4800 bd.
pub const CHANNEL_RATE: f64 = 24_000.0;
/// One-sided channel passband (FSK deviation plus the 4800 bd sidebands,
/// inside a 12.5 kHz channel).
pub const CHANNEL_PASSBAND_HZ: f64 = 4_800.0;

/// Serialize `Vec<u8>` as a lowercase hex string for JSON.
pub(crate) mod hex_bytes {
    use serde::Serializer;

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        let out: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        s.serialize_str(&out)
    }
}

/// A decoded radio frame and, when its CRC passed, its datagram.
#[derive(Debug, Clone)]
pub struct AtcsDecoded {
    pub frame: RadioFrame,
    pub datagram: Option<Datagram>,
}

impl AtcsDecoded {
    pub fn from_frame(frame: RadioFrame) -> Self {
        let datagram = if frame.packet_crc_ok {
            decode_datagram(&frame.datagram)
        } else {
            None
        };
        Self { frame, datagram }
    }

    /// True for a frame worth emitting: CRC-good and not an idle frame.
    pub fn is_message(&self) -> bool {
        self.frame.packet_crc_ok && !self.frame.is_idle()
    }
}

/// Decodes one ATCS channel out of a wideband capture: DDC to
/// [`CHANNEL_RATE`], 2-FSK demod, radio frame decode.
pub struct AtcsChannelDecoder {
    ddc: Option<Ddc>,
    demod: demod::FskDemod,
    frames: FrameDecoder,
    channel_buf: Vec<Complex<f32>>,
    level_buf: Vec<u8>,
}

impl AtcsChannelDecoder {
    /// `input_rate` is any capture rate at or above the 24 kHz channel
    /// rate; `freq_offset_hz` is the channel center relative to the capture
    /// center.
    pub fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        let ddc = if (input_rate - CHANNEL_RATE).abs() < 1e-6 && freq_offset_hz.abs() < 1e-6 {
            None
        } else {
            Some(Ddc::new(
                input_rate,
                CHANNEL_RATE,
                freq_offset_hz,
                CHANNEL_PASSBAND_HZ,
            )?)
        };
        Ok(Self {
            ddc,
            demod: demod::FskDemod::new(),
            frames: FrameDecoder::new(),
            channel_buf: Vec::new(),
            level_buf: Vec::new(),
        })
    }

    /// Feed wideband IQ; returns every radio frame completed in this chunk
    /// (including idle frames and frames whose datagram CRC failed).
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<AtcsDecoded> {
        let channel: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                self.channel_buf.clear();
                ddc.process(input, &mut self.channel_buf);
                &self.channel_buf
            }
            None => input,
        };
        self.level_buf.clear();
        self.demod.process_levels(channel, &mut self.level_buf);
        self.level_buf
            .iter()
            .filter_map(|&l| self.frames.push(l))
            .map(AtcsDecoded::from_frame)
            .collect()
    }

    /// Smoothed channel power level in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        self.demod.level_dbfs()
    }
}

/// Message kind: the datagram kind, else "frame".
fn kind(d: &AtcsDecoded) -> String {
    d.datagram
        .as_ref()
        .map(|g| g.kind.to_string())
        .unwrap_or_else(|| "frame".into())
}

/// JSON details for a decoded frame.
pub fn details(d: &AtcsDecoded) -> serde_json::Value {
    let f = &d.frame;
    let mut v = json!({
        "address_type": format!("{:02X}", f.address_type),
        "address_type_label": radio::address_type_label(f.address_type),
        "blocks": f.blocks,
        "busy": f.busy(),
        "corrected_symbols": f.corrected_symbols,
        "failed_blocks": f.failed_blocks,
    });
    if let Some(g) = &d.datagram {
        if let (Some(obj), Ok(serde_json::Value::Object(gm))) =
            (v.as_object_mut(), serde_json::to_value(g))
        {
            obj.extend(gm);
        }
        if let Some(obj) = v.as_object_mut() {
            for key in ["source", "destination"] {
                let addr = if key == "source" {
                    &g.source
                } else {
                    &g.destination
                };
                if let Some(a) = addr {
                    obj.insert(format!("{key}_type"), json!(a.addr_type.label()));
                    obj.insert(format!("{key}_railroad"), json!(a.railroad));
                    obj.insert(key.to_string(), json!(a.digits));
                }
            }
        }
    }
    v
}

/// Convert a decoded frame into the normalized message model.
pub fn to_message(
    d: &AtcsDecoded,
    frequency_hz: u64,
    level_dbfs: f32,
    source: Provenance,
) -> Message {
    Message {
        mode: Mode::Atcs,
        timestamp: Utc::now(),
        frequency_hz,
        signal: SignalQuality {
            rssi_db: Some(level_dbfs),
            ..Default::default()
        },
        decode: DecodeQuality {
            crc_ok: d.frame.packet_crc_ok,
            fec_corrected: Some(d.frame.corrected_symbols as u32),
            errors: Some(d.frame.failed_blocks as u32),
        },
        body: MessageBody::Atcs {
            kind: kind(d),
            details: details(d),
        },
        raw: Some(d.frame.datagram.clone()),
        source,
    }
}
