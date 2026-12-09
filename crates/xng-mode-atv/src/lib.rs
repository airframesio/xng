//! Analog video receiver: PAL / NTSC composite video on an FM (or AM)
//! carrier, as sent by analog FPV drone video transmitters on 5.8 GHz and
//! 1.2 / 1.3 / 2.4 / 3.3 GHz.
//!
//! [`AtvDecoder`] takes the whole capture, tuned to the transmitter, and
//! reports when it locks to a video signal (which system, line and field
//! rate, interlace, color, sync polarity, signal-to-noise ratio, FM
//! deviation), keeps reporting while it holds, and hands out the pictures.
//!
//! * [`standard`]: PAL and NTSC timing.
//! * [`decoder`]: the receiver.
//! * [`channels`]: names of the FPV channels (band and number).
//! * [`modulate`]: a synthetic transmitter for tests and benchmarks.
//!
//! Written from the television standards (ITU-R BT.470 / BT.1700, SMPTE
//! 170M). No code from other decoders; see PROVENANCE.md.

pub mod channels;
pub mod decoder;
pub mod dsp;
pub mod modulate;
pub mod standard;

pub use decoder::{AtvConfig, AtvDecoder, AtvEvent, Demod, VideoFrame, VideoReport, MIN_SAMPLE_RATE, STATUS_INTERVAL_S};
pub use standard::Standard;

use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// `protocol` of the drone messages this mode emits.
pub const PROTOCOL: &str = "analog-video";

/// The dashboard path that shows the live picture of the carrier at
/// `frequency_hz`.
pub fn video_url(frequency_hz: u64) -> String {
    format!("/video?f={frequency_hz}")
}

/// Normalize a receiver event into an xng drone message (`protocol`
/// `analog-video`; `kind` `video_lock`, `status` or `video_lost`). The
/// entity is the tuned carrier: `details.id` is its frequency in Hz.
/// Pictures are not messages; they go to the live view.
pub fn to_message(ev: &AtvEvent, frequency_hz: u64, source: Provenance) -> Option<Message> {
    let (kind, report, status) = match ev {
        AtvEvent::Lock(r) => ("video_lock", r, "video"),
        AtvEvent::Status(r) => ("status", r, "video"),
        AtvEvent::Lost(r) => ("video_lost", r, "lost"),
        AtvEvent::Frame(_) => return None,
    };
    let mut details = serde_json::to_value(report).ok()?;
    let map = details.as_object_mut()?;
    let mhz = frequency_hz as f64 / 1e6;
    let channel = channels::nearest(frequency_hz, 3_000_000);
    let mut description = format!(
        "{} {} analog video, {mhz:.1} MHz",
        report.standard.as_str().to_uppercase(),
        if report.color { "color" } else { "black and white" },
    );
    if let Some(c) = channel {
        description.push_str(&format!(" ({})", c.label()));
        map.insert("band".into(), c.band.into());
        map.insert("channel".into(), c.channel.into());
        map.insert("channel_label".into(), c.label().into());
    }
    map.insert("id".into(), frequency_hz.to_string().into());
    map.insert("transport".into(), format!("{}_video", report.demod.as_str()).into());
    map.insert("status".into(), status.into());
    map.insert("description".into(), description.into());
    map.insert("confidence".into(), report.lock.into());
    map.insert("video_url".into(), video_url(frequency_hz).into());
    Some(Message {
        mode: Mode::AnalogVideo,
        timestamp: chrono::Utc::now(),
        frequency_hz,
        signal: SignalQuality {
            rssi_db: Some(report.level_dbfs),
            snr_db: Some(report.snr_db),
            ..Default::default()
        },
        decode: DecodeQuality {
            crc_ok: true,
            fec_corrected: None,
            errors: None,
        },
        body: MessageBody::Drone {
            protocol: PROTOCOL.to_string(),
            kind: kind.to_string(),
            details,
        },
        raw: None,
        source,
    })
}
