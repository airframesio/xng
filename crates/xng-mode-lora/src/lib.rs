//! Native LoRa receiver with Meshtastic, MeshCore and FANET packet decoding.
//!
//! ```text
//! capture IQ → [Ddc] (mix + decimate to 2 × BW)
//!            → [demod::Demodulator] per spreading factor (preamble, sync
//!               word, carrier/timing estimate, FFT dechirp)
//!            → [coding] (Gray, deinterleave, Hamming, dewhiten, CRC)
//!            → LoRa payload → [meshtastic] / [meshcore] / [fanet] by sync word
//!            → xng_types::Message
//! ```
//!
//! LoRa itself is a Semtech physical layer; the coding steps follow the
//! published reverse engineering (see PROVENANCE.md). Meshtastic uses sync
//! word 0x2B, MeshCore the "private" 0x12 and FANET 0xF1; that picks the
//! packet parser.

pub mod coding;
pub mod demod;
pub mod fanet;
pub mod fanet_adsl;
pub mod meshcore;
pub mod meshtastic;
mod meshtastic_tables;
pub mod modulate;
pub mod pb;

use chrono::Utc;
use num_complex::Complex;
use serde_json::json;
use std::sync::OnceLock;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// Widest supported LoRa channel (500 kHz) at two samples per chip.
pub const CHANNEL_RATE: f64 = 1_000_000.0;
/// Widest one-sided passband (500 kHz BW).
pub const CHANNEL_PASSBAND_HZ: f64 = 250_000.0;

/// Radio settings for one LoRa channel.
#[derive(Debug, Clone, PartialEq)]
pub struct Preset {
    pub name: String,
    /// Spreading factors to listen for at once (each costs one FFT per symbol).
    pub sfs: Vec<u8>,
    pub bw_hz: f64,
}

/// Session-wide LoRa settings, set once from the command line.
#[derive(Debug, Clone, Default)]
pub struct LoraConfig {
    /// Preset name (Meshtastic `LongFast` ..., or `meshcore-us`, `meshcore-eu`,
    /// `meshcore-anz`), applied to every channel. `None`: by mode/frequency.
    pub preset: Option<String>,
    /// Spreading factor override(s).
    pub sfs: Vec<u8>,
    /// Bandwidth override, Hz.
    pub bw_hz: Option<f64>,
    /// Extra Meshtastic channels: (name, PSK bytes).
    pub meshtastic_channels: Vec<(String, Vec<u8>)>,
    /// Extra MeshCore channels.
    pub meshcore_channels: Vec<meshcore::Channel>,
}

static CONFIG: OnceLock<LoraConfig> = OnceLock::new();

/// Install the session config (first call wins).
pub fn set_config(c: LoraConfig) {
    let _ = CONFIG.set(c);
}

pub fn config() -> LoraConfig {
    CONFIG.get().cloned().unwrap_or_default()
}

/// Parse a `--meshtastic-key NAME=BASE64` value.
pub fn parse_meshtastic_key(s: &str) -> Result<(String, Vec<u8>), String> {
    use base64::Engine;
    let (name, key) = s.split_once('=').ok_or("expected NAME=BASE64KEY")?;
    let k = base64::engine::general_purpose::STANDARD
        .decode(key.trim())
        .map_err(|e| format!("bad base64 key: {e}"))?;
    meshtastic::Channel::new(name, &k).ok_or("key must be 1, 16 or 32 bytes")?;
    Ok((name.to_string(), k))
}

/// Parse a `--meshcore-channel` value: `#name` (hashtag) or `NAME=BASE64`.
pub fn parse_meshcore_channel(s: &str) -> Result<meshcore::Channel, String> {
    if let Some((name, key)) = s.split_once('=') {
        meshcore::Channel::from_base64(name, key)
            .ok_or_else(|| "key must be 16 or 32 bytes of base64".to_string())
    } else if s.starts_with('#') {
        Ok(meshcore::Channel::hashtag(s))
    } else {
        Err("expected #name or NAME=BASE64KEY".into())
    }
}

