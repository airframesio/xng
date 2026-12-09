//! Encrypted drone link detection.
//!
//! Most drone control and video links are encrypted or proprietary, so they
//! cannot be decoded the way Remote ID can. They can still be *detected*:
//! every link family has a recognisable shape on air. This mode watches the
//! whole capture and reports the links it finds, from signal characteristics
//! alone and without reading any content:
//!
//! * [`features`]: a whole-capture burst extractor (STFT energy detector,
//!   burst segmentation, OFDM cyclic-prefix test). Usable as a library; the
//!   RF fingerprinting mode shares its [`features::BurstFeatures`] fields.
//! * [`classify`]: groups bursts into emitters and names the family from
//!   bandwidth, airtime, packet clock, hop set and OFDM numerology.
//! * [`modulate`]: synthetic link signals for loopback tests and the
//!   benchmark in `bench/dronelink`.
//!
//! What it finds: DJI OcuSync-type OFDM (15 kHz subcarrier spacing in the
//! 2.4/5.2/5.8 GHz bands), ExpressLRS (every published packet rate, 2.4 GHz
//! and 868/915 MHz), TBS Crossfire, FrSky ACCST, FlySky AFHDS, Spektrum
//! DSMX, other frequency-hopping control links (`fhss-control`,
//! `lora-control`) and other wideband OFDM video (`ofdm-video`). Wi-Fi and
//! Bluetooth are recognised and left out.
//!
//! Receive only. Written from public protocol descriptions; no code from any
//! other detector (see PROVENANCE.md).

pub mod classify;
pub mod features;
pub mod modulate;

use classify::{LinkReport, LinkTracker, StatusReport, TrackerConfig};
use features::{BurstExtractor, BurstFeatures, ExtractorConfig};
use num_complex::Complex;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// Lowest capture rate the mode accepts. Narrow hoppers are visible from
/// here; wideband OFDM is only measured properly from about 10 MS/s.
pub const MIN_SAMPLE_RATE: f64 = 250_000.0;

#[derive(Debug, Clone, PartialEq)]
pub enum LinkEvent {
    /// A confirmed link, repeated every evaluation while it lasts.
    Link(LinkReport),
    /// Periodic capture summary.
    Status(StatusReport),
}

/// Detects drone links in one capture (the whole capture, like ADS-B).
pub struct DroneLinkDecoder {
    extractor: BurstExtractor,
    tracker: LinkTracker,
}

impl DroneLinkDecoder {
    /// `sample_rate` = capture rate, `center_hz` = capture centre frequency.
    pub fn new(sample_rate: f64, center_hz: u64) -> Result<Self, String> {
        Self::with_config(sample_rate, center_hz, ExtractorConfig::default(), TrackerConfig::default())
    }

    pub fn with_config(
        sample_rate: f64,
        center_hz: u64,
        ex: ExtractorConfig,
        tr: TrackerConfig,
    ) -> Result<Self, String> {
        let extractor = BurstExtractor::with_config(sample_rate, ex)?;
        let tracker = LinkTracker::new(center_hz, sample_rate, extractor.hop_s(), tr);
        Ok(Self { extractor, tracker })
    }

    pub fn level_dbfs(&self) -> f32 {
        self.extractor.level_dbfs()
    }

    /// The capture rate the decoder was built for, Hz.
    pub fn sample_rate(&self) -> f64 {
        self.extractor.rate()
    }

