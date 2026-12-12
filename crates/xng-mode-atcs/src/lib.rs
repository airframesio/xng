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
//! * [`address`]: ATCS address types, field layouts and railroad numbers
//!   ([`railroads`]).
//! * [`app`]: the application message in the user data: message number,
//!   label, and the code line controls, indications and recalls, with the
//!   bits that changed since a control point's last indication.
//!
//! * [`fields`]: named fields of about 60 other messages (health reports,
//!   location reports, radio status, transport signalling).
//!
//! Every label of the published message list has a name; messages without
//! a layout here (lists, vendor ones) carry raw data and printable text.

pub mod address;
pub mod app;
pub mod demod;
pub mod fields;
mod labels;
pub mod modulate;
pub mod radio;
pub mod railroads;
pub mod rs;
pub mod spec200;

use chrono::Utc;
use num_complex::Complex;
use serde_json::json;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

pub use address::{AddressType, AtcsAddress};
pub use app::{decode_app, AppMessage, CodeLine, IndicationChange, IndicationTracker, Label};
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
    /// The application message of a data datagram.
    pub app: Option<AppMessage>,
    /// For a code line indication: what changed since the last one from
    /// the same source. `None` for the first one heard, and when the frame
    /// did not go through an [`IndicationTracker`].
    pub change: Option<IndicationChange>,
}

impl AtcsDecoded {
    pub fn from_frame(frame: RadioFrame) -> Self {
        let datagram = if frame.packet_crc_ok {
            decode_datagram(&frame.datagram)
        } else {
            None
        };
        let app = datagram
            .as_ref()
            .filter(|g| g.kind == "data")
            .and_then(|g| decode_app(&g.user_data));
        Self {
            frame,
            datagram,
            app,
            change: None,
        }
    }

    /// Like [`Self::from_frame`], and compares a code line indication
    /// with the last one from the same source.
    pub fn from_frame_tracked(frame: RadioFrame, tracker: &mut IndicationTracker) -> Self {
        let mut d = Self::from_frame(frame);
        let source = d.datagram.as_ref().and_then(|g| g.source.as_ref());
        let code_line = d.app.as_ref().and_then(|a| a.code_line.as_ref());
        if let (Some(src), Some(c)) = (source, code_line) {
            if c.kind == "indication" {
                d.change = tracker.update(&src.digits, &c.bits_set);
            }
        }
        d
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
    tracker: IndicationTracker,
    channel_buf: Vec<Complex<f32>>,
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
            tracker: IndicationTracker::default(),
            channel_buf: Vec::new(),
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
        let mut out = Vec::new();
        for &x in channel {
            if let Some(l) = self.demod.push(x) {
                if let Some(f) = self.frames.push(l) {
                    out.push(AtcsDecoded::from_frame_tracked(f, &mut self.tracker));
                }
                self.demod.set_in_frame(self.frames.in_frame());
            }
        }
        out
    }

    /// Smoothed channel power level in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        self.demod.level_dbfs()
    }
}

/// Message kind: "control", "indication" or "recall" for code line
/// traffic, else the datagram kind ("data", "ack", ...), else "frame".
fn kind(d: &AtcsDecoded) -> String {
    if let Some(c) = d.app.as_ref().and_then(|a| a.code_line.as_ref()) {
        return c.kind.to_string();
    }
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
                    obj.insert(format!("{key}_dotted"), json!(a.dotted()));
                    if let Some((mark, name)) = a.railroad_name() {
                        obj.insert(format!("{key}_railroad_mark"), json!(mark));
                        obj.insert(format!("{key}_railroad_name"), json!(name));
                    }
                    for (field, value) in [
                        ("line", a.line.map(u32::from)),
                        ("group", a.group.map(u32::from)),
                        ("node", a.node),
                        ("subnode", a.subnode.map(u32::from)),
                        ("device", a.device.map(u32::from)),
                        ("vehicle", a.vehicle),
                        ("wayside", a.wayside),
                        ("object", a.object.map(u32::from)),
                    ] {
                        if let Some(value) = value {
                            obj.insert(format!("{key}_{field}"), json!(value));
                        }
                    }
                    if let Some(name) = a.device_name() {
                        obj.insert(format!("{key}_device_name"), json!(name));
                    }
                }
            }
        }
    }
    if let (Some(obj), Some(a)) = (v.as_object_mut(), &d.app) {
        obj.insert("message_number".into(), json!(a.message_number));
        obj.insert("part".into(), json!(a.part));
        obj.insert("parts".into(), json!(a.parts));
        obj.insert("label".into(), json!(a.label.to_string()));
        if let Some(name) = a.label.name() {
            obj.insert("label_name".into(), json!(name));
        }
        if let Some(class) = a.label.class() {
            obj.insert("label_class".into(), json!(class));
        }
        obj.insert("more".into(), json!(a.more));
        obj.insert("end_to_end_ack".into(), json!(a.end_to_end_ack));
        obj.insert("vital".into(), json!(a.vital));
        if let Some(ver) = a.version {
            obj.insert("version".into(), json!(ver));
        }
        if let Some(c) = &a.code_line {
            let hex: String = c.bytes.iter().map(|b| format!("{b:02x}")).collect();
            obj.insert("code_line".into(), json!(c.kind));
            obj.insert("code_line_bytes".into(), json!(hex));
            obj.insert("bit_count".into(), json!(c.bit_count));
            obj.insert("bits_set".into(), json!(c.bits_set));
            if let Some(a) = c.address {
                obj.insert("code_line_address".into(), json!(a));
            }
            if let Some(t) = &c.time {
                obj.insert("code_line_time".into(), json!(t));
            }
        }
        if let Some(f) = &a.fields {
            obj.insert("fields".into(), json!(f));
        }
        if let Some(ch) = &d.change {
            obj.insert("bits_turned_on".into(), json!(ch.turned_on));
            obj.insert("bits_turned_off".into(), json!(ch.turned_off));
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