/// Look up a named preset.
pub fn named_preset(name: &str) -> Option<Preset> {
    let mut lower = name.to_ascii_lowercase();
    // The app spells it out; the firmware's channel name is LongMod.
    if lower == "longmoderate" {
        lower = "longmod".into();
    }
    if let Some((n, sf, bw, _)) = meshtastic::PRESETS
        .iter()
        .find(|(n, ..)| n.to_ascii_lowercase() == lower)
    {
        return Some(Preset {
            name: n.to_string(),
            sfs: vec![*sf],
            bw_hz: *bw,
        });
    }
    let mc = |n: &str, sfs: &[u8]| {
        Some(Preset {
            name: n.into(),
            sfs: sfs.to_vec(),
            bw_hz: 62_500.0,
        })
    };
    match lower.as_str() {
        "meshcore-us" | "meshcore-usa" => mc("meshcore-us", &[7]),
        "meshcore-eu" | "meshcore-uk" => mc("meshcore-eu", &[7, 8]),
        "meshcore-anz" | "meshcore-au" | "meshcore-nz" => mc("meshcore-anz", &[7]),
        // FANET zones: always SF7; the bandwidth follows the region.
        "fanet" | "fanet-eu" | "fanet-eu868" | "fanet-in866" => fanet_preset("fanet-eu", 250_000.0),
        "fanet-us" | "fanet-us920" | "fanet-au" | "fanet-au920" => {
            fanet_preset("fanet-us", 500_000.0)
        }
        "fanet-as" | "fanet-as920" | "fanet-kr" | "fanet-kr923" | "fanet-il" | "fanet-il918" => {
            fanet_preset("fanet-as", 125_000.0)
        }
        _ => None,
    }
}

fn fanet_preset(name: &str, bw_hz: f64) -> Option<Preset> {
    Some(Preset {
        name: name.into(),
        sfs: vec![7],
        bw_hz,
    })
}

/// FANET frequencies by zone, Hz: Europe (default), India, the Americas /
/// Australia / New Zealand, Korea / Asia, Israel.
pub const FANET_EU_HZ: f64 = 868_200_000.0;
pub const FANET_IN_HZ: f64 = 866_200_000.0;
pub const FANET_US_HZ: f64 = 920_800_000.0;
pub const FANET_AS_HZ: f64 = 923_200_000.0;
pub const FANET_IL_HZ: f64 = 918_500_000.0;

/// FANET preset for a carrier: the zone whose frequency is nearest
/// (250 kHz in the 863 to 870 MHz band, 500 kHz at 920.8 MHz, 125 kHz at
/// 923.2 and 918.5 MHz).
pub fn fanet_preset_for(carrier_hz: f64) -> Preset {
    let zones = [
        (FANET_EU_HZ, "fanet-eu"),
        (FANET_IN_HZ, "fanet-eu"),
        (FANET_US_HZ, "fanet-us"),
        (FANET_AS_HZ, "fanet-as"),
        (FANET_IL_HZ, "fanet-as"),
    ];
    let (_, name) = zones
        .iter()
        .min_by(|a, b| (a.0 - carrier_hz).abs().total_cmp(&(b.0 - carrier_hz).abs()))
        .unwrap();
    named_preset(name).unwrap()
}

/// Preset for a channel: the configured one, else the mode's default
/// (Meshtastic LongFast; MeshCore's narrow 62.5 kHz settings, listening on
/// SF7 and SF8 in the EU band where both are in use).
pub fn preset_for(mode: Mode, carrier_hz: f64, cfg: &LoraConfig) -> Preset {
    let mut p = cfg
        .preset
        .as_deref()
        .and_then(named_preset)
        .unwrap_or_else(|| match mode {
            Mode::MeshCore => {
                if (863e6..=870e6).contains(&carrier_hz) {
                    named_preset("meshcore-eu").unwrap()
                } else {
                    named_preset("meshcore-us").unwrap()
                }
            }
            Mode::Fanet => fanet_preset_for(carrier_hz),
            _ => named_preset("LongFast").unwrap(),
        });
    if !cfg.sfs.is_empty() {
        p.sfs = cfg.sfs.clone();
    }
    if let Some(bw) = cfg.bw_hz {
        p.bw_hz = bw;
    }
    p
}

