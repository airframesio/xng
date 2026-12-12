//! Native ITC (Interoperable Train Control) decoder: the 220 MHz radio
//! network that carries Positive Train Control traffic for North American
//! railroads (base stations, locomotives, wayside interface units).
//!
//! * [`demod`]: pi/4-DQPSK bursts at 8 ksym/s (half rate, 16 kbit/s) and
//!   16 ksym/s (full rate, 32 kbit/s) in 25 kHz channels.
//! * [`link`], [`fec`]: unique word, convolutional header, RS(16,12)
//!   blocks with interleaving, CRC-16.
//! * [`packet`]: link packets: base beacon, time, control, wayside
//!   status, unicast.
//!
//! See docs/notes/ITC.md for sources and for what has and has not been
//! checked against real signals.

pub mod channels;
pub mod demod;
pub mod fec;
pub mod link;
pub mod modulate;
pub mod network;
pub mod packet;
pub mod wayside;

use chrono::Utc;
use num_complex::Complex;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

pub use demod::{BurstDemod, DemodBurst};
pub use link::{Burst, Header};
pub use packet::{Packet, WaysideTracker};

/// Internal sample rate: 12 samples per symbol at half rate, 6 at full
/// rate.
pub const CHANNEL_RATE: f64 = 96_000.0;
/// One-sided channel passband (25 kHz channels, full rate fills them).
pub const CHANNEL_PASSBAND_HZ: f64 = 11_500.0;
pub const HALF_RATE_SYMBOLS: f32 = 8_000.0;
pub const FULL_RATE_SYMBOLS: f32 = 16_000.0;

/// A decoded burst with its packet.
#[derive(Debug, Clone)]
pub struct ItcDecoded {
    pub burst: DemodBurst,
    /// "HR" (16 kbit/s) or "FR" (32 kbit/s).
    pub rate: &'static str,
    pub packet: Option<Packet>,
    /// For wayside status: whether the status bytes differ from the last
    /// ones heard from that wayside unit. `None` for the first.
    pub changed: Option<bool>,
    /// For wayside status: the indication bits read into named fields.
    pub reading: Option<wayside::Reading>,
    /// For unicast: the fragment this packet belongs to, as far as it has
    /// arrived. Complete on the packet that brought its last segment.
    pub fragment: Option<network::Fragment>,
}

impl ItcDecoded {
    pub fn crc_ok(&self) -> bool {
        self.burst.burst.crc_ok
    }
}

/// Decodes one ITC channel out of a wideband capture, at both data rates.
pub struct ItcChannelDecoder {
    ddc: Option<Ddc>,
    half: BurstDemod,
    full: BurstDemod,
    tracker: WaysideTracker,
    fragments: network::Reassembler,
    channel_buf: Vec<Complex<f32>>,
    level: f32,
}

impl ItcChannelDecoder {
    /// `input_rate` is any capture rate at or above 96 kHz;
    /// `freq_offset_hz` is the channel center relative to the capture
    /// center.
    pub fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        Self::with_book(input_rate, freq_offset_hz, wayside_book())
    }

    /// As [`Self::new`], with the wayside field lists given instead of
    /// read from the files the environment names.
    pub fn with_book(
        input_rate: f64,
        freq_offset_hz: f64,
        book: wayside::WaysideBook,
    ) -> Result<Self, String> {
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
            half: BurstDemod::new(12, HALF_RATE_SYMBOLS),
            full: BurstDemod::new(6, FULL_RATE_SYMBOLS),
            tracker: WaysideTracker::with_book(book),
            fragments: network::Reassembler::default(),
            channel_buf: Vec::new(),
            level: 0.0,
        })
    }

    /// Feed wideband IQ; returns every burst completed in this chunk whose
    /// header decoded, including those whose CRC failed.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<ItcDecoded> {
        let channel: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                self.channel_buf.clear();
                ddc.process(input, &mut self.channel_buf);
                &self.channel_buf
            }
            None => input,
        };
        if !channel.is_empty() {
            let p = channel.iter().map(|x| x.norm_sqr()).sum::<f32>() / channel.len() as f32;
            self.level += (p - self.level) * 0.1;
        }
        let mut out = Vec::new();
        for (rate, demod) in [("HR", &mut self.half), ("FR", &mut self.full)] {
            for burst in demod.process(channel) {
                let packet = burst.burst.crc_ok.then(|| Packet::parse(&burst.burst));
                let (changed, reading) = match &packet {
                    Some(Packet::Wayside(w)) => self.tracker.observe(w),
                    _ => (None, None),
                };
                let fragment = match &packet {
                    Some(Packet::Unicast(u)) => self.fragments.add(u),
                    _ => None,
                };
                out.push(ItcDecoded {
                    burst,
                    rate,
                    packet,
                    changed,
                    reading,
                    fragment,
                });
            }
        }
        out
    }

    /// Smoothed channel power in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-20).log10()
    }
}