    /// Feed capture IQ; returns link and status reports.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<LinkEvent> {
        self.process_with_bursts(input, None)
    }

    /// As [`process`](Self::process), also appending every burst to
    /// `bursts_out` (benchmarks, tests and the fingerprinting mode).
    pub fn process_with_bursts(
        &mut self,
        input: &[Complex<f32>],
        mut bursts_out: Option<&mut Vec<BurstFeatures>>,
    ) -> Vec<LinkEvent> {
        // In slices, so the classifier's clock keeps up with long inputs.
        let step = (self.extractor.rate() * 0.05) as usize + 1;
        let mut ev = Vec::new();
        for chunk in input.chunks(step) {
            for b in self.extractor.process(chunk) {
                if let Some(out) = bursts_out.as_deref_mut() {
                    out.push(b.clone());
                }
                self.tracker.push(b);
            }
            let (links, status) = self.tracker.advance(
                self.extractor.now_s(),
                self.extractor.noise_floor_db(),
                self.extractor.level_dbfs(),
            );
            ev.extend(links.into_iter().map(LinkEvent::Link));
            ev.extend(status.map(LinkEvent::Status));
        }
        ev
    }

    /// Close open bursts and run a last evaluation at end of stream.
    pub fn finish(&mut self, mut bursts_out: Option<&mut Vec<BurstFeatures>>) -> Vec<LinkEvent> {
        for b in self.extractor.finish() {
            if let Some(out) = bursts_out.as_deref_mut() {
                out.push(b.clone());
            }
            self.tracker.push(b);
        }
        self.tracker.flush(self.extractor.now_s()).into_iter().map(LinkEvent::Link).collect()
    }
}

/// Readable name of a link family.
pub fn family_name(family: &str) -> &'static str {
    match family {
        classify::family::DJI_OCUSYNC => "DJI OcuSync",
        classify::family::DJI_LIGHTBRIDGE => "DJI Lightbridge",
        classify::family::WIFI => "Wi-Fi drone link",
        classify::family::YUNEEC => "Yuneec control link",
        classify::family::ELRS => "ExpressLRS",
        classify::family::CROSSFIRE => "TBS Crossfire",
        classify::family::FRSKY => "FrSky",
        classify::family::FLYSKY => "FlySky",
        classify::family::SPEKTRUM => "Spektrum",
        classify::family::OFDM_VIDEO => "OFDM video link",
        classify::family::LORA_CONTROL => "LoRa hopping control link",
        _ => "Hopping control link",
    }
}

/// Normalize an event into an xng message.
///
/// Links use the shared drone body (`xng_types::drone`): `protocol` is the
/// link family, `kind` is `rf_link`, and `details` carries the `id`,
/// `description` and `confidence` every drone source shares plus the link
/// measurements. A status report has no `id`, so it is logged but makes no
/// drone entity.
pub fn to_message(ev: &LinkEvent, capture_hz: u64, source: Provenance) -> Message {
    let (protocol, kind, details, freq, signal) = match ev {
        LinkEvent::Link(r) => {
            let mut d = serde_json::to_value(r).unwrap_or(serde_json::Value::Null);
            if let Some(o) = d.as_object_mut() {
                let what = match &r.variant {
                    Some(v) => format!("{} ({v})", family_name(&r.family)),
                    None => family_name(&r.family).to_string(),
                };
                o.insert(
                    "description".into(),
                    serde_json::json!(format!("{what}, encrypted or proprietary link detected by its signal")),
                );
                o.remove("family");
            }
            (
                r.family.clone(),
                "rf_link",
                d,
                r.center_hz,
                SignalQuality { rssi_db: Some(r.power_db as f32), snr_db: Some(r.snr_db as f32), ..Default::default() },
            )
        }
        LinkEvent::Status(s) => (
            "capture".to_string(),
            "status",
            serde_json::to_value(s).unwrap_or(serde_json::Value::Null),
            capture_hz,
            SignalQuality {
                rssi_db: Some(s.level_dbfs as f32),
                noise_db: Some(s.noise_floor_db as f32),
                ..Default::default()
            },
        ),
    };
    Message {
        mode: Mode::DroneLink,
        timestamp: chrono::Utc::now(),
        frequency_hz: freq,
        signal,
        decode: DecodeQuality { crc_ok: true, fec_corrected: None, errors: None },
        body: MessageBody::Drone { protocol, kind: kind.to_string(), details },
        raw: None,
        source,
    }
}