/// One-sided bandwidth a channel on `carrier_hz` occupies with the session's
/// preset: the chirp band (BW / 2). The decoder's own filter adds a margin
/// for carrier offset beyond that, and a capture of exactly 2 x BW needs none.
pub fn capture_passband_hz(mode: Mode, carrier_hz: f64) -> f64 {
    preset_for(mode, carrier_hz, &config()).bw_hz / 2.0
}

/// FANET decoder for an ADS-L channel that is also a FANET channel (868.2 MHz
/// in Europe, 920.8 MHz in the Americas and Australia): SF7 at 250 or 500 kHz.
/// `None` when `carrier_hz` is not a FANET frequency.
pub fn fanet_decoder(
    input_rate: f64,
    freq_offset_hz: f64,
    carrier_hz: f64,
) -> Option<Result<LoraChannelDecoder, String>> {
    let bw_hz = fanet::channel_for(carrier_hz)?;
    let preset = Preset {
        name: if bw_hz > 300e3 { "fanet-us" } else { "fanet-eu" }.into(),
        sfs: vec![fanet::SF],
        bw_hz,
    };
    Some(LoraChannelDecoder::with_preset(
        Mode::AdsL,
        input_rate,
        freq_offset_hz,
        carrier_hz,
        preset,
        &config(),
    ))
}

/// A frame with its decoded packet.
#[derive(Debug, Clone)]
pub struct MeshFrame {
    pub lora: demod::LoraFrame,
    pub mode: Mode,
    pub kind: String,
    pub details: serde_json::Value,
    /// For a FANET frame from a device that flies as a UAV: the detection
    /// in the common drone schema (`xng_types::drone`), as `(kind, details)`.
    pub drone: Option<(String, serde_json::Value)>,
}

/// Decodes one LoRa channel out of a wideband capture.
pub struct LoraChannelDecoder {
    ddc: Option<Ddc>,
    demods: Vec<demod::Demodulator>,
    buf: Vec<Complex<f32>>,
    mode: Mode,
    preset: Preset,
    mt_channels: Vec<meshtastic::Channel>,
    mc_channels: Vec<meshcore::Channel>,
    /// Frames whose payload CRC failed (counted, not emitted).
    pub crc_failures: u64,
    fanet: FanetDrones,
}

/// Most FANET devices to remember per channel.
const FANET_MEMORY: usize = 4096;

/// Which FANET devices fly as UAVs, and what they call themselves.
#[derive(Default)]
struct FanetDrones {
    /// Names heard, by address, to label a UAV whose name frame came before
    /// or after its position.
    names: std::collections::HashMap<String, String>,
    /// Addresses that have reported aircraft type UAV.
    uavs: std::collections::HashSet<String>,
}