/// Environment variable naming a file or directory of per-unit wayside
/// field lists (see [`wayside::WaysideBook`]).
pub const WAYSIDE_FILES_ENV: &str = "XNG_ITC_WAYSIDES";

/// The book named by [`WAYSIDE_FILES_ENV`], loaded once.
fn wayside_book() -> wayside::WaysideBook {
    static BOOK: std::sync::OnceLock<wayside::WaysideBook> = std::sync::OnceLock::new();
    BOOK.get_or_init(|| {
        std::env::var_os(WAYSIDE_FILES_ENV)
            .map(|p| wayside::WaysideBook::load(std::path::Path::new(&p)))
            .unwrap_or_default()
    })
    .clone()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// JSON details for a decoded burst.
pub fn details(d: &ItcDecoded) -> serde_json::Value {
    let b = &d.burst.burst;
    let mut v = serde_json::json!({
        "packet_type": format!("{:02X}", b.header.ptype),
        "packet_type_name": packet::type_name(b.header.ptype),
        "rate": d.rate,
        "bit_rate": if d.rate == "FR" { 32000 } else { 16000 },
        "length": b.header.length,
        "payload": hex(&b.payload),
        "corrected_bytes": b.corrected,
        "failed_blocks": b.failed_blocks,
        "sync_bit_errors": d.burst.uw_errors,
        "freq_offset_hz": d.burst.freq_offset_hz.round(),
    });
    let obj = v.as_object_mut().expect("object");
    if let Some(t) = b.trailer {
        // Present on the air; its meaning (most likely a truncated
        // authentication code) is not confirmed and it is not verified.
        obj.insert("trailer".into(), hex(&t).into());
    }
    if let Some(p) = &d.packet {
        p.fill_details(obj);
    }
    if d.burst.combined > 0 {
        // Decoded only after adding this many earlier failed repeats.
        obj.insert("combined_repeats".into(), d.burst.combined.into());
    }
    if let Some(r) = &d.reading {
        r.fill_details(obj);
    }
    if let Some(f) = &d.fragment {
        f.fill_details(obj);
    }
    if let Some(changed) = d.changed {
        obj.insert("changed".into(), changed.into());
    }
    v
}

/// Convert a decoded burst into the normalized message model.
pub fn to_message(d: &ItcDecoded, frequency_hz: u64, source: Provenance) -> Message {
    let b = &d.burst.burst;
    Message {
        mode: Mode::Itc,
        timestamp: Utc::now(),
        frequency_hz,
        signal: SignalQuality {
            rssi_db: Some(d.burst.level_dbfs),
            ..Default::default()
        },
        decode: DecodeQuality {
            crc_ok: b.crc_ok,
            fec_corrected: Some(b.corrected as u32),
            errors: Some(b.failed_blocks as u32),
        },
        body: MessageBody::Itc {
            kind: d.packet.as_ref().map_or("burst", |p| p.kind()).to_string(),
            details: details(d),
        },
        raw: Some(b.payload.clone()),
        source,
    }
}