impl FanetDrones {
    /// Drone detection for a FANET frame: tracking with aircraft type UAV,
    /// or the name or ground state of a device already seen flying as one.
    fn drone(&mut self, kind: &str, d: &serde_json::Value) -> Option<(String, serde_json::Value)> {
        use xng_types::drone as key;
        let addr = d.get("address")?.as_str()?.to_string();
        if kind == "name" {
            let name = d.get("name")?.as_str()?.to_string();
            if !name.is_empty() && (self.names.len() < FANET_MEMORY || self.names.contains_key(&addr)) {
                self.names.insert(addr.clone(), name);
            }
        }
        let is_uav = kind == "tracking" && d.get("aircraft_type_id").and_then(|v| v.as_u64()) == Some(7);
        if is_uav && self.uavs.len() < FANET_MEMORY {
            self.uavs.insert(addr.clone());
        }
        if !self.uavs.contains(&addr) || d.get("error").is_some() {
            return None;
        }
        let mut o = serde_json::Map::new();
        o.insert(key::ID.into(), json!(addr));
        o.insert(key::TRANSPORT.into(), json!("lora"));
        o.insert(key::UA_TYPE.into(), json!("uav"));
        if let Some(n) = self.names.get(&addr) {
            o.insert(key::DESCRIPTION.into(), json!(n));
        }
        if let Some(m) = d.get("manufacturer") {
            o.insert("manufacturer".into(), m.clone());
        }
        let num = |k: &str| d.get(k).and_then(|v| v.as_f64());
        let placed = d.get("position_valid").is_none();
        match kind {
            // The type changed: the device no longer flies as a UAV.
            "tracking" if !is_uav => {
                self.uavs.remove(&addr);
                return None;
            }
            "tracking" => {
                o.insert(key::STATUS.into(), json!("airborne"));
                if let (true, Some(lat), Some(lon)) = (placed, num("lat"), num("lon")) {
                    o.insert(key::LAT.into(), json!(lat));
                    o.insert(key::LON.into(), json!(lon));
                }
                // FANET altitude is GPS height above mean sea level; 0 is
                // what a device without one sends.
                if let Some(a) = num("alt_m").filter(|a| *a > 0.0) {
                    o.insert("alt_msl_m".into(), json!(a));
                }
                if let Some(a) = num("alt_qne_m") {
                    o.insert(key::ALT_BARO_M.into(), json!(a));
                }
                if let Some(v) = num("speed_kmh") {
                    o.insert(key::SPEED_MPS.into(), json!((v / 3.6 * 10.0).round() / 10.0));
                }
                if let Some(v) = num("climb_ms") {
                    o.insert(key::VSPEED_MPS.into(), json!(v));
                }
                if let Some(v) = num("heading_deg") {
                    o.insert(key::TRACK_DEG.into(), json!(v));
                }
                if let Some(v) = d.get("online_tracking") {
                    o.insert("online_tracking".into(), v.clone());
                }
            }
            "ground_tracking" => {
                o.insert(key::STATUS.into(), json!("ground"));
                if let (true, Some(lat), Some(lon)) = (placed, num("lat"), num("lon")) {
                    o.insert(key::LAT.into(), json!(lat));
                    o.insert(key::LON.into(), json!(lon));
                }
                o.insert(key::EMERGENCY.into(), json!(d.get("distress").is_some()));
            }
            "name" => {}
            "hw_info" => {
                for k in ["device_type", "firmware_build", "icao"] {
                    if let Some(v) = d.get(k) {
                        o.insert(k.into(), v.clone());
                    }
                }
            }
            _ => return None,
        }
        Some((kind.to_string(), serde_json::Value::Object(o)))
    }
}

/// How a LoRa radio that demodulates by itself (an SX1262 on an xng-mini
/// board) received a packet whose payload CRC it has checked.
#[derive(Debug, Clone, Copy)]
pub struct RadioPacket {
    /// Meshtastic, MeshCore or FANET.
    pub mode: Mode,
    pub sf: u8,
    pub bw_hz: f64,
    pub snr_db: f32,
}

/// Decodes such packets as if xng had received them.
pub struct RadioPackets {
    fanet: FanetDrones,
    mt_channels: Vec<meshtastic::Channel>,
    mc_channels: Vec<meshcore::Channel>,
}

impl RadioPackets {
    /// `cfg` supplies the keys of private channels.
    pub fn new(cfg: &LoraConfig) -> Self {
        let (mt_channels, mc_channels) = mesh_channels(cfg);
        Self { fanet: Default::default(), mt_channels, mc_channels }
    }

    /// `None` when the packet is not one of its mode.
    pub fn decode(&mut self, how: RadioPacket, payload: Vec<u8>) -> Option<MeshFrame> {
        let (sync_word, (kind, mut details)) = match how.mode {
            Mode::Fanet => (fanet::SYNC_WORD, fanet::decode(&payload).map(|d| (d.kind, d.details))?),
            Mode::Meshtastic => {
                (meshtastic::SYNC_WORD, meshtastic::decode(&payload, &self.mt_channels).map(|d| (d.kind, d.details))?)
            }
            Mode::MeshCore => {
                (meshcore::SYNC_WORD, meshcore::decode(&payload, &self.mc_channels).map(|d| (d.kind, d.details))?)
            }
            _ => return None,
        };
        let drone = if how.mode == Mode::Fanet { self.fanet.drone(&kind, &details) } else { None };
        // What the radio was set to and its SNR; it does not report the rest
        // of what xng's own demodulator adds here.
        if let Some(obj) = details.as_object_mut() {
            obj.insert(
                "lora".into(),
                json!({
                    "sf": how.sf,
                    "bw_khz": how.bw_hz / 1000.0,
                    "snr_db": (how.snr_db as f64 * 10.0).round() / 10.0,
                }),
            );
        }
        Some(MeshFrame {
            lora: demod::LoraFrame {
                sf: how.sf,
                bw_hz: how.bw_hz,
                cr: 0,
                ldro: false,
                sync_word,
                payload,
                crc_ok: Some(true),
                snr_db: how.snr_db,
                cfo_hz: 0.0,
                corrected_bits: 0,
            },
            mode: how.mode,
            kind,
            details,
            drone,
        })
    }
}

/// The channels to try to decrypt with: the public ones and the configured.
fn mesh_channels(cfg: &LoraConfig) -> (Vec<meshtastic::Channel>, Vec<meshcore::Channel>) {
    let mut mt = meshtastic::default_channels();
    mt.extend(cfg.meshtastic_channels.iter().filter_map(|(n, k)| meshtastic::Channel::new(n, k)));
    let mut mc = vec![meshcore::Channel::public()];
    mc.extend(cfg.meshcore_channels.iter().cloned());
    (mt, mc)
}

impl LoraChannelDecoder {
    pub fn new(
        mode: Mode,
        input_rate: f64,
        freq_offset_hz: f64,
        carrier_hz: f64,
    ) -> Result<Self, String> {
        let cfg = config();
        let preset = preset_for(mode, carrier_hz, &cfg);
        Self::with_preset(mode, input_rate, freq_offset_hz, carrier_hz, preset, &cfg)
    }

    pub fn with_preset(
        mode: Mode,
        input_rate: f64,
        freq_offset_hz: f64,
        carrier_hz: f64,
        preset: Preset,
        cfg: &LoraConfig,
    ) -> Result<Self, String> {
        let rate = preset.bw_hz * demod::OVERSAMPLE as f64;
        // Pass the chirp band plus a small margin for carrier offset. A
        // capture already at 2 x BW goes through the filter too: the
        // demodulator works at one sample per chip, and noise from the outer
        // half of the capture would fold onto the chirps (3 dB).
        let ddc = Some(Ddc::new(
            input_rate,
            rate,
            freq_offset_hz,
            preset.bw_hz * 0.55,
        )?);
        let demods = preset
            .sfs
            .iter()
            .map(|&sf| {
                if !(7..=12).contains(&sf) {
                    return Err(format!("spreading factor {sf} not supported (7..12)"));
                }
                Ok(demod::Demodulator::new(demod::RxParams {
                    sf,
                    bw_hz: preset.bw_hz,
                    carrier_hz,
                    ldro: None,
                }))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let (mt_channels, mc_channels) = mesh_channels(cfg);
        Ok(Self {
            ddc,
            demods,
            buf: Vec::new(),
            mode,
            preset,
            mt_channels,
            mc_channels,
            crc_failures: 0,
            fanet: Default::default(),
        })
    }

    pub fn preset(&self) -> &Preset {
        &self.preset
    }

    /// The session's mode (frames are labeled by their own sync word).
    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn channel_rate(&self) -> f64 {
        self.preset.bw_hz * demod::OVERSAMPLE as f64
    }

    pub fn level_dbfs(&self) -> f32 {
        self.demods
            .first()
            .map(|d| d.level_dbfs())
            .unwrap_or(-100.0)
    }

    /// Decode a LoRa payload by its sync word. Every network is decoded
    /// whatever the session's mode; other sync words (LoRaWAN, private
    /// networks) are dropped.
    pub fn decode_payload(&self, f: demod::LoraFrame) -> Option<MeshFrame> {
        let mode = match f.sync_word {
            meshtastic::SYNC_WORD => Mode::Meshtastic,
            meshcore::SYNC_WORD => Mode::MeshCore,
            // An ADS-L channel on a FANET frequency reports FANET as ADS-L
            // traffic; everywhere else it is its own mode.
            fanet::SYNC_WORD if self.mode == Mode::AdsL => Mode::AdsL,
            fanet::SYNC_WORD => Mode::Fanet,
            _ => return None,
        };
        let (kind, mut details) = match mode {
            Mode::AdsL => {
                let d = fanet_adsl::decode(&f.payload)?;
                (d.kind, d.details)
            }
            Mode::MeshCore => {
                let d = meshcore::decode(&f.payload, &self.mc_channels)?;
                (d.kind, d.details)
            }
            Mode::Fanet => {
                // FANET always sends a payload CRC; a frame without one is
                // another network on the same sync word.
                if f.crc_ok != Some(true) {
                    return None;
                }
                let d = fanet::decode(&f.payload)?;
                (d.kind, d.details)
            }
            _ => {
                let d = meshtastic::decode(&f.payload, &self.mt_channels)?;
                (d.kind, d.details)
            }
        };
        if let Some(o) = details.as_object_mut() {
            o.insert(
                "lora".into(),
                json!({
                    "sf": f.sf,
                    "bw_khz": f.bw_hz / 1e3,
                    "cr": format!("4/{}", 4 + f.cr),
                    "sync_word": format!("0x{:02x}", f.sync_word),
                    "preset": self.preset.name,
                    "snr_db": (f.snr_db as f64 * 10.0).round() / 10.0,
                    "cfo_hz": f.cfo_hz.round(),
                }),
            );
        }
        Some(MeshFrame {
            lora: f,
            mode,
            kind,
            details,
            drone: None,
        })
    }

    /// Feed capture IQ; returns every frame whose CRC verifies.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<MeshFrame> {
        let channel: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                self.buf.clear();
                ddc.process(input, &mut self.buf);
                &self.buf
            }
            None => input,
        };
        let mut frames = Vec::new();
        for d in &mut self.demods {
            frames.extend(d.process(channel));
        }
        let mut out = Vec::new();
        for f in frames {
            if f.crc_ok == Some(false) {
                self.crc_failures += 1;
                continue;
            }
            if let Some(mut m) = self.decode_payload(f) {
                if m.mode == Mode::Fanet {
                    m.drone = self.fanet.drone(&m.kind, &m.details);
                }
                out.push(m);
            }
        }
        out
    }
}

/// The drone detection a frame carries, if any, as its own message in the
/// common drone schema (FANET UAV trackers today).
pub fn to_drone_message(
    f: &MeshFrame,
    frequency_hz: u64,
    level_dbfs: f32,
    source: Provenance,
) -> Option<Message> {
    let (kind, details) = f.drone.clone()?;
    let mut m = to_message(f, frequency_hz, level_dbfs, source);
    m.body = MessageBody::Drone {
        protocol: "fanet".into(),
        kind,
        details,
    };
    m.raw = None;
    Some(m)
}

/// Convert a decoded frame into the normalized message model.
pub fn to_message(
    f: &MeshFrame,
    frequency_hz: u64,
    level_dbfs: f32,
    source: Provenance,
) -> Message {
    let body = match f.mode {
        Mode::AdsL => MessageBody::AdsL {
            kind: f.kind.clone(),
            details: f.details.clone(),
        },
        Mode::MeshCore => MessageBody::MeshCore {
            kind: f.kind.clone(),
            details: f.details.clone(),
        },
        Mode::Fanet => MessageBody::Fanet {
            kind: f.kind.clone(),
            details: f.details.clone(),
        },
        _ => MessageBody::Meshtastic {
            kind: f.kind.clone(),
            details: f.details.clone(),
        },
    };
    Message {
        mode: f.mode,
        timestamp: Utc::now(),
        frequency_hz,
        signal: SignalQuality {
            rssi_db: Some(level_dbfs),
            snr_db: Some(f.lora.snr_db),
            freq_skew_hz: Some(f.lora.cfo_hz),
            ..Default::default()
        },
        decode: DecodeQuality {
            // A frame sent without a payload CRC is not a verified one.
            crc_ok: f.lora.crc_ok == Some(true),
            fec_corrected: Some(f.lora.corrected_bits),
            errors: None,
        },
        body,
        raw: Some(f.lora.payload.clone()),
        source,
    }
}
