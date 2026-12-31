//! Decode session runtime: drives an IQ source through per-channel decoders
//! on a blocking thread, publishes normalized messages to the bus, and fans
//! out to the configured outputs on the tokio runtime.

use crate::bus::MessageBus;
use crate::outputs::console::{self, ConsoleFormat};
use crate::outputs::{acarsdec_json, jsonl};
use num_complex::Complex;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use xng_mode_acars::{AcarsChannelDecoder, AcarsMultiChannelDecoder};
use xng_mode_adsb::AdsbDecoder;
use xng_mode_aero::multi::AeroMultiChannelDecoder;
use xng_mode_aero::{AeroBurstDecoder, AeroChannelDecoder};
use xng_mode_ais::AisChannelDecoder;
use xng_mode_hfdl::HfdlChannelDecoder;
use xng_mode_iridium::{IridiumChannelDecoder, IridiumWidebandDecoder};
use xng_mode_stdc::multi::StdcMultiChannelDecoder;
use xng_mode_stdc::StdcChannelDecoder;
use xng_mode_vdl2::{Vdl2ChannelDecoder, Vdl2MultiChannelDecoder};
// New-mode decode cores (IQ demod + ChannelDecoder + to_message per crate).
use xng_mode_adsl::AdslChannelDecoder;
use xng_mode_droneid::DroneIdDecoder;
use xng_mode_bluetooth::{BleChannelDecoder, ClassicChannelDecoder};
use xng_mode_atcs::AtcsChannelDecoder;
use xng_mode_aprs::AprsChannelDecoder;
use xng_mode_dsc::DscChannelDecoder;
use xng_mode_eot::EotChannelDecoder;
use xng_mode_flex::FlexChannelDecoder;
use xng_mode_navtex::NavtexChannelDecoder;
use xng_mode_pocsag::PocsagChannelDecoder;
use xng_mode_vdes::VdesChannelDecoder;
use xng_mode_sarsat::SarsatChannelDecoder;
use xng_mode_sonde::SondeChannelDecoder;
use xng_mode_time::TimeChannelDecoder;
use xng_mode_ble5::Ble5ChannelDecoder;
use xng_mode_lora::LoraChannelDecoder;
use xng_mode_dme::DmeChannelDecoder;
use xng_mode_dronerf::DroneRfDecoder;
use xng_mode_dronelink::DroneLinkDecoder;
use xng_mode_navaid::{NavaidChannelDecoder, NavaidKind};
use xng_mode_rid_wifi::RidWifiSdrDecoder;
use xng_mode_uat::UatChannelDecoder;
use xng_sdr::{IqSource, SdrError};
use xng_types::{AppInfo, ChannelInfo, Message, MessageBody, Mode, Provenance, SdrInfo, StationIdentity};

#[derive(Clone)]
pub struct OutputConfig {
    /// Console format (always on).
    pub console: ConsoleFormat,
    pub jsonl: Option<PathBuf>,
    /// UDP targets (host:port): acarsdec JSON for ACARS, dumphfdl JSON for HFDL.
    pub udp: Vec<String>,
    /// dumphfdl-compatible HFDL feeder outputs (`--hfdl-output`).
    pub hfdl: Vec<crate::outputs::hfdl_output::HfdlSink>,
    /// Prometheus metrics listen address (host:port).
    pub metrics: Option<String>,
    /// SBS-1 (BaseStation, dump1090 port-30003 style) TCP server address.
    pub sbs: Option<String>,
    /// Beast binary TCP server address (Mode S, dump1090 port-30005 style).
    pub beast: Option<String>,
    /// UAT raw and JSON TCP server addresses (dump978-fa's ports 30978, 30979).
    pub uat_raw: Option<String>,
    pub uat_json: Option<String>,
    /// Keep converted positions (UAT, HFDL, ACARS) off the SBS and Beast
    /// outputs, so both carry only received Mode S.
    pub mode_s_only: bool,
    /// NMEA (AIVDM) TCP server address.
    pub nmea_tcp: Option<String>,
    /// NMEA (AIVDM) UDP push targets (host:port). Each gets every sentence,
    /// so one station can feed several AIS networks.
    pub nmea_udp: Vec<String>,
    /// Prefix NMEA output with a tag-block (`\s:<station>,c:<ts>*HH\`).
    pub nmea_tag_blocks: bool,
    /// GSMTAP/UDP target for Iridium GSM frames (Wireshark).
    pub gsmtap: Option<String>,
    /// Iridium satellite-name matching TLE source ("auto" or a path).
    pub iridium_satmap: Option<String>,
    /// Web dashboard listen address (live map + message stream).
    pub http: Option<String>,
    /// Remote Beast feed (host:port) shown on the web dashboard only.
    pub beast_in: Option<String>,
    /// Dashboard basemap (MapLibre style or raster).
    pub map: crate::outputs::map::MapConfig,
    /// MQTT broker URL (mqtt://[user:pass@]host[:port]).
    pub mqtt: Option<String>,
    /// MQTT topic prefix (messages publish to `<prefix>/<mode>`).
    pub mqtt_topic: String,
    /// ZMQ PUB endpoints; emits `[mode, json]` multipart frames. One shared
    /// PUB socket attaches to every endpoint (fan-out). Each binds by default
    /// (`tcp://…`/`ipc://…`); prefix `connect:` to connect instead.
    pub zmq: Vec<String>,
    /// Screens that show live figures (`--display`).
    pub display: Vec<crate::outputs::display::DisplayTarget>,
    /// Per-mode Airframes feed router (the feed gateway uplink, with the
    /// per-port native-format push as its fallback).
    pub airframes: Option<crate::outputs::airframes::AirframesRouter>,
    /// Own-ship MMSI: when set (with a station `receiver-pos`), an AIVDO Type 1
    /// position report is emitted periodically so chart plotters show the
    /// station (AIS-5c).
    pub own_ship_mmsi: Option<u32>,
    /// Airband audio outputs (recordings, UDP PCM, Icecast, scan stream, ATC
    /// feeder).
    pub airband: crate::airband::AirbandOutputs,
    /// Radiosonde tracking, history and uploads (`[outputs.sonde]`).
    pub sonde: crate::outputs::sonde::SondeOutputs,
}

pub struct SessionConfig {
    pub mode: Mode,
    pub center_hz: u64,
    pub channels_hz: Vec<u64>,
    pub station_ident: String,
    pub sdr: Option<SdrInfo>,
    pub outputs: OutputConfig,
    /// Receiver location (lat, lon) — enables ADS-B surface decode.
    pub receiver_pos: Option<(f64, f64)>,
    /// Airband channel settings (labels, squelch, modulation, ...). Ignored
    /// by every other mode.
    pub airband: crate::airband::AirbandConfig,
    /// ACARS label filter applied before messages reach the bus.
    pub label_filter: LabelFilter,
    /// AIS type/MMSI filter + rate downsample + content dedup (AIS-5h).
    pub ais_filter: AisFilter,
    /// Demod effort: Max scans every timing grid (file analysis);
    /// Live trims to a real-time budget for embedded hardware.
    pub demod_effort: DemodEffort,
    /// VDL2 CFO reject (ppm); `None` disables it (VDL2-7).
    pub max_ppm: Option<f64>,
    /// Radiosonde band scanning (sonde sessions only).
    pub sonde: crate::sonde_scan::SondeScanSettings,
    /// Analog FPV detection and band scanning (fpv sessions only).
    pub fpv: crate::fpv_scan::FpvSettings,
}

impl SessionConfig {
    /// The channels that are really decoded one by one: none for a sonde
    /// session that only scans, whose list is the plan it picks its band from.
    pub(crate) fn fixed_channels(&self) -> &[u64] {
        if self.mode == Mode::Sonde && self.sonde.scan && !self.sonde.channels_listed {
            &[]
        } else {
            &self.channels_hz
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DemodEffort {
    Live,
    #[default]
    Max,
}

impl std::str::FromStr for DemodEffort {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "live" => Ok(Self::Live),
            "max" => Ok(Self::Max),
            other => Err(format!("unknown effort {other:?} (live|max)")),
        }
    }
}

/// Keep/drop filter on the ACARS label. Non-ACARS messages always
/// pass. An empty filter passes everything.
#[derive(Clone, Default)]
pub struct LabelFilter {
    /// When non-empty, only these labels pass.
    pub include: Vec<String>,
    /// Labels dropped even if included.
    pub exclude: Vec<String>,
}

impl LabelFilter {
    pub fn allows(&self, msg: &Message) -> bool {
        let label = match &msg.body {
            xng_types::MessageBody::Acars(a) => &a.label,
            _ => return true,
        };
        if !self.include.is_empty() && !self.include.iter().any(|l| l == label) {
            return false;
        }
        !self.exclude.iter().any(|l| l == label)
    }
}

/// Output-side AIS shaping (AIS-5h): keep/drop by message type and MMSI,
/// rate-downsample dynamic position reports, and drop content-duplicate
/// re-reports. Non-AIS messages always pass. The static keep/drop lives here
/// (pure, testable); the time-stateful rate + dedup parts run in [`AisGate`].
#[derive(Clone, Default)]
pub struct AisFilter {
    /// When non-empty, only these AIS message types pass.
    pub include_types: Vec<u8>,
    /// Types dropped even if included.
    pub exclude_types: Vec<u8>,
    /// When non-empty, only these MMSIs pass.
    pub include_mmsi: Vec<u32>,
    /// MMSIs dropped even if included.
    pub exclude_mmsi: Vec<u32>,
    /// Minimum seconds between dynamic position reports per MMSI; `None` off.
    pub min_interval_s: Option<f64>,
    /// Drop a `(mmsi, content)` that repeats within this many seconds; `None` off.
    pub dedup_window_s: Option<f64>,
}

impl AisFilter {
    /// Static keep/drop on message type + MMSI (include-then-exclude). Non-AIS
    /// bodies always pass.
    pub fn allows(&self, msg: &Message) -> bool {
        let (mt, mmsi) = match &msg.body {
            MessageBody::Ais { msg_type, mmsi, .. } => (*msg_type, *mmsi),
            _ => return true,
        };
        if let Some(t) = mt {
            if !self.include_types.is_empty() && !self.include_types.contains(&t) {
                return false;
            }
            if self.exclude_types.contains(&t) {
                return false;
            }
        }
        if let Some(m) = mmsi {
            if !self.include_mmsi.is_empty() && !self.include_mmsi.contains(&m) {
                return false;
            }
            if self.exclude_mmsi.contains(&m) {
                return false;
            }
        }
        true
    }
}

/// Per-session time-stateful half of [`AisFilter`]: rate downsample + content
/// dedup. Keyed on MMSI / decoded content so it generalizes to the cross-mode
/// dedup (XM-5) later.
#[derive(Default)]
struct AisGate {
    /// MMSI → time (s) of the last *kept* dynamic position report.
    last_pos: std::collections::HashMap<u32, f64>,
    /// content hash → time (s) last seen.
    seen: std::collections::HashMap<u64, f64>,
    /// Messages since the last `seen` sweep, for amortized stale-entry pruning.
    sweeps: u32,
}

impl AisGate {
    /// True to keep `msg`; `now` is the message time in seconds. Applies the
    /// rate downsample (dynamic position-report types) and content dedup from
    /// `cfg`. Non-AIS messages always pass.
    fn pass(&mut self, msg: &Message, cfg: &AisFilter, now: f64) -> bool {
        /// Prune stale `seen`/`last_pos` entries every N kept messages rather
        /// than on every one — the lookups already treat expired entries as
        /// absent, so `retain` is only for memory reclamation, not correctness.
        const SWEEP_EVERY: u32 = 256;
        let MessageBody::Ais { msg_type, mmsi, details, .. } = &msg.body else {
            return true;
        };
        // Rate downsample: thin frequent dynamic position reports per vessel.
        // Decide here, but DON'T advance the per-MMSI clock yet — a message
        // dropped by the dedup stage below was never emitted, so it must not
        // reset the rate window (else a genuinely new fix arriving shortly
        // after a dedup-dropped duplicate would be wrongly throttled).
        let rate_mmsi = match (cfg.min_interval_s, *mmsi) {
            (Some(min), Some(m)) if matches!(msg_type, Some(1 | 2 | 3 | 18 | 19 | 27)) => {
                if self.last_pos.get(&m).is_some_and(|&last| now - last < min) {
                    return false;
                }
                Some(m)
            }
            _ => None,
        };
        // Content dedup: collapse identical (mmsi, type, decoded content)
        // within the window (multi-receiver echoes, repeated static reports).
        if let Some(win) = cfg.dedup_window_s {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            mmsi.hash(&mut h);
            msg_type.hash(&mut h);
            details.as_ref().map(|d| d.to_string()).unwrap_or_default().hash(&mut h);
            let key = h.finish();
            if self.seen.get(&key).is_some_and(|&t| now - t < win) {
                return false;
            }
            self.seen.insert(key, now);
        }
        // Both gates passed → record the kept position for the rate window.
        if let Some(m) = rate_mmsi {
            self.last_pos.insert(m, now);
        }
        // Amortized housekeeping: both maps only grow on kept messages, and the
        // lookups above already treat an expired entry as absent, so `retain`
        // is purely memory reclamation — run it every SWEEP_EVERY kept messages,
        // not per message, and for whichever map's gate is enabled.
        self.sweeps += 1;
        if self.sweeps >= SWEEP_EVERY {
            self.sweeps = 0;
            if let Some(win) = cfg.dedup_window_s {
                self.seen.retain(|_, t| now - *t < win);
            }
            if let Some(min) = cfg.min_interval_s {
                // An entry older than `min` would clear the rate gate anyway, so
                // dropping it is behaviour-preserving; this bounds last_pos to
                // recently-active MMSIs instead of leaking one entry per vessel
                // ever heard for the session's life.
                self.last_pos.retain(|_, t| now - *t < min);
            }
        }
        true
    }
}

const READ_CHUNK: usize = 65_536;

/// Live session state shared with the TUI.
pub struct LiveState {
    /// Per channel: (freq_hz, frames, crc_ok, level_dbfs).
    pub stats: std::sync::Mutex<Vec<(u64, u64, u64, f32)>>,
    /// Decoded ACARS message tally keyed by `(freq_hz, label)` — the
    /// dimension the flat `stats` Vec can't carry. Feeds the per-label
    /// Prometheus counter (VERIFY-9 / ACARS-5.2).
    pub acars_labels: std::sync::Mutex<std::collections::HashMap<(u64, String), u64>>,
    /// Military (AMC-style) ACARS reports keyed by report kind (`INI`,
    /// `POS`, …; unlisted kinds fold into `other`).
    pub acars_military: std::sync::Mutex<std::collections::HashMap<&'static str, u64>>,
    /// Cumulative FEC-corrected octets/bits per channel freq (ECO-7).
    pub fec: std::sync::Mutex<std::collections::HashMap<u64, u64>>,
    pub spectrum: std::sync::Mutex<Option<SpectrumFrame>>,
    /// Set by consumers that read `spectrum` — the TUI and the engine;
    /// `decode_loop` skips the spectrum FFT while false.
    pub spectrum_wanted: AtomicBool,
    pub samples: std::sync::atomic::AtomicU64,
}

pub struct SpectrumFrame {
    pub bins_db: Vec<f32>,
    #[allow(dead_code)]
    pub center_hz: u64,
    #[allow(dead_code)]
    pub span_hz: f64,
}

impl LiveState {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            stats: std::sync::Mutex::new(Vec::new()),
            acars_labels: std::sync::Mutex::new(std::collections::HashMap::new()),
            acars_military: std::sync::Mutex::new(std::collections::HashMap::new()),
            fec: std::sync::Mutex::new(std::collections::HashMap::new()),
            spectrum: std::sync::Mutex::new(None),
            spectrum_wanted: AtomicBool::new(false),
            samples: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Add `n` FEC-corrected units (octets/bits, mode-specific) for `freq`.
    pub fn record_fec(&self, freq: u64, n: u64) {
        if n > 0 {
            *self.fec.lock().unwrap().entry(freq).or_insert(0) += n;
        }
    }

    /// Upsert one channel's cumulative frame stats keyed by frequency. Keying
    /// by freq (not the per-session channel index) lets several station
    /// sessions — each numbering its channels from 0 — share one `LiveState`
    /// without clobbering each other's rows.
    pub fn record_channel(&self, freq: u64, frames: u64, crc_ok: u64, level: f32) {
        let mut s = self.stats.lock().unwrap();
        match s.iter_mut().find(|e| e.0 == freq) {
            Some(e) => *e = (freq, frames, crc_ok, level),
            None => s.push((freq, frames, crc_ok, level)),
        }
    }

    /// Tally one military ACARS report by kind. The kind set is fixed so a
    /// stray decode can never mint new Prometheus series.
    pub fn record_acars_military(&self, kind: &str) {
        const KINDS: &[&str] = &[
            "INI", "POS", "FTX", "WXR", "FPN", "OOI", "DIS", "INR", "SUM", "PER", "LDI", "PWI",
            "REQPOS", "REQINI", "REQWXR",
        ];
        let k = KINDS.iter().find(|k| **k == kind).copied().unwrap_or("other");
        *self.acars_military.lock().unwrap().entry(k).or_insert(0) += 1;
    }

    /// Tally one decoded ACARS message under `(freq, label)`.
    pub fn record_acars_label(&self, freq: u64, label: &str) {
        *self.acars_labels.lock().unwrap().entry((freq, label.to_string())).or_insert(0) += 1;
    }
}

/// One decoder plus the channels it serves. Single-channel decoders serve
/// exactly one frequency; a multi-channel variant (e.g. `AcarsShared`) serves
/// several through one shared front end. `decode_loop` drives every group the
/// same way and gets one `ChannelOut` per served channel back.
pub(crate) struct ChannelGroup {
    /// Channel frequencies this decoder serves, in config order.
    pub(crate) freqs: Vec<u64>,
    /// Global (config-order) index of `freqs[0]`; channel k of this group has index `base_index + k`.
    pub(crate) base_index: usize,
    pub(crate) dec: ModeChannel,
}

/// One channel's result for one capture chunk. `ModeChannel::run` pushes these
/// in channel order, so the k-th entry belongs to the group's channel k.
struct ChannelOut {
    freq: u64,
    level: f32,
    msgs: Vec<Message>,
    seen: u64,
    ok: u64,
}

/// One mode-specific decoder (single- or multi-channel; see `ChannelGroup`).
pub(crate) enum ModeChannel {
    Acars(AcarsChannelDecoder),
    /// Several ACARS channels sharing one downconverter front end (the CPU
    /// optimization). The channel frequencies live in the owning
    /// `ChannelGroup`; `run` emits one result per channel.
    AcarsShared(AcarsMultiChannelDecoder),
    Ais(AisChannelDecoder),
    Adsb(AdsbDecoder),
    Vdl2(Vdl2ChannelDecoder),
    /// Several VDL2 channels sharing one downconverter front end; same shape
    /// as `AcarsShared`.
    Vdl2Shared(Vdl2MultiChannelDecoder),
    Aero(AeroChannelDecoder),
    AeroBurst(AeroBurstDecoder),
    /// Several Aero L-band P-channels through one front end, their back
    /// ends decoded in parallel; driven by `run` like `AcarsShared`.
    AeroShared(Box<AeroMultiChannelDecoder>),
    StdC(StdcChannelDecoder),
    /// Several STD-C carriers through one front end; as `AeroShared`.
    StdCShared(Box<StdcMultiChannelDecoder>),
    Hfdl(HfdlChannelDecoder),
    Iridium(IridiumChannelDecoder),
    IridiumWide(IridiumWidebandDecoder),
    Uat(UatChannelDecoder),
    Sarsat(SarsatChannelDecoder),
    Dsc(DscChannelDecoder),
    Navtex(NavtexChannelDecoder),
    Aprs(AprsChannelDecoder),
    Pocsag(PocsagChannelDecoder),
    Eot(EotChannelDecoder),
    Flex(FlexChannelDecoder),
    Vdes(VdesChannelDecoder),
    Sonde(SondeChannelDecoder),
    /// Radiosonde band scanner: finds sondes anywhere in the capture's part
    /// of 400–406 MHz and runs a decoder on each while it is heard. Serves
    /// one stats row (the watched band's middle); the messages carry their
    /// own channel.
    SondeScan(Box<xng_mode_sonde::scanner::SondeScanner>),
    /// ADS-L FSK, plus FANET (LoRa) on a channel that carries both.
    Adsl(AdslChannelDecoder, Option<Box<LoraChannelDecoder>>),
    RidBt(Box<xng_mode_rid_bt::RidBtChannelDecoder>),
    Atcs(AtcsChannelDecoder),
    /// ITC 220 MHz rail PTC, both data rates; boxed, it holds two demodulators.
    Itc(Box<xng_mode_itc::ItcChannelDecoder>),
    /// FT8 or FT4 on one dial frequency; decodes each period on its own thread.
    Ft8(Box<xng_mode_ft8::Ft8ChannelDecoder>),
    /// WSPR on one dial frequency; decodes each two-minute period on its own thread.
    Wspr(Box<xng_mode_wspr::WsprChannelDecoder>),
    Time(TimeChannelDecoder),
    /// LoRa mesh (Meshtastic / MeshCore); boxed, it holds FFT plans per SF.
    Lora(Box<LoraChannelDecoder>),
    /// Bluetooth 5 extended advertising / LE Coded PHY on one LE channel.
    Ble5(Box<Ble5ChannelDecoder>),
    /// BLE advertising channel (LE 1M).
    Ble(Box<BleChannelDecoder>),
    /// Bluetooth Classic (BR) channel: access codes, headers, FHS.
    BtClassic(Box<ClassicChannelDecoder>),
    /// DME / TACAN ground transponder (receive only).
    Dme(Box<DmeChannelDecoder>),
    /// RF drone fingerprinting over the whole capture.
    DroneRf(Box<DroneRfDecoder>),
    /// VOR, ILS localizer or glideslope (receive-only measurements).
    Navaid(Box<NavaidChannelDecoder>),
    /// DJI DroneID bursts (wideband OFDM; does its own tuning and resampling).
    DjiDroneid(Box<DroneIdDecoder>),
    /// Encrypted drone link detection over the whole capture.
    /// The link detector, and the receivers it hands Wi-Fi and Bluetooth
    /// traffic to.
    DroneLink(Box<DroneLinkDecoder>, Box<crate::drone_handoff::FrameHandoff>),
    /// Analog video on the whole capture: reports as messages, pictures to
    /// the video hub.
    AnalogVideo(Box<xng_mode_atv::AtvDecoder>),
    /// Drone Remote ID from 802.11b DSSS beacons (wideband: the capture is
    /// the Wi-Fi channel).
    RidWifi(Box<RidWifiSdrDecoder>),
    /// Analog FPV video transmitter detector: takes the whole capture and
    /// may ask the radio to retune (band scanning). Serves one stats row;
    /// the messages carry the channel each transmitter is on.
    Fpv(Box<xng_mode_fpv::FpvDetector>),
    /// Placeholder for one airband channel; `collapse_airband` folds every
    /// placeholder of a session into one [`ModeChannel::AirbandSet`].
    AirbandPending,
    /// Every airband channel of a session behind one shared front end (a
    /// multi-channel decoder like `AcarsShared`, driven by `process_shared`).
    AirbandSet(Box<crate::airband::set::AirbandSet>),
}

/// A drone link report as a message. The periodic capture summary is
/// logged instead: it describes the capture, not a drone.
fn drone_link_message(ev: &xng_mode_dronelink::LinkEvent, freq: u64, prov: &Provenance) -> Option<Message> {
    match ev {
        xng_mode_dronelink::LinkEvent::Link(_) => Some(xng_mode_dronelink::to_message(ev, freq, prov.clone())),
        xng_mode_dronelink::LinkEvent::Status(s) => {
            tracing::info!(
                "drone-link {:.3} MHz: {} link(s), {:.0} bursts/s, left out: {} Wi-Fi, {} Bluetooth, {} analog video, {} unclassified; floor {:.1} dBFS/bin",
                freq as f64 / 1e6,
                s.links,
                s.bursts_per_s,
                s.rejected_wifi,
                s.rejected_bluetooth,
                s.rejected_analog_video,
                s.unclassified,
                s.noise_floor_db
            );
            None
        }
    }
}

impl ModeChannel {
    /// Give decoders that use the receiver's position (ADS-B CPR, time
    /// station propagation delay) the configured position.
    fn set_receiver_position(&mut self, pos: Option<(f64, f64)>) {
        let Some((lat, lon)) = pos else {
            return;
        };
        match self {
            ModeChannel::Adsb(d) => d.set_receiver_position(lat, lon),
            ModeChannel::Time(d) => d.set_receiver_position(lat, lon),
            _ => {}
        }
    }

    fn new(
        mode: Mode,
        sample_rate: f64,
        offset: f64,
        freq: u64,
        effort: DemodEffort,
        max_ppm: Option<f64>,
    ) -> Result<Self, String> {
        match mode {
            Mode::AcarsPoa => Ok(Self::Acars(AcarsChannelDecoder::new(sample_rate, offset)?)),
            Mode::Ais => {
                let mut d = AisChannelDecoder::new(sample_rate, offset, freq)?;
                d.set_max_effort(effort == DemodEffort::Max);
                Ok(Self::Ais(d))
            }
            Mode::Vdl2 => {
                let mut d = Vdl2ChannelDecoder::new(sample_rate, offset)?;
                d.set_max_ppm(max_ppm);
                Ok(Self::Vdl2(d))
            }
            Mode::AeroL => Ok(Self::Aero(AeroChannelDecoder::new(sample_rate, offset)?)),
            Mode::AeroC => Ok(Self::AeroBurst(AeroBurstDecoder::new(sample_rate, offset)?)),
            Mode::StdC => Ok(Self::StdC(StdcChannelDecoder::new(sample_rate, offset)?)),
            Mode::Hfdl => {
                let mut d = HfdlChannelDecoder::new(sample_rate, offset)?;
                d.set_channel_hz(freq);
                Ok(Self::Hfdl(d))
            }
            Mode::Iridium => {
                // At zero offset (channel == capture center) the wideband
                // burst hunter consumes the whole capture — needed for
                // SBD/ACARS traffic, which hops across duplex channels.
                if offset.abs() < 1e-6 {
                    let mut d = IridiumWidebandDecoder::new(sample_rate)?;
                    d.set_capture_center(freq as f64);
                    // Live: lighten the work rather than fall behind the radio.
                    d.set_shed_load(effort == DemodEffort::Live);
                    Ok(Self::IridiumWide(d))
                } else {
                    Ok(Self::Iridium(IridiumChannelDecoder::new(sample_rate, offset)?))
                }
            }
            Mode::Adsb => {
                if offset.abs() > 1e-6 {
                    return Err("Mode S uses the whole capture: tune -c to 1090.000M and pass --channels 1090".into());
                }
                Ok(Self::Adsb(if effort == DemodEffort::Live {
                    AdsbDecoder::new_live(sample_rate)?
                } else {
                    AdsbDecoder::new(sample_rate)?
                }))
            }
            // UAT 978 MHz is wideband like ADS-B: it consumes the whole capture.
            Mode::Uat => {
                if offset.abs() > 1e-6 {
                    return Err("UAT uses the whole capture: tune -c to 978.000M and pass --channels 978".into());
                }
                Ok(Self::Uat(UatChannelDecoder::new(sample_rate)?))
            }
            Mode::RidWifi => {
                if offset.abs() > 1e-6 {
                    return Err("rid-wifi uses the whole capture: tune -c to the Wi-Fi channel centre (2437M for channel 6) and pass the same frequency to --channels".into());
                }
                Ok(Self::RidWifi(Box::new(RidWifiSdrDecoder::new(sample_rate)?)))
            }
            Mode::Sarsat => {
                let mut d = SarsatChannelDecoder::new(sample_rate, offset)?;
                // Second-generation (DSSS) beacons sit around 406.050 MHz; a
                // channel near there also runs the SGB receiver when the
                // capture is wide enough.
                if freq.abs_diff(xng_mode_sarsat::sgb::SGB_CENTER_HZ) <= 10_000
                    && sample_rate >= xng_mode_sarsat::sgb::SGB_RATE
                {
                    d.enable_second_generation()?;
                }
                Ok(Self::Sarsat(d))
            }
            Mode::Dsc => Ok(Self::Dsc(DscChannelDecoder::for_frequency(sample_rate, offset, freq)?)),
            Mode::Navtex => Ok(Self::Navtex(NavtexChannelDecoder::new(sample_rate, offset)?)),
            // 1680 MHz sondes (LMS6-1680) need their own wide channel.
            Mode::Sonde if freq >= 1_000_000_000 => {
                Ok(Self::Sonde(SondeChannelDecoder::new_l_band(sample_rate, offset)?))
            }
            Mode::Sonde => Ok(Self::Sonde(SondeChannelDecoder::new(sample_rate, offset)?)),
            // 868.2 / 868.4 MHz carry the M-band, 869.525 MHz the two O-band
            // modulations; the decoder picks by channel frequency. 868.2 and
            // 920.8 MHz also carry FANET (LoRa SF7).
            Mode::AdsL => {
                let fanet = match xng_mode_lora::fanet_decoder(sample_rate, offset, freq as f64) {
                    Some(d) => Some(Box::new(d?)),
                    None => None,
                };
                Ok(Self::Adsl(AdslChannelDecoder::for_frequency(sample_rate, offset, freq)?, fanet))
            }
            Mode::RidBt => Ok(Self::RidBt(Box::new(xng_mode_rid_bt::RidBtChannelDecoder::new(sample_rate, offset, freq)?))),
            Mode::Atcs => Ok(Self::Atcs(AtcsChannelDecoder::new(sample_rate, offset)?)),
            Mode::Itc => Ok(Self::Itc(Box::new(xng_mode_itc::ItcChannelDecoder::new(sample_rate, offset)?))),
            Mode::Wspr => Ok(Self::Wspr(Box::new(xng_mode_wspr::WsprChannelDecoder::new(sample_rate, offset, effort == DemodEffort::Live)?))),
            // The channel is the dial frequency (upper sideband above it).
            Mode::Ft8 | Mode::Ft4 => {
                let protocol = if mode == Mode::Ft8 { xng_mode_ft8::Protocol::Ft8 } else { xng_mode_ft8::Protocol::Ft4 };
                let live = effort == DemodEffort::Live;
                Ok(Self::Ft8(Box::new(xng_mode_ft8::Ft8ChannelDecoder::new(protocol, sample_rate, offset, live)?)))
            }
            Mode::Aprs => Ok(Self::Aprs(AprsChannelDecoder::new(sample_rate, offset)?)),
            // POCSAG: all three rates (512/1200/2400) at once; networks often
            // mix two rates on one frequency.
            Mode::Pocsag => Ok(Self::Pocsag(PocsagChannelDecoder::new_auto(sample_rate, offset)?)),
            Mode::Eot => Ok(Self::Eot(EotChannelDecoder::new(sample_rate, offset)?)),
            // FLEX: baud 0 = auto-detect the rate from the Sync 1 A-code
            // (1600 2-FSK / 3200 / 6400 4-FSK) — real US paging is 4-level.
            Mode::Flex => Ok(Self::Flex(FlexChannelDecoder::new(sample_rate, offset, 0)?)),
            Mode::Vdes => Ok(Self::Vdes(VdesChannelDecoder::new(sample_rate, offset)?)),
            // The tuned carrier (capture center + offset) selects CHU vs WWV.
            Mode::Time => {
                let carrier = (freq as i64 + offset.round() as i64).max(0) as u64;
                Ok(Self::Time(
                    TimeChannelDecoder::new(sample_rate, offset)?.with_carrier(carrier),
                ))
            }
            // Airband channels are built together (shared front end and the
            // session's per-channel settings) by `collapse_airband`.
            Mode::Airband => Ok(Self::AirbandPending),
            // Drone RF fingerprinting takes the whole capture, like ADS-B.
            Mode::DroneRf => {
                if offset.abs() > 1e-6 {
                    return Err("drone-rf uses the whole capture: pass one channel equal to the centre (-c)".into());
                }
                let mut dec = DroneRfDecoder::new(sample_rate)?.with_center(freq);
                // Profiles enrolled by the user are added to the built-in set.
                if let Ok(path) = std::env::var("XNG_DRONERF_PROFILES") {
                    let text = std::fs::read_to_string(&path).map_err(|e| format!("XNG_DRONERF_PROFILES {path}: {e}"))?;
                    let db = xng_mode_dronerf::profiles::ProfileDb::from_json(&text)
                        .map_err(|e| format!("XNG_DRONERF_PROFILES {path}: {e}"))?;
                    dec.profiles_mut().merge(db);
                }
                Ok(Self::DroneRf(Box::new(dec)))
            }
            // DME: the channel frequency names the X/Y channel and its pulse
            // spacing (reply or interrogation side).
            Mode::Dme => Ok(Self::Dme(Box::new(
                DmeChannelDecoder::new(sample_rate, offset)?
                    .with_carrier(freq, xng_mode_dme::detect::Thresholds::default()),
            ))),
            // LoRa mesh: the preset (SF/BW) comes from --lora-preset or the
            // mode's default for the tuned carrier.
            Mode::Meshtastic | Mode::MeshCore | Mode::Fanet => {
                // `freq` is already the channel's own frequency.
                let carrier = freq as f64;
                Ok(Self::Lora(Box::new(LoraChannelDecoder::new(mode, sample_rate, offset, carrier)?)))
            }
            // Bluetooth 5: `freq` picks the LE channel (2402..2480 MHz).
            Mode::Ble5 => Ok(Self::Ble5(Box::new(Ble5ChannelDecoder::new(sample_rate, offset, freq as f64)?))),
            // BLE: the channel frequency selects the whitening sequence.
            Mode::Ble => Ok(Self::Ble(Box::new(BleChannelDecoder::new(sample_rate, offset, freq)?))),
            Mode::BtClassic => Ok(Self::BtClassic(Box::new(ClassicChannelDecoder::new(sample_rate, offset, freq)?))),
            // VOR: any channel; ILS: localizer or glideslope by frequency.
            Mode::Vor => Ok(Self::Navaid(Box::new(NavaidChannelDecoder::new(NavaidKind::Vor, sample_rate, offset)?))),
            Mode::Ils => {
                let d = NavaidChannelDecoder::for_freq(freq, sample_rate, offset)?;
                if d.kind() == NavaidKind::Vor {
                    return Err(format!("{freq} Hz is a VOR channel: use --mode vor"));
                }
                Ok(Self::Navaid(Box::new(d)))
            }
            Mode::DjiDroneid => Ok(Self::DjiDroneid(Box::new(DroneIdDecoder::new(sample_rate, offset)?))),
            // Drone links are found across the whole capture, like ADS-B.
            Mode::DroneLink => {
                if offset.abs() > 1e-6 {
                    return Err("drone link detection watches the whole capture: pass the capture centre as the one channel (e.g. -c 2440M --channels 2440)".into());
                }
                Ok(Self::DroneLink(
                    Box::new(DroneLinkDecoder::new(sample_rate, freq)?),
                    Box::new(crate::drone_handoff::FrameHandoff::new(sample_rate, freq)),
                ))
            }
            // Analog video is as wide as the capture: tuned to the carrier.
            Mode::AnalogVideo => {
                if offset.abs() > 1e-6 {
                    return Err("analog video uses the whole capture: tune -c to the video carrier and pass it as the one channel".into());
                }
                crate::video::hub().register(freq);
                Ok(Self::AnalogVideo(Box::new(xng_mode_atv::AtvDecoder::new(sample_rate)?)))
            }
            // The detector watches the whole capture, wherever it is tuned
            // (`add_fpv_detector` applies the session's settings).
            Mode::Fpv => {
                let center = (freq as f64 - offset).round().max(0.0) as u64;
                Ok(Self::Fpv(Box::new(xng_mode_fpv::FpvDetector::new(sample_rate, center, Default::default())?)))
            }
            other => Err(format!("mode {other} has no native core yet")),
        }
    }

    /// One-sided bandwidth a channel at `freq` needs inside the capture.
    /// LoRa depends on the preset in use (62.5 kHz MeshCore fits a 125 kS/s
    /// capture); every other mode has a fixed passband.
    fn capture_passband_hz(mode: Mode, freq: u64) -> f64 {
        match mode {
            Mode::Meshtastic | Mode::MeshCore | Mode::Fanet => xng_mode_lora::capture_passband_hz(mode, freq as f64),
            Mode::Dsc => xng_mode_dsc::passband_hz(freq),
            // FANET at 920.8 MHz is 500 kHz wide.
            Mode::AdsL => xng_mode_lora::fanet::channel_for(freq as f64)
                .map_or(0.0, |bw| bw / 2.0)
                .max(xng_mode_adsl::CHANNEL_PASSBAND_HZ),
            Mode::Sarsat if freq.abs_diff(xng_mode_sarsat::sgb::SGB_CENTER_HZ) <= 10_000 => {
                xng_mode_sarsat::sgb::SGB_PASSBAND_HZ
            }
            // 1680 MHz sondes (LMS6-1680) swing about ±50 kHz.
            Mode::Sonde if freq >= 1_000_000_000 => xng_mode_sonde::LBAND_PASSBAND_HZ,
            _ => Self::passband_hz(mode),
        }
    }

    fn passband_hz(mode: Mode) -> f64 {
        match mode {
            Mode::Ais => xng_mode_ais::CHANNEL_PASSBAND_HZ,
            Mode::Vdl2 => xng_mode_vdl2::CHANNEL_PASSBAND_HZ,
            Mode::AeroL | Mode::AeroC => xng_mode_aero::CHANNEL_PASSBAND_HZ,
            Mode::StdC => xng_mode_stdc::CHANNEL_PASSBAND_HZ,
            Mode::Hfdl => xng_mode_hfdl::CHANNEL_PASSBAND_HZ,
            Mode::Iridium => xng_mode_iridium::CHANNEL_PASSBAND_HZ,
            Mode::Adsb | Mode::Uat | Mode::DroneRf | Mode::AnalogVideo | Mode::RidWifi | Mode::DroneLink | Mode::Fpv => 0.0, // wideband: offset must be 0, no DDC
            Mode::Sarsat => xng_mode_sarsat::CHANNEL_PASSBAND_HZ,
            Mode::Dsc => xng_mode_dsc::CHANNEL_PASSBAND_HZ,
            Mode::Navtex => xng_mode_navtex::CHANNEL_PASSBAND_HZ,
            Mode::Sonde => xng_mode_sonde::CHANNEL_PASSBAND_HZ,
            Mode::AdsL => xng_mode_adsl::CHANNEL_PASSBAND_HZ,
            Mode::RidBt => xng_mode_rid_bt::sdr::CHANNEL_PASSBAND_HZ,
            Mode::Atcs => xng_mode_atcs::CHANNEL_PASSBAND_HZ,
            Mode::Itc => xng_mode_itc::CHANNEL_PASSBAND_HZ,
            Mode::Ft8 | Mode::Ft4 | Mode::Wspr => xng_mode_ft8::CHANNEL_PASSBAND_HZ,
            Mode::Aprs => xng_mode_aprs::CHANNEL_PASSBAND_HZ,
            Mode::Pocsag => xng_mode_pocsag::CHANNEL_PASSBAND_HZ,
            Mode::Eot => xng_mode_eot::CHANNEL_PASSBAND_HZ,
            Mode::Flex => xng_mode_flex::CHANNEL_PASSBAND_HZ,
            Mode::Vdes => xng_mode_vdes::CHANNEL_PASSBAND_HZ,
            Mode::Time => xng_mode_time::CHANNEL_PASSBAND_HZ,
            Mode::Meshtastic | Mode::MeshCore | Mode::Fanet => xng_mode_lora::CHANNEL_PASSBAND_HZ,
            Mode::Ble5 => xng_mode_ble5::CHANNEL_PASSBAND_HZ,
            Mode::Airband => xng_mode_airband::FRONT_PASSBAND_HZ,
            Mode::Dme => xng_mode_dme::CHANNEL_PASSBAND_HZ,
            Mode::Ble | Mode::BtClassic => xng_mode_bluetooth::CHANNEL_PASSBAND_HZ,
            Mode::Vor | Mode::Ils => xng_mode_navaid::CHANNEL_PASSBAND_HZ,
            Mode::DjiDroneid => xng_mode_droneid::CHANNEL_PASSBAND_HZ,
            _ => xng_mode_acars::CHANNEL_PASSBAND_HZ,
        }
    }

    fn channel_rate(&self) -> f64 {
        match self {
            Self::Acars(_) | Self::AcarsShared(_) => xng_mode_acars::CHANNEL_RATE,
            Self::Ais(_) => xng_mode_ais::CHANNEL_RATE,
            Self::Vdl2(dec) => dec.channel_rate(),
            Self::Vdl2Shared(dec) => dec.channel_rate(),
            Self::Aero(_) | Self::AeroBurst(_) => xng_mode_aero::CHANNEL_RATE,
            Self::AeroShared(_) => xng_mode_aero::oqpsk::CHANNEL_RATE_HR,
            Self::StdC(_) | Self::StdCShared(_) => xng_mode_stdc::CHANNEL_RATE,
            Self::Hfdl(_) => xng_mode_hfdl::CHANNEL_RATE,
            Self::Iridium(_) => xng_mode_iridium::CHANNEL_RATE,
            Self::IridiumWide(_) => xng_mode_iridium::CHANNEL_RATE,
            Self::Adsb(_) => 2_000_000.0,
            Self::Uat(_) => xng_mode_uat::CHANNEL_RATE,
            Self::RidWifi(_) => xng_mode_rid_wifi::SDR_SAMPLE_RATE,
            Self::Sarsat(_) => xng_mode_sarsat::CHANNEL_RATE,
            Self::Dsc(d) => d.channel_rate(),
            Self::Navtex(_) => xng_mode_navtex::CHANNEL_RATE,
            Self::Sonde(_) | Self::SondeScan(_) => xng_mode_sonde::CHANNEL_RATE,
            Self::Adsl(..) => xng_mode_adsl::CHANNEL_RATE,
            Self::RidBt(d) => d.channel_rate(),
            Self::Atcs(_) => xng_mode_atcs::CHANNEL_RATE,
            Self::Itc(_) => xng_mode_itc::CHANNEL_RATE,
            Self::Ft8(_) => xng_mode_ft8::CHANNEL_RATE,
            Self::Wspr(_) => xng_mode_wspr::CHANNEL_RATE,
            Self::Aprs(_) => xng_mode_aprs::CHANNEL_RATE,
            Self::Pocsag(_) => xng_mode_pocsag::CHANNEL_RATE,
            Self::Eot(_) => xng_mode_eot::CHANNEL_RATE,
            Self::Flex(_) => xng_mode_flex::CHANNEL_RATE,
            Self::Vdes(_) => xng_mode_vdes::CHANNEL_RATE,
            Self::Time(_) => xng_mode_time::CHANNEL_RATE,
            Self::Lora(d) => d.channel_rate(),
            Self::Ble5(d) => d.channel_rate(),
            Self::Ble(d) => d.channel_rate(),
            Self::BtClassic(d) => d.channel_rate(),
            Self::Dme(_) => xng_mode_dme::CHANNEL_RATE,
            // Wideband: runs at the capture's own rate.
            Self::DroneRf(d) => d.sample_rate(),
            Self::Navaid(_) => xng_mode_navaid::CHANNEL_RATE,
            Self::DjiDroneid(_) => xng_mode_droneid::CHANNEL_RATE,
            Self::DroneLink(d, _) => d.sample_rate(),
            Self::AnalogVideo(d) => d.work_rate(),
            Self::Fpv(d) => d.sample_rate(),
            Self::AirbandPending | Self::AirbandSet(_) => xng_mode_airband::CHANNEL_RATE,
        }
    }

    fn level(&self) -> f32 {
        match self {
            Self::Acars(d) => d.level_dbfs(),
            // Not reached via `run` (which reads per-channel levels for the
            // shared decoder); reports channel 0 only to keep this total.
            Self::AcarsShared(dec) => {
                if dec.num_channels() > 0 { dec.level_dbfs(0) } else { f32::NEG_INFINITY }
            }
            Self::Ais(d) => d.level_dbfs(),
            Self::Adsb(d) => d.level_dbfs(),
            Self::Vdl2(d) => d.level_dbfs(),
            // Same as `AcarsShared`: not reached via `run`; channel 0 only.
            Self::Vdl2Shared(dec) => {
                if dec.num_channels() > 0 { dec.level_dbfs(0) } else { f32::NEG_INFINITY }
            }
            Self::Aero(d) => d.level_dbfs(),
            // Same as `AcarsShared`: not reached via `run`; channel 0 only.
            Self::AeroShared(dec) => {
                if dec.num_channels() > 0 { dec.level_dbfs(0) } else { f32::NEG_INFINITY }
            }
            Self::AeroBurst(d) => d.level_dbfs(),
            Self::StdC(d) => d.level_dbfs(),
            Self::StdCShared(dec) => {
                if dec.num_channels() > 0 { dec.level_dbfs(0) } else { f32::NEG_INFINITY }
            }
            Self::Hfdl(d) => d.level_dbfs(),
            Self::Iridium(d) => d.level_dbfs(),
            Self::IridiumWide(d) => d.level_dbfs(),
            Self::Uat(d) => d.level_dbfs(),
            Self::RidWifi(d) => d.level_dbfs(),
            Self::Sarsat(d) => d.level_dbfs(),
            Self::Dsc(d) => d.level_dbfs(),
            Self::Navtex(d) => d.level_dbfs(),
            Self::Sonde(d) => d.level_dbfs(),
            Self::SondeScan(s) => s.level_dbfs(),
            Self::Adsl(d, _) => d.level_dbfs(),
            Self::RidBt(d) => d.level_dbfs(),
            Self::Atcs(d) => d.level_dbfs(),
            Self::Itc(d) => d.level_dbfs(),
            Self::Ft8(d) => d.level_dbfs(),
            Self::Wspr(d) => d.level_dbfs(),
            Self::Aprs(d) => d.level_dbfs(),
            Self::Pocsag(d) => d.level_dbfs(),
            Self::Eot(d) => d.level_dbfs(),
            Self::Flex(d) => d.level_dbfs(),
            Self::Vdes(d) => d.level_dbfs(),
            Self::Time(d) => d.level_dbfs(),
            Self::Lora(d) => d.level_dbfs(),
            Self::Ble5(d) => d.level_dbfs(),
            Self::Ble(d) => d.level_dbfs(),
            Self::BtClassic(d) => d.level_dbfs(),
            Self::Dme(d) => d.level_dbfs(),
            Self::DroneRf(d) => d.level_dbfs(),
            Self::Navaid(d) => d.level_dbfs(),
            Self::DjiDroneid(d) => d.level_dbfs(),
            Self::DroneLink(d, _) => d.level_dbfs(),
            Self::AnalogVideo(d) => d.level_dbfs(),
            Self::Fpv(d) => d.level_dbfs(),
            Self::AirbandPending => f32::NEG_INFINITY,
            Self::AirbandSet(s) => s.level_dbfs(0),
        }
    }


    /// Decode a capture chunk into normalized messages.
    /// Returns (messages, frames_seen, frames_crc_ok).
    /// `end` (only `finish`, for the modes it names) drains what the decoder
    /// still buffers instead of taking `iq`.
    fn process(&mut self, iq: &[Complex<f32>], freq: u64, prov: &Provenance, end: bool) -> (Vec<Message>, u64, u64) {
        match self {
            // A shared multi-channel decoder spans many channels and cannot be tagged with one
            // freq/provenance; `run` drives it directly and never gets here.
            Self::AcarsShared(_)
            | Self::Vdl2Shared(_)
            | Self::AeroShared(_)
            | Self::StdCShared(_)
            | Self::AirbandSet(_)
            | Self::AirbandPending
            | Self::SondeScan(_) => (Vec::new(), 0, 0),
            Self::Fpv(det) => {
                let events = det.process(iq);
                let msgs = fpv_messages(det, &events, freq, prov);
                let seen = msgs.len() as u64;
                (msgs, seen, seen)
            }
            Self::Acars(dec) => {
                let frames = dec.process(iq);
                let seen = frames.len() as u64;
                let ok = frames.iter().filter(|f| f.crc_ok).count() as u64;
                let (level, noise) = (dec.level_dbfs(), dec.noise_dbfs());
                let msgs = frames
                    .iter()
                    .map(|f| xng_mode_acars::to_message(f, freq, level, noise, prov.clone()))
                    .collect();
                (msgs, seen, ok)
            }
            Self::Ais(dec) => {
                let found = dec.process(iq);
                let seen = found.len() as u64;
                let level = dec.level_dbfs();
                let msgs = found
                    .into_iter()
                    .map(|(f, nmea)| xng_mode_ais::to_message(&f, nmea, freq, level, prov.clone()))
                    .collect();
                // The AIS deframer only surfaces CRC-valid frames.
                (msgs, seen, seen)
            }
            Self::Vdl2(dec) => {
                let frames = dec.process(iq);
                let seen = frames.len() as u64;
                let level = dec.level_dbfs();
                let ok = frames
                    .iter()
                    .filter(|f| f.acars.as_ref().map(|a| a.crc_ok).unwrap_or(true))
                    .count() as u64;
                let msgs = frames
                    .iter()
                    .map(|f| xng_mode_vdl2::to_message(f, freq, level, prov.clone()))
                    .collect();
                (msgs, seen, ok)
            }
            Self::Aero(dec) => {
                let events = dec.process(iq);
                let seen = events.len() as u64;
                let level = dec.level_dbfs();
                let ok = events
                    .iter()
                    .filter(|e| e.acars.as_ref().map(|a| a.crc_ok).unwrap_or(true))
                    .count() as u64;
                let msgs = events
                    .iter()
                    .map(|e| xng_mode_aero::to_message(e, freq, level, prov.clone()))
                    .collect();
                (msgs, seen, ok)
            }
            Self::AeroBurst(dec) => {
                let events = dec.process(iq);
                let seen = events.len() as u64;
                let level = dec.level_dbfs();
                let ok = events
                    .iter()
                    .filter(|e| e.acars.as_ref().map(|a| a.crc_ok).unwrap_or(true))
                    .count() as u64;
                let msgs = events
                    .iter()
                    .map(|e| xng_mode_aero::to_message(e, freq, level, prov.clone()))
                    .collect();
                (msgs, seen, ok)
            }
            Self::StdC(dec) => {
                let packets = dec.process(iq);
                let seen = packets.len() as u64;
                let level = dec.level_dbfs();
                let ok = packets.iter().filter(|p| p.checksum_ok).count() as u64;
                let msgs = packets
                    .iter()
                    .map(|p| xng_mode_stdc::to_message(p, freq, level, prov.clone()))
                    .collect();
                (msgs, seen, ok)
            }
            Self::Iridium(dec) => {
                let frames = dec.process_with_offsets(iq);
                let seen = frames.len() as u64;
                let level = dec.level_dbfs();
                // Frequency = channel + the burst's measured carrier offset
                // (Doppler + receiver error), as the wideband path reports.
                let msgs = frames
                    .iter()
                    .map(|(off, f)| {
                        let f_hz = (freq as i64 + off.round() as i64).max(0) as u64;
                        xng_mode_iridium::to_message(f, f_hz, level, prov.clone())
                    })
                    .collect();
                (msgs, seen, seen)
            }
            Self::IridiumWide(dec) => {
                let was = dec.lightened();
                let frames = dec.process(iq);
                if dec.lightened() != was {
                    if was {
                        tracing::info!("iridium {:.3} MHz: keeping up again, full search back on", freq as f64 / 1e6);
                    } else {
                        tracing::warn!(
                            "iridium {:.3} MHz: decoding can't keep up with {:.1} MS/s, skipping the fine CFO search (lower the sample rate or give xng more CPU)",
                            freq as f64 / 1e6,
                            dec.input_rate() / 1e6
                        );
                    }
                }
                let seen = frames.len() as u64;
                (iridium_wide_messages(&frames, freq, prov), seen, seen)
            }
            Self::Hfdl(dec) => {
                let events = dec.process(iq);
                let seen = events.len() as u64;
                let level = dec.level_dbfs();
                let ok = events
                    .iter()
                    .filter(|e| e.acars.as_ref().map(|a| a.crc_ok).unwrap_or(true))
                    .count() as u64;
                let msgs = events
                    .iter()
                    .map(|e| xng_mode_hfdl::to_message(e, freq, level, prov.clone()))
                    .collect();
                (msgs, seen, ok)
            }
            // Each confirmed link is one message per evaluation; all count
            // as good (nothing is decoded, so nothing can fail a check).
            Self::DroneLink(dec, hand) => {
                let mut bursts = Vec::new();
                let mut msgs: Vec<Message> = dec
                    .process_with_bursts(iq, Some(&mut bursts))
                    .iter()
                    .filter_map(|e| drone_link_message(e, freq, prov))
                    .collect();
                // Wi-Fi and Bluetooth are not links to this detector; the
                // frame decoders name the drones among them.
                msgs.extend(hand.process(iq, &bursts, prov));
                let seen = msgs.len() as u64;
                (msgs, seen, seen)
            }
            Self::AnalogVideo(dec) => {
                // Pictures go to the live view; reports become messages.
                let mut msgs = Vec::new();
                for ev in dec.process(iq) {
                    crate::video::hub().publish(freq, &ev);
                    if let Some(m) = xng_mode_atv::to_message(&ev, freq, prov.clone()) {
                        msgs.push(m);
                    }
                }
                let seen = msgs.len() as u64;
                (msgs, seen, seen)
            }
            Self::Adsb(dec) => {
                let frames = dec.process(iq);
                let seen = frames.len() as u64;
                let msgs = frames
                    .iter()
                    .map(|f| xng_mode_adsb::to_message(f, freq, prov.clone()))
                    .collect();
                // The validator only surfaces parity-valid frames.
                (msgs, seen, seen)
            }
            // UAT is wideband (whole-capture), like ADS-B: frame carries its own
            // level, RS-FEC gates so every surfaced frame is valid.
            Self::Uat(dec) => {
                let frames = dec.process(iq);
                let seen = frames.len() as u64;
                let msgs = frames
                    .iter()
                    .map(|f| xng_mode_uat::to_message(f, freq, prov.clone()))
                    .collect();
                (msgs, seen, seen)
            }
            // Wideband like ADS-B: the capture is the 802.11 channel. Frames
            // seen are DSSS PSDUs; ok counts those whose FCS matched.
            Self::RidWifi(dec) => dec.process(iq, freq, prov),
            Self::Sarsat(dec) => {
                let frames = dec.process(iq);
                let seen = frames.len() as u64;
                let level = dec.level_dbfs();
                let msgs = frames
                    .iter()
                    .map(|f| xng_mode_sarsat::to_message(f, freq, level, prov.clone()))
                    .collect();
                (msgs, seen, seen)
            }
            Self::Dsc(dec) => {
                let msgs_dec = dec.process(iq);
                let seen = msgs_dec.len() as u64;
                let level = dec.level_dbfs();
                let msgs = msgs_dec
                    .iter()
                    .map(|f| xng_mode_dsc::to_message(f, freq, level, prov.clone()))
                    .collect();
                (msgs, seen, seen)
            }
            Self::Navtex(dec) => {
                let frames = dec.process(iq);
                let seen = frames.len() as u64;
                let level = dec.level_dbfs();
                let msgs: Vec<Message> = frames
                    .iter()
                    .map(|f| xng_mode_navtex::to_message(f, freq, level, prov.clone()))
                    .collect();
                let ok = msgs.iter().filter(|m| m.decode.crc_ok).count() as u64;
                (msgs, seen, ok)
            }
            Self::Sonde(dec) => {
                // Every sonde type (RS41, DFM, ...) decodes on the channel.
                let decoded = dec.process_frames(iq);
                let seen = decoded.len() as u64;
                let level = dec.level_dbfs();
                let msgs: Vec<Message> = decoded
                    .iter()
                    .map(|d| d.to_message(freq, level, prov.clone()))
                    .collect();
                let ok = msgs.iter().filter(|m| m.decode.crc_ok).count() as u64;
                (msgs, seen, ok)
            }
            Self::DjiDroneid(dec) => {
                let bursts = if end { dec.flush() } else { dec.process(iq) };
                let seen = bursts.len() as u64;
                let ok = bursts.iter().filter(|b| b.decoded()).count() as u64;
                let msgs = bursts
                    .iter()
                    .map(|b| xng_mode_droneid::to_message(b, freq, prov.clone()))
                    .collect();
                (msgs, seen, ok)
            }
            Self::RidBt(dec) => {
                // Every advertising packet on the channel counts as seen;
                // the ones that are Remote ID and decode are the good ones.
                let before = dec.packets_seen();
                let msgs = if end { dec.flush(prov) } else { dec.process(iq, prov) };
                let ok = msgs.len() as u64;
                (msgs, (dec.packets_seen() - before).max(ok), ok)
            }
            Self::Adsl(dec, fanet) => {
                let frames = dec.process(iq);
                let mut seen = frames.len() as u64;
                let mut ok = seen;
                // A Traffic Uplink packet carries several aircraft: one
                // message each.
                let mut msgs: Vec<Message> = frames
                    .iter()
                    .flat_map(|f| xng_mode_adsl::to_messages(f, freq, prov.clone()))
                    .collect();
                if let Some(fd) = fanet {
                    let bad_before = fd.crc_failures;
                    let lora = fd.process(iq);
                    ok += lora.len() as u64;
                    seen += lora.len() as u64 + (fd.crc_failures - bad_before);
                    let level = fd.level_dbfs();
                    msgs.extend(lora.iter().map(|f| xng_mode_lora::to_message(f, freq, level, prov.clone())));
                }
                (msgs, seen, ok)
            }
            Self::Atcs(dec) => {
                let decoded = dec.process(iq);
                let seen = decoded.len() as u64;
                let crc_ok = decoded.iter().filter(|d| d.frame.packet_crc_ok).count() as u64;
                let level = dec.level_dbfs();
                // Idle frames from the base count as seen, not as messages.
                let msgs = decoded
                    .iter()
                    .filter(|d| d.is_message())
                    .map(|d| xng_mode_atcs::to_message(d, freq, level, prov.clone()))
                    .collect();
                (msgs, seen, crc_ok)
            }
            Self::Wspr(dec) => {
                let decoded = dec.process(iq);
                let level = dec.level_dbfs();
                let seen = decoded.len() as u64;
                let msgs = decoded.iter().map(|d| xng_mode_wspr::to_message(d, freq, level, prov.clone())).collect();
                (msgs, seen, seen)
            }
            Self::Ft8(dec) => {
                let decoded = dec.process(iq);
                let level = dec.level_dbfs();
                let seen = decoded.len() as u64;
                let msgs = decoded.iter().map(|d| xng_mode_ft8::to_message(d, freq, level, prov.clone())).collect();
                (msgs, seen, seen)
            }
            Self::Itc(dec) => {
                // Bursts with a valid header count as seen; only CRC-good
                // ones become messages.
                let decoded = dec.process(iq);
                let seen = decoded.len() as u64;
                let msgs: Vec<Message> = decoded
                    .iter()
                    .filter(|d| d.crc_ok())
                    .map(|d| xng_mode_itc::to_message(d, freq, prov.clone()))
                    .collect();
                let ok = msgs.len() as u64;
                (msgs, seen, ok)
            }
            Self::Aprs(dec) => {
                let frames = dec.process(iq);
                let seen = frames.len() as u64;
                let level = dec.level_dbfs();
                let msgs = frames
                    .iter()
                    .map(|f| xng_mode_aprs::to_message(f, freq, level, prov.clone()))
                    .collect();
                (msgs, seen, seen)
            }
            Self::Pocsag(dec) => {
                let frames = dec.process(iq);
                let seen = frames.len() as u64;
                let level = dec.level_dbfs();
                let msgs = frames
                    .iter()
                    .map(|f| xng_mode_pocsag::to_message(f, freq, level, prov.clone()))
                    .collect();
                (msgs, seen, seen)
            }
            Self::Eot(dec) => {
                let frames = dec.process(iq);
                let commands = dec.take_commands();
                let seen = (frames.len() + commands.len()) as u64;
                let level = dec.level_dbfs();
                // The 144-bit telemetry layout is only sent by the rear unit
                // (EOT -> HOT); the head end's commands (HOT -> EOT, S-5701)
                // have their own layout.
                let mut msgs: Vec<Message> = frames
                    .iter()
                    .map(|f| xng_mode_eot::to_message(f, freq, level, false, prov.clone()))
                    .collect();
                msgs.extend(
                    commands
                        .iter()
                        .map(|c| xng_mode_eot::command_to_message(c, freq, level, prov.clone())),
                );
                (msgs, seen, seen)
            }
            Self::Flex(dec) => {
                let frames = dec.process(iq);
                let seen = frames.len() as u64;
                let level = dec.level_dbfs();
                let msgs: Vec<Message> = frames
                    .iter()
                    .map(|f| xng_mode_flex::to_message(f, freq, level, prov.clone()))
                    .collect();
                let ok = msgs.iter().filter(|m| m.decode.crc_ok).count() as u64;
                (msgs, seen, ok)
            }
            Self::Vdes(dec) => {
                let frames = dec.process(iq);
                let seen = frames.len() as u64;
                let level = dec.level_dbfs();
                // to_message returns None for frames whose ASM payload doesn't
                // decode; count those as seen-but-not-message.
                let msgs: Vec<Message> = frames
                    .iter()
                    .filter_map(|f| xng_mode_vdes::to_message(f, freq, level, prov.clone()))
                    .collect();
                (msgs, seen, seen)
            }
            Self::DroneRf(dec) => {
                let det = dec.process(iq);
                let seen = det.len() as u64;
                let level = dec.level_dbfs();
                let msgs = det
                    .iter()
                    .map(|d| xng_mode_dronerf::to_message(d, level, prov.clone()))
                    .collect();
                (msgs, seen, seen)
            }
            Self::Dme(dec) => {
                let events = dec.process(iq);
                let seen = events.len() as u64;
                let level = dec.level_dbfs();
                let msgs = events
                    .iter()
                    .map(|e| xng_mode_dme::to_message(e, freq, level, prov.clone()))
                    .collect();
                (msgs, seen, seen)
            }
            Self::Time(dec) => {
                let frames = dec.process(iq);
                let seen = frames.len() as u64;
                // Only redundancy/sync-validated frames are emitted; count the
                // valid ones as CRC-ok.
                let ok = frames.iter().filter(|f| f.valid).count() as u64;
                let level = dec.level_dbfs();
                let msgs = frames
                    .iter()
                    .map(|f| xng_mode_time::to_message(f, freq, level, prov.clone()))
                    .collect();
                (msgs, seen, ok)
            }
            Self::Ble(dec) => {
                let seen_before = dec.frames_seen;
                let frames = if end { dec.flush() } else { dec.process(iq) };
                let noise = dec.noise_dbfs();
                let mut msgs: Vec<Message> = Vec::with_capacity(frames.len());
                for f in &frames {
                    msgs.push(xng_mode_bluetooth::ble_to_message(f, freq, noise, prov.clone()));
                    // A drone flown over Bluetooth, named by what it advertises.
                    msgs.extend(dec.drone_sighting(f, freq, noise, prov.clone()));
                }
                (msgs, dec.frames_seen - seen_before, frames.len() as u64)
            }
            Self::BtClassic(dec) => {
                // "Seen" counts access codes of any LAP; "ok" the sightings
                // that passed confirmation and were reported.
                let seen_before = dec.frames_seen;
                let sightings = if end { dec.flush() } else { dec.process(iq) };
                let noise = dec.noise_dbfs();
                let msgs: Vec<Message> = sightings
                    .iter()
                    .map(|s| xng_mode_bluetooth::classic_to_message(s, freq, noise, prov.clone()))
                    .collect();
                (msgs, dec.frames_seen - seen_before, sightings.len() as u64)
            }
            Self::Lora(dec) => {
                let bad_before = dec.crc_failures;
                let frames = dec.process(iq);
                let ok = frames.len() as u64;
                let seen = ok + (dec.crc_failures - bad_before);
                let level = dec.level_dbfs();
                // A FANET frame from a UAV is also a drone detection.
                let msgs = frames
                    .iter()
                    .flat_map(|f| {
                        std::iter::once(xng_mode_lora::to_message(f, freq, level, prov.clone()))
                            .chain(xng_mode_lora::to_drone_message(f, freq, level, prov.clone()))
                    })
                    .collect();
                (msgs, seen, ok)
            }
            Self::Ble5(dec) => {
                let bad_before = dec.crc_failures;
                let reports = if end { dec.flush() } else { dec.process(iq) };
                let ok = reports.len() as u64;
                let seen = ok + (dec.crc_failures - bad_before);
                let now = chrono::Utc::now();
                let msgs = reports
                    .iter()
                    .map(|r| xng_mode_ble5::to_message(r, now, prov.clone()))
                    .collect();
                (msgs, seen, ok)
            }
            // One observation per report interval; one with a carrier counts
            // as a good frame.
            Self::Navaid(dec) => {
                let obs = dec.process(iq);
                let ok = obs.iter().filter(|o| o.status != xng_mode_navaid::NavaidStatus::NoSignal).count() as u64;
                let msgs = obs.iter().map(|o| xng_mode_navaid::to_message(o, freq, prov.clone())).collect();
                (msgs, obs.len() as u64, ok)
            }
        }
    }

    /// Decode a capture chunk for every channel this decoder serves (`freqs`,
    /// global indices starting at `base_index`), pushing one `ChannelOut` per
    /// channel in channel order. EVERY channel is reported each chunk (quiet
    /// ones with no messages and zero counts) so the caller refreshes live
    /// level/count metrics for all of them.
    fn run(
        &mut self,
        iq: &[Complex<f32>],
        block: Option<&xng_sdr::SharedBlock>,
        freqs: &[u64],
        base_index: usize,
        base: &SharedProvenance,
        out: &mut Vec<ChannelOut>,
    ) {
        if let Self::AirbandSet(set) = self {
            // Every channel comes back each chunk, in channel order.
            let prov = |k: usize, freq| base.for_channel(base_index + k, freq, xng_mode_airband::CHANNEL_RATE);
            let results = match shared_spectrum(block, set.decoder().fastconv()) {
                Some((b, bins)) => set.process_spectrum(b.index, bins, b.real, prov).expect("fast-convolution front end"),
                None => set.process(iq, prov),
            };
            for (_k, freq, level, msgs, seen, ok) in results {
                out.push(ChannelOut { freq, level, msgs, seen, ok });
            }
            return;
        }
        if let Self::SondeScan(scan) = self {
            let freq = freqs[0];
            let mut msgs = Vec::new();
            for f in scan.process(iq) {
                let prov = base.for_channel(base_index, f.freq_hz, xng_mode_sonde::CHANNEL_RATE);
                let m = f.decoded.to_message(f.freq_hz, f.level_dbfs, prov);
                if let MessageBody::Sonde { kind, details } = &m.body {
                    let encrypted = details.get("encrypted").and_then(|v| v.as_bool()) == Some(true);
                    scan.note_frame(f.freq_hz, kind, details.get("serial").and_then(|v| v.as_str()), encrypted);
                }
                msgs.push(m);
            }
            for e in scan.take_events() {
                crate::sonde_scan::log_event(&e);
            }
            crate::sonde_scan::publish_status(freq, scan.status());
            let seen = msgs.len() as u64;
            let ok = msgs.iter().filter(|m| m.decode.crc_ok).count() as u64;
            out.push(ChannelOut { freq, level: scan.level_dbfs(), msgs, seen, ok });
            return;
        }
        // On a capture cut into shared overlap-save blocks, a fast-convolution
        // front end on the blocks' geometry reads the block's transform,
        // computed once for every session (`SharedBlock::spectrum_or`).
        if let Self::AcarsShared(dec) = self {
            let decoded = match shared_spectrum(block, dec.fastconv()) {
                Some((b, bins)) => dec.process_spectrum(b.index, bins).expect("fast-convolution front end"),
                None => dec.process(iq),
            };
            acars_shared_out(dec, decoded, freqs, base_index, base, out);
            return;
        }
        if let Self::Vdl2Shared(dec) = self {
            let decoded = match shared_spectrum(block, dec.fastconv()) {
                Some((b, bins)) => {
                    dec.process_spectrum(b.index, bins, b.real).expect("fast-convolution front end")
                }
                None => dec.process(iq),
            };
            vdl2_shared_out(dec, decoded, freqs, base_index, base, out);
            return;
        }
        if let Self::AeroShared(dec) = self {
            let decoded = match shared_spectrum(block, dec.fastconv()) {
                Some((b, bins)) => dec.process_spectrum(b.index, bins).expect("fast-convolution front end"),
                None => dec.process(iq),
            };
            aero_shared_out(dec, decoded, freqs, base_index, base, out);
            return;
        }
        if let Self::StdCShared(dec) = self {
            let decoded = match shared_spectrum(block, dec.fastconv()) {
                Some((b, bins)) => dec.process_spectrum(b.index, bins).expect("fast-convolution front end"),
                None => dec.process(iq),
            };
            stdc_shared_out(dec, decoded, freqs, base_index, base, out);
            return;
        }
        let freq = freqs[0];
        let prov = base.for_channel(base_index, freq, self.channel_rate());
        let (msgs, seen, ok) = self.process(iq, freq, &prov, false);
        out.push(ChannelOut { freq, level: self.level(), msgs, seen, ok });
    }
}

impl ModeChannel {
    /// Whether the decoder reads the transforms of shared blocks of this
    /// geometry `(N, overlap)`, rather than their samples.
    fn reads_spectrum(&self, blocks: (usize, usize)) -> bool {
        let front = match self {
            Self::AcarsShared(d) => d.fastconv(),
            Self::Vdl2Shared(d) => d.fastconv(),
            Self::AeroShared(d) => d.fastconv(),
            Self::StdCShared(d) => d.fastconv(),
            Self::AirbandSet(s) => s.decoder().fastconv(),
            _ => None,
        };
        front.is_some_and(|f| (f.plan().n, f.plan().v) == blocks)
    }
}

/// A shared block and its transform, when `front` reads blocks of that
/// geometry (a fallback front end with its own plan reads the samples).
fn shared_spectrum<'b>(
    block: Option<&'b xng_sdr::SharedBlock>,
    front: Option<&xng_dsp::FastConvDdc>,
) -> Option<(&'b xng_sdr::SharedBlock, &'b [Complex<f32>])> {
    let (b, f) = (block?, front?);
    let p = f.plan();
    if p.n != b.samples.len() || p.v != b.overlap {
        return None;
    }
    Some((b, b.spectrum_or(|x| f.transform(x))))
}

/// One `ChannelOut` per channel of a multi-channel ACARS decoder from what
/// it decoded. `decoded` holds only channels that decoded a frame, sorted by
/// channel index; walk it alongside k so quiet channels are still reported.
fn acars_shared_out(
    dec: &AcarsMultiChannelDecoder,
    decoded: Vec<(usize, Vec<xng_mode_acars::frame::AcarsFrame>)>,
    freqs: &[u64],
    base_index: usize,
    base: &SharedProvenance,
    out: &mut Vec<ChannelOut>,
) {
    let mut decoded = decoded.into_iter().peekable();
    for (k, &freq) in freqs.iter().enumerate() {
        let frames = match decoded.peek() {
            Some((ci, _)) if *ci == k => decoded.next().map(|(_, f)| f).unwrap_or_default(),
            _ => Vec::new(),
        };
        let (level, noise) = (dec.level_dbfs(k), dec.noise_dbfs(k));
        let prov = base.for_channel(base_index + k, freq, xng_mode_acars::CHANNEL_RATE);
        let seen = frames.len() as u64;
        let ok = frames.iter().filter(|f| f.crc_ok).count() as u64;
        let msgs: Vec<Message> = frames
            .iter()
            .map(|f| xng_mode_acars::to_message(f, freq, level, noise, prov.clone()))
            .collect();
        out.push(ChannelOut { freq, level, msgs, seen, ok });
    }
}

/// One `ChannelOut` per channel of a multi-channel Aero decoder, which
/// returns every channel, in channel order, each block.
fn aero_shared_out(
    dec: &AeroMultiChannelDecoder,
    decoded: Vec<Vec<xng_mode_aero::AeroEvent>>,
    freqs: &[u64],
    base_index: usize,
    base: &SharedProvenance,
    out: &mut Vec<ChannelOut>,
) {
    for (k, (events, &freq)) in decoded.into_iter().zip(freqs).enumerate() {
        let level = dec.level_dbfs(k);
        let prov = base.for_channel(base_index + k, freq, xng_mode_aero::oqpsk::CHANNEL_RATE_HR);
        let seen = events.len() as u64;
        let ok = events.iter().filter(|e| e.acars.as_ref().map(|a| a.crc_ok).unwrap_or(true)).count() as u64;
        let msgs = events.iter().map(|e| xng_mode_aero::to_message(e, freq, level, prov.clone())).collect();
        out.push(ChannelOut { freq, level, msgs, seen, ok });
    }
}

/// As [`aero_shared_out`], for a multi-channel STD-C decoder.
fn stdc_shared_out(
    dec: &StdcMultiChannelDecoder,
    decoded: Vec<Vec<xng_mode_stdc::packet::StdcPacket>>,
    freqs: &[u64],
    base_index: usize,
    base: &SharedProvenance,
    out: &mut Vec<ChannelOut>,
) {
    for (k, (packets, &freq)) in decoded.into_iter().zip(freqs).enumerate() {
        let level = dec.level_dbfs(k);
        let prov = base.for_channel(base_index + k, freq, xng_mode_stdc::CHANNEL_RATE);
        let seen = packets.len() as u64;
        let ok = packets.iter().filter(|p| p.checksum_ok).count() as u64;
        let msgs = packets.iter().map(|p| xng_mode_stdc::to_message(p, freq, level, prov.clone())).collect();
        out.push(ChannelOut { freq, level, msgs, seen, ok });
    }
}

/// As [`acars_shared_out`], for a multi-channel VDL2 decoder.
fn vdl2_shared_out(
    dec: &Vdl2MultiChannelDecoder,
    decoded: Vec<(usize, Vec<xng_mode_vdl2::Vdl2Frame>)>,
    freqs: &[u64],
    base_index: usize,
    base: &SharedProvenance,
    out: &mut Vec<ChannelOut>,
) {
    let mut decoded = decoded.into_iter().peekable();
    for (k, &freq) in freqs.iter().enumerate() {
        let frames = match decoded.peek() {
            Some((ci, _)) if *ci == k => decoded.next().map(|(_, f)| f).unwrap_or_default(),
            _ => Vec::new(),
        };
        let prov = base.for_channel(base_index + k, freq, dec.channel_rate());
        out.push(vdl2_channel_out(&frames, freq, dec.level_dbfs(k), &prov));
    }
}

/// One channel's VDL2 frames as its `ChannelOut`.
fn vdl2_channel_out(frames: &[xng_mode_vdl2::Vdl2Frame], freq: u64, level: f32, prov: &Provenance) -> ChannelOut {
    let seen = frames.len() as u64;
    let ok = frames.iter().filter(|f| f.acars.as_ref().map(|a| a.crc_ok).unwrap_or(true)).count() as u64;
    let msgs = frames.iter().map(|f| xng_mode_vdl2::to_message(f, freq, level, prov.clone())).collect();
    ChannelOut { freq, level, msgs, seen, ok }
}

/// Wideband Iridium frames as messages: each burst's offset from the capture
/// centre and the signal level when its burst finished.
fn iridium_wide_messages(
    frames: &[(f64, f32, xng_mode_iridium::ira::IridiumFrame)],
    freq: u64,
    prov: &Provenance,
) -> Vec<Message> {
    frames
        .iter()
        .map(|(off, level, f)| {
            let f_hz = (freq as i64 + off.round() as i64).max(0) as u64;
            xng_mode_iridium::to_message(f, f_hz, *level, prov.clone())
        })
        .collect()
}

impl ModeChannel {
    /// Flush whatever a decoder holds at end of stream: DME's last pairs
    /// and an ident still being keyed, a sonde frame cut short, a navaid's
    /// last partial report interval, an EOT packet still held for its
    /// trailer vote, Bluetooth and DroneID packets not yet drained.
    fn finish(&mut self, freqs: &[u64], base_index: usize, base: &SharedProvenance, out: &mut Vec<ChannelOut>) {
        // Bluetooth and DJI DroneID: drain what the decoder still holds, counted like a chunk.
        if matches!(self, Self::Ble5(_) | Self::Ble(_) | Self::BtClassic(_) | Self::DjiDroneid(_) | Self::RidBt(_)) {
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, self.channel_rate());
            // Read first: flushing pads the DroneID buffer with zeros, which lowers the level.
            let level = self.level();
            let (msgs, seen, ok) = self.process(&[], freq, &prov, true);
            out.push(ChannelOut { freq, level, msgs, seen, ok });
            return;
        }
        // Multi-channel ACARS: the fast-convolution front end's last partial block.
        if let Self::AcarsShared(dec) = self {
            let decoded = dec.finish();
            acars_shared_out(dec, decoded, freqs, base_index, base, out);
            return;
        }
        // ACARS: failures the deframer still holds back.
        if let Self::Acars(dec) = self {
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, xng_mode_acars::CHANNEL_RATE);
            let frames = dec.finish();
            let (level, noise) = (dec.level_dbfs(), dec.noise_dbfs());
            let seen = frames.len() as u64;
            let ok = frames.iter().filter(|f| f.crc_ok).count() as u64;
            let msgs = frames.iter().map(|f| xng_mode_acars::to_message(f, freq, level, noise, prov.clone())).collect();
            out.push(ChannelOut { freq, level, msgs, seen, ok });
            return;
        }
        // VDL2: a timing retry, or a burst cut off, still waiting on samples.
        if let Self::Vdl2(dec) = self {
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, dec.channel_rate());
            let frames = dec.finish();
            out.push(vdl2_channel_out(&frames, freq, dec.level_dbfs(), &prov));
            return;
        }
        // Multi-channel VDL2: the front end's last partial block, then each demod's held burst. One row per
        // channel, in order: rows map to channels by position.
        if let Self::Vdl2Shared(dec) = self {
            let decoded = dec.finish();
            vdl2_shared_out(dec, decoded, freqs, base_index, base, out);
            return;
        }
        // STD-C: group calls whose end hasn't come.
        if let Self::StdC(dec) = self {
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, xng_mode_stdc::CHANNEL_RATE);
            let packets = dec.finish();
            let level = dec.level_dbfs();
            let seen = packets.len() as u64;
            let ok = packets.iter().filter(|p| p.checksum_ok).count() as u64;
            let msgs = packets.iter().map(|p| xng_mode_stdc::to_message(p, freq, level, prov.clone())).collect();
            out.push(ChannelOut { freq, level, msgs, seen, ok });
            return;
        }
        // Multi-channel Aero and STD-C: the front end's last partial block, then STD-C's open group calls.
        if let Self::AeroShared(dec) = self {
            let decoded = dec.finish();
            aero_shared_out(dec, decoded, freqs, base_index, base, out);
            return;
        }
        if let Self::StdCShared(dec) = self {
            let decoded = dec.finish();
            stdc_shared_out(dec, decoded, freqs, base_index, base, out);
            return;
        }
        if let Self::IridiumWide(dec) = self {
            // Bursts still demodulating on the worker pool at end of stream.
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, xng_mode_iridium::CHANNEL_RATE);
            let frames = dec.finish();
            let seen = frames.len() as u64;
            let msgs = iridium_wide_messages(&frames, freq, &prov);
            out.push(ChannelOut { freq, level: dec.level_dbfs(), msgs, seen, ok: seen });
            return;
        }
        if let Self::AirbandSet(set) = self {
            let results = set.finish(|k, freq| base.for_channel(base_index + k, freq, xng_mode_airband::CHANNEL_RATE));
            for (_k, freq, level, msgs, seen, ok) in results {
                out.push(ChannelOut { freq, level, msgs, seen, ok });
            }
            return;
        }
        if let Self::Sonde(dec) = self {
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, xng_mode_sonde::CHANNEL_RATE);
            let decoded = dec.finish();
            let level = dec.level_dbfs();
            let seen = decoded.len() as u64;
            let msgs: Vec<Message> = decoded.iter().map(|d| d.to_message(freq, level, prov.clone())).collect();
            let ok = msgs.iter().filter(|m| m.decode.crc_ok).count() as u64;
            out.push(ChannelOut { freq, level, msgs, seen, ok });
            return;
        }
        if let Self::SondeScan(scan) = self {
            // Each frame keeps the frequency of the channel that read it.
            let mut msgs = Vec::new();
            for f in scan.finish() {
                let prov = base.for_channel(base_index, f.freq_hz, xng_mode_sonde::CHANNEL_RATE);
                let m = f.decoded.to_message(f.freq_hz, f.level_dbfs, prov);
                if let MessageBody::Sonde { kind, details } = &m.body {
                    let encrypted = details.get("encrypted").and_then(|v| v.as_bool()) == Some(true);
                    scan.note_frame(f.freq_hz, kind, details.get("serial").and_then(|v| v.as_str()), encrypted);
                }
                msgs.push(m);
            }
            crate::sonde_scan::publish_status(freqs[0], scan.status());
            let seen = msgs.len() as u64;
            let ok = msgs.iter().filter(|m| m.decode.crc_ok).count() as u64;
            out.push(ChannelOut { freq: freqs[0], level: scan.level_dbfs(), msgs, seen, ok });
            return;
        }
        if let Self::Wspr(dec) = self {
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, xng_mode_wspr::CHANNEL_RATE);
            let decoded = dec.finish();
            let level = dec.level_dbfs();
            let seen = decoded.len() as u64;
            let msgs = decoded.iter().map(|d| xng_mode_wspr::to_message(d, freq, level, prov.clone())).collect();
            out.push(ChannelOut { freq, level, msgs, seen, ok: seen });
            return;
        }
        if let Self::Ft8(dec) = self {
            // The last period, and any still being decoded.
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, xng_mode_ft8::CHANNEL_RATE);
            let decoded = dec.finish();
            let level = dec.level_dbfs();
            let seen = decoded.len() as u64;
            let msgs = decoded.iter().map(|d| xng_mode_ft8::to_message(d, freq, level, prov.clone())).collect();
            out.push(ChannelOut { freq, level, msgs, seen, ok: seen });
            return;
        }
        if let Self::DroneRf(dec) = self {
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, dec.sample_rate());
            let det = dec.finish();
            let level = dec.level_dbfs();
            let seen = det.len() as u64;
            let msgs = det.iter().map(|d| xng_mode_dronerf::to_message(d, level, prov.clone())).collect();
            out.push(ChannelOut { freq, level, msgs, seen, ok: seen });
            return;
        }
        if let Self::DroneLink(dec, hand) = self {
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, dec.sample_rate());
            let mut msgs: Vec<Message> = dec
                .finish(None)
                .iter()
                .filter_map(|e| drone_link_message(e, freq, &prov))
                .collect();
            msgs.extend(hand.finish(&prov));
            let seen = msgs.len() as u64;
            out.push(ChannelOut { freq, level: dec.level_dbfs(), msgs, seen, ok: seen });
            return;
        }
        if let Self::Fpv(det) = self {
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, det.sample_rate());
            let events = det.finish();
            let msgs = fpv_messages(det, &events, freq, &prov);
            let seen = msgs.len() as u64;
            out.push(ChannelOut { freq, level: det.level_dbfs(), msgs, seen, ok: seen });
            return;
        }
        if let Self::Eot(dec) = self {
            // Packets still held for the trailer vote when the input ended.
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, xng_mode_eot::CHANNEL_RATE);
            let level = dec.level_dbfs();
            let msgs: Vec<Message> = dec
                .finish()
                .iter()
                .map(|f| xng_mode_eot::to_message(f, freq, level, false, prov.clone()))
                .collect();
            let seen = msgs.len() as u64;
            out.push(ChannelOut { freq, level, msgs, seen, ok: seen });
            return;
        }
        if let Self::Navaid(dec) = self {
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, xng_mode_navaid::CHANNEL_RATE);
            let level = dec.level_dbfs();
            let obs: Vec<_> = dec.finish().into_iter().collect();
            let ok = obs.iter().filter(|o| o.status != xng_mode_navaid::NavaidStatus::NoSignal).count() as u64;
            let msgs = obs.iter().map(|o| xng_mode_navaid::to_message(o, freq, prov.clone())).collect();
            out.push(ChannelOut { freq, level, msgs, seen: obs.len() as u64, ok });
            return;
        }
        if let Self::Navtex(dec) = self {
            // A message cut short by the end of the recording.
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, xng_mode_navtex::CHANNEL_RATE);
            let level = dec.level_dbfs();
            let msgs: Vec<Message> = dec
                .flush()
                .iter()
                .map(|f| xng_mode_navtex::to_message(f, freq, level, prov.clone()))
                .collect();
            let seen = msgs.len() as u64;
            let ok = msgs.iter().filter(|m| m.decode.crc_ok).count() as u64;
            out.push(ChannelOut { freq, level, msgs, seen, ok });
            return;
        }
        if let Self::Flex(dec) = self {
            // Pages still waiting for a fragment when the recording ended.
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, xng_mode_flex::CHANNEL_RATE);
            let level = dec.level_dbfs();
            let frames = dec.flush();
            let seen = frames.len() as u64;
            let msgs: Vec<Message> =
                frames.iter().map(|f| xng_mode_flex::to_message(f, freq, level, prov.clone())).collect();
            let ok = msgs.iter().filter(|m| m.decode.crc_ok).count() as u64;
            out.push(ChannelOut { freq, level, msgs, seen, ok });
            return;
        }
        if let Self::Pocsag(dec) = self {
            // A batch cut short by the end of the recording, and the message
            // it holds.
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, xng_mode_pocsag::CHANNEL_RATE);
            let level = dec.level_dbfs();
            let frames = dec.flush();
            let seen = frames.len() as u64;
            let msgs: Vec<Message> =
                frames.iter().map(|f| xng_mode_pocsag::to_message(f, freq, level, prov.clone())).collect();
            let ok = msgs.iter().filter(|m| m.decode.crc_ok).count() as u64;
            out.push(ChannelOut { freq, level, msgs, seen, ok });
            return;
        }
        if let Self::Dme(dec) = self {
            let freq = freqs[0];
            let prov = base.for_channel(base_index, freq, xng_mode_dme::CHANNEL_RATE);
            let events = dec.finish(None);
            let level = dec.level_dbfs();
            let seen = events.len() as u64;
            let msgs = events
                .iter()
                .map(|e| xng_mode_dme::to_message(e, freq, level, prov.clone()))
                .collect();
            out.push(ChannelOut { freq, level, msgs, seen, ok: seen });
        }
    }
}

/// The provenance fields common to every channel of a session; the per-channel
/// `ChannelInfo` is filled in per frame for shared decoders.
pub(crate) struct SharedProvenance {
    station: StationIdentity,
    app: AppInfo,
    sdr: Option<SdrInfo>,
}

impl SharedProvenance {
    pub(crate) fn for_channel(&self, index: usize, freq: u64, channel_rate: f64) -> Provenance {
        Provenance {
            station: self.station.clone(),
            app: self.app.clone(),
            sdr: self.sdr.clone(),
            channel: Some(ChannelInfo {
                index: index as u32,
                frequency_hz: freq,
                sample_rate: channel_rate,
            }),
        }
    }
}

/// Spawn the configured output sinks on the current tokio runtime.
/// JSON descriptor of one decode session for the dashboard / `xng status`.
pub(crate) fn session_descriptor(
    sdr: &Option<SdrInfo>,
    mode: Mode,
    center_hz: u64,
    channels_hz: &[u64],
    sample_rate: f64,
    receiver_pos: Option<(f64, f64)>,
) -> serde_json::Value {
    let (selector, serial) = match sdr {
        Some(s) => (s.id.clone(), s.serial.clone().or_else(|| parse_serial(&s.id))),
        None => ("file".to_string(), None),
    };
    let mut d = serde_json::json!({
        "sdr": selector,
        "serial": serial,
        "mode": mode.as_str(),
        "center_mhz": center_hz as f64 / 1e6,
        "channels": channels_hz.iter().map(|c| *c as f64 / 1e6).collect::<Vec<_>>(),
        "sample_rate": sample_rate,
        // The part of the band the radio passes cleanly.
        "usable_hz": crate::sdr_defaults::usable_width(&selector, sample_rate),
    });
    // Receiver position (from `receiver-pos`) so the dashboard can pin the station.
    if let Some((lat, lon)) = receiver_pos {
        d["receiver_pos"] = serde_json::json!([lat, lon]);
    }
    d
}

/// Pull `serial=…` out of a SoapySDR-style selector string.
fn parse_serial(selector: &str) -> Option<String> {
    selector.split(',').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k.trim() == "serial").then(|| v.trim().to_string())
    })
}

/// Spawn the configured output sinks (console, files, feeds, servers,
/// dashboard) on the current tokio runtime, each subscribed to `bus`.
pub(crate) fn spawn_outputs(
    bus: &MessageBus,
    outputs: &OutputConfig,
    station: &StationIdentity,
    sessions: &[serde_json::Value],
) -> Vec<tokio::task::JoinHandle<Result<(), std::io::Error>>> {
    spawn_named_outputs(bus, outputs, station, sessions).into_iter().map(|(_, t)| t).collect()
}

/// [`spawn_outputs`], each task with its output's name.
pub(crate) fn spawn_named_outputs(
    bus: &MessageBus,
    outputs: &OutputConfig,
    station: &StationIdentity,
    sessions: &[serde_json::Value],
) -> Vec<(&'static str, tokio::task::JoinHandle<Result<(), std::io::Error>>)> {
    let mut output_tasks = Vec::new();
    if outputs.console != ConsoleFormat::Off {
        output_tasks.push(("console", tokio::spawn({
            let rx = bus.subscribe();
            let fmt = outputs.console;
            async move {
                console::run(rx, fmt).await;
                Ok::<(), std::io::Error>(())
            }
        })));
    }
    if let Some(path) = outputs.jsonl.clone() {
        let rx = bus.subscribe();
        output_tasks.push(("jsonl", tokio::spawn(async move { jsonl::run(rx, &path).await })));
    }
    for target in outputs.udp.clone() {
        let rx = bus.subscribe();
        output_tasks.push(("udp", tokio::spawn(acarsdec_json::run(rx, target))));
    }
    for sink in outputs.hfdl.clone() {
        let rx = bus.subscribe();
        output_tasks.push(("hfdl", tokio::spawn(crate::outputs::hfdl_output::run(rx, sink))));
    }
    if let Some(router) = outputs.airframes.clone() {
        if !router.is_empty() {
            let rx = bus.subscribe();
            output_tasks.push(("airframes", tokio::spawn(crate::outputs::airframes::run(rx, router))));
        }
    }
    output_tasks.extend(spawn_servers(bus, outputs).into_iter().map(|t| ("server", t)));
    // One task per target: a target whose name doesn't resolve can't hold
    // up the others.
    for target in crate::outputs::nmea_udp::targets(&outputs.nmea_udp) {
        let rx = bus.subscribe();
        let tags = outputs.nmea_tag_blocks;
        output_tasks.push(("nmea-udp", tokio::spawn(crate::outputs::nmea_udp::run(rx, target, tags))));
    }
    if let Some(addr) = outputs.gsmtap.clone() {
        let rx = bus.subscribe();
        output_tasks.push(("gsmtap", tokio::spawn(crate::outputs::gsmtap::run(rx, addr))));
    }
    if let Some(addr) = outputs.http.clone() {
        let rx = bus.subscribe();
        let ident = station.ident.clone();
        let sessions = sessions.to_vec();
        let map = outputs.map.clone();
        let beast_in = outputs.beast_in.clone();
        output_tasks.push(("http", tokio::spawn(crate::outputs::http::run(rx, addr, ident, sessions, map, beast_in))));
    } else if outputs.beast_in.is_some() {
        tracing::warn!("beast-in needs the web dashboard (--http): Beast input ignored");
    }
    if let Some(url) = outputs.mqtt.clone() {
        let rx = bus.subscribe();
        let topic = outputs.mqtt_topic.clone();
        let ident = station.ident.clone();
        output_tasks.push(("mqtt", tokio::spawn(async move {
            if let Err(e) = crate::outputs::mqtt::run(rx, url, topic, ident).await {
                tracing::error!("mqtt output: {e}");
            }
            Ok(())
        })));
    }
    if !outputs.zmq.is_empty() {
        let rx = bus.subscribe();
        let endpoints = outputs.zmq.clone();
        output_tasks.push(("zmq", tokio::spawn(async move {
            if let Err(e) = crate::outputs::zmq::run(rx, endpoints).await {
                tracing::error!("zmq output: {e}");
            }
            Ok(())
        })));
    }
    let receiver = sessions.iter().find_map(|s| {
        let p = s.get("receiver_pos")?.as_array()?;
        Some((p.first()?.as_f64()?, p.get(1)?.as_f64()?))
    });
    for target in outputs.display.clone() {
        let rx = bus.subscribe();
        output_tasks.push(("display", tokio::spawn(crate::outputs::display::run(rx, target, receiver))));
    }
    // Sonde tracker (dashboard flights, history) and SondeHub/APRS uploads.
    let sonde_session = sessions.iter().any(|s| s["mode"] == "sonde");
    let mut tasks = Vec::new();
    crate::outputs::sonde::spawn(bus, &outputs.sonde, sonde_session, receiver, &mut tasks);
    output_tasks.extend(tasks.drain(..).map(|t| ("sonde", t)));
    spawn_airband_outputs(bus, &outputs.airband, station, sessions, &mut tasks);
    output_tasks.extend(tasks.into_iter().map(|t| ("airband", t)));
    output_tasks
}

/// The TCP server outputs. Unlike the rest, they don't end when the bus
/// closes.
pub(crate) fn spawn_servers(
    bus: &MessageBus,
    outputs: &OutputConfig,
) -> Vec<tokio::task::JoinHandle<Result<(), std::io::Error>>> {
    let mut tasks = Vec::new();
    if let Some(addr) = outputs.sbs.clone() {
        let rx = bus.subscribe();
        tasks.push(tokio::spawn(crate::outputs::sbs::run(rx, addr, outputs.mode_s_only)));
    }
    if let Some(addr) = outputs.beast.clone() {
        let rx = bus.subscribe();
        tasks.push(tokio::spawn(crate::outputs::beast::run(rx, addr, outputs.mode_s_only)));
    }
    use crate::outputs::uat;
    for (addr, format) in [(&outputs.uat_raw, uat::Format::Raw), (&outputs.uat_json, uat::Format::Json)] {
        if let Some(addr) = addr.clone() {
            tasks.push(tokio::spawn(uat::run(bus.subscribe(), addr, format)));
        }
    }
    if let Some(addr) = outputs.nmea_tcp.clone() {
        let rx = bus.subscribe();
        let tags = outputs.nmea_tag_blocks;
        tasks.push(tokio::spawn(crate::outputs::nmea_tcp::run(rx, addr, tags)));
    }
    tasks
}

/// Airband audio outputs. They read the audio hub and end when the bus
/// closes. Configuration errors were reported when the config was built, so
/// here they only log.
fn spawn_airband_outputs(
    bus: &MessageBus,
    o: &crate::airband::AirbandOutputs,
    station: &StationIdentity,
    sessions: &[serde_json::Value],
    tasks: &mut Vec<tokio::task::JoinHandle<Result<(), std::io::Error>>>,
) {
    if let Some(scan) = &o.scan {
        match scan.to_scan_config() {
            Ok(cfg) => {
                crate::airband::scan_stream::install(cfg);
                let rx = bus.subscribe();
                let audio = crate::airband::hub::hub().subscribe();
                tasks.push(tokio::spawn(async move {
                    tokio::select! {
                        _ = crate::airband::scan_stream::run(audio) => {}
                        _ = crate::airband::bus_closed(rx) => {}
                    }
                    Ok(())
                }));
            }
            Err(e) => tracing::error!("airband scan: {e}"),
        }
    }
    match crate::outputs::airband_record::Recorder::new(o) {
        Ok(Some(rec)) => tasks.push(tokio::spawn(crate::outputs::airband_record::run(crate::airband::hub::hub().subscribe(), bus.subscribe(), rec))),
        Ok(None) => {}
        Err(e) => tracing::error!("airband recordings: {e}"),
    }
    for t in &o.udp {
        match crate::outputs::airband_udp::parse_target(t) {
            Ok(target) => tasks.push(tokio::spawn(crate::outputs::airband_udp::run(crate::airband::hub::hub().subscribe(), bus.subscribe(), target))),
            Err(e) => tracing::error!("{e}"),
        }
    }
    for url in &o.icecast {
        #[cfg(feature = "opus")]
        match crate::outputs::airband_icecast::parse_url(url) {
            Ok(mut t) => {
                t.stream.get_or_insert(if o.scan.is_some() {
                    crate::airband::StreamId::Scan
                } else {
                    crate::airband::StreamId::Mix
                });
                tasks.push(tokio::spawn(crate::outputs::airband_icecast::run(crate::airband::hub::hub().subscribe(), bus.subscribe(), t)))
            }
            Err(e) => tracing::error!("{e}"),
        }
        #[cfg(not(feature = "opus"))]
        tracing::error!("icecast output {url}: xng was built without the `opus` feature");
    }
    // Before the ATC feed, so its OPENs announce the transcripts.
    if let Some(t) = &o.transcribe {
        let (audio, rx, weak) = (crate::airband::hub::hub().subscribe(), bus.subscribe(), bus.downgrade());
        tasks.push(tokio::spawn(crate::airband::transcribe::run(audio, rx, weak, t.clone())));
    }
    if let Some(atc) = &o.atc {
        #[cfg(feature = "opus")]
        {
            // Station position: the first session that has one.
            let pos = sessions.iter().find_map(|d| {
                let a = d.get("receiver_pos")?.as_array()?;
                Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?))
            });
            let info = crate::outputs::atc_feed::StationInfo {
                name: atc.station_name.clone().unwrap_or_else(|| station.ident.clone()),
                uuid: None,
                lat: pos.map(|p| p.0),
                lon: pos.map(|p| p.1),
                alt_m: None,
            };
            if pos.is_none() {
                tracing::info!(
                    "atc feed: no receiver position set (--receiver-pos); channels need --atc-frequency keys"
                );
            }
            tasks.push(tokio::spawn(crate::outputs::atc_feed::run(bus.subscribe(), atc.clone(), info)));
        }
        #[cfg(not(feature = "opus"))]
        {
            let _ = (atc, station, sessions);
            tracing::error!("atc feed: xng was built without the `opus` feature");
        }
    }
    let _ = (station, sessions);
}

/// Resolve when the process is asked to stop — Ctrl-C (SIGINT) or SIGTERM.
/// Handling SIGTERM matters for SDR sources: `pkill`/service stop send
/// SIGTERM, and without this the process dies before `Drop` runs, leaving
/// e.g. the Airspy still streaming so the next open finds a wedged device
/// (needs an external reset). A graceful stop lets the source close cleanly.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Spawn the interrupt handler: the first signal sets `stop` for a graceful
/// drain (sources close cleanly so the device isn't left wedged); a second
/// signal forces an immediate exit. The escape hatch matters when the decode
/// loop is blocked in a device read that never observes `stop` — without it a
/// wedged SDR traps the process until SIGKILL/SIGQUIT.
pub(crate) fn spawn_interrupt_handler(stop: Arc<AtomicBool>, what: &'static str) {
    tokio::spawn(async move {
        shutdown_signal().await;
        // Nothing before this may fail: in `xng ... 2>&1 | tee log`, Ctrl-C
        // ends tee too, and the log has nowhere to go.
        stop.store(true, Ordering::Relaxed);
        tracing::info!("interrupt received, stopping {what} (signal again to force quit)");
        // A session reading IQ from a quiet pipe is blocked in that read.
        xng_sdr::file::stop_stdin();
        shutdown_signal().await;
        let _ = std::io::Write::write_all(&mut std::io::stderr(), b"forced quit\n");
        std::process::exit(130);
    });
}

/// Drop the channels a capture can't hold (`2 * (|offset| + passband) >
/// rate`), each with a warning, so one bad channel doesn't stop the session.
/// Errors only when no channel is left. `label` prefixes the messages.
pub(crate) fn drop_out_of_capture(
    cfg: &mut SessionConfig,
    sample_rate: f64,
    capture_center: u64,
    label: &str,
) -> anyhow::Result<()> {
    cfg.channels_hz = fitting_channels(cfg, sample_rate, capture_center, label)?;
    Ok(())
}

/// The channels of `cfg` that fit the capture; see [`drop_out_of_capture`].
pub(crate) fn fitting_channels(
    cfg: &SessionConfig,
    sample_rate: f64,
    capture_center: u64,
    label: &str,
) -> anyhow::Result<Vec<u64>> {
    let before = cfg.channels_hz.len();
    let mode = cfg.mode;
    let mut channels = cfg.channels_hz.clone();
    channels.retain(|&freq| {
        let offset = freq as f64 - capture_center as f64;
        let fits = 2.0 * (offset.abs() + ModeChannel::capture_passband_hz(mode, freq)) <= sample_rate;
        if !fits {
            tracing::warn!(
                "{label}channel {:.3} MHz is outside the capture (center {:.3} MHz, rate {} S/s); skipping it",
                freq as f64 / 1e6,
                capture_center as f64 / 1e6,
                sample_rate
            );
        }
        fits
    });
    if before > 0 && channels.is_empty() {
        anyhow::bail!(
            "{label}no channel fits the capture (center {:.3} MHz, rate {} S/s)",
            capture_center as f64 / 1e6,
            sample_rate
        );
    }
    Ok(channels)
}

/// Run a decode session until the source ends or `stop` is set.
pub fn run_session(mut source: Box<dyn IqSource>, mut cfg: SessionConfig) -> anyhow::Result<()> {
    crate::airband::hub::hub().reset();
    let sample_rate = source.sample_rate();
    let capture_center = if cfg.center_hz > 0 { cfg.center_hz } else { source.center_freq_hz() };

    // Build one decoder per channel up front so config errors surface early.
    drop_out_of_capture(&mut cfg, sample_rate, capture_center, "")?;
    let mut decoders = Vec::new();
    for &freq in &cfg.channels_hz {
        let offset = freq as f64 - capture_center as f64;
        let mut dec = ModeChannel::new(cfg.mode, sample_rate, offset, freq, cfg.demod_effort, cfg.max_ppm)
            .map_err(|e| anyhow::anyhow!("channel {:.3} MHz: {e}", freq as f64 / 1e6))?;
        dec.set_receiver_position(cfg.receiver_pos);
        decoders.push(ChannelGroup { freqs: vec![freq], base_index: decoders.len(), dec });
    }
    let n_channels = decoders.len();
    decoders = collapse_shared_front_ends(decoders, sample_rate, capture_center, cfg.mode, cfg.max_ppm, source.block_plan());
    decoders = collapse_airband(decoders, sample_rate, capture_center, &cfg, source.block_plan())?;
    decoders = add_sonde_scanner(decoders, sample_rate, capture_center, &cfg)?;
    tracing::info!(
        "{} session: {} channel(s) from a {:.0} S/s capture centered at {:.3} MHz",
        cfg.mode,
        n_channels,
        sample_rate,
        capture_center as f64 / 1e6
    );

    let station = StationIdentity::new(cfg.station_ident.clone());
    let stop = Arc::new(AtomicBool::new(false));
    let live = LiveState::new();

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let bus = MessageBus::new();
        if let Some(addr) = cfg.outputs.metrics.clone() {
            let live = live.clone();
            let mode = cfg.mode.as_str().to_string();
            tokio::spawn(async move {
                if let Err(e) = crate::outputs::metrics::serve(addr, live, mode).await {
                    tracing::warn!("metrics endpoint failed: {e}");
                }
            });
        }
        let desc = vec![session_descriptor(
            &cfg.sdr,
            cfg.mode,
            capture_center,
            cfg.fixed_channels(),
            sample_rate,
            cfg.receiver_pos,
        )];
        let output_tasks = spawn_outputs(&bus, &cfg.outputs, &station, &desc);

        // Ctrl-C / SIGTERM → graceful stop, second signal forces quit.
        spawn_interrupt_handler(stop.clone(), "session");

        // DSP loop on a blocking thread.
        let decode = tokio::task::spawn_blocking({
            let bus = bus.clone();
            let stop = stop.clone();
            {
                let live = live.clone();
                // Satellite/HF ACARS blocks arrive minutes apart; VHF
                // bearers are quick (libacars timeout profiles).
                let reasm_timeout = match cfg.mode {
                    Mode::AcarsPoa | Mode::Vdl2 => 120.0,
                    _ => 660.0,
                };
                move || {
                    let mut reasm = (
                        xng_acars::reasm::Reassembler::new(reasm_timeout),
                        xng_acars::miam::FileReassembler::new(),
                    );
                    decode_loop(
                        &mut *source,
                        decoders,
                        station,
                        cfg.sdr,
                        bus,
                        stop,
                        Some((live, capture_center, sample_rate)),
                        Some(&mut reasm),
                        cfg.label_filter,
                        cfg.ais_filter,
                    )
                }
            }
        });
        let stats = decode.await?;

        drop(bus); // close the channel so outputs drain and exit
        let stats = match stats {
            Ok(stats) => {
                for t in output_tasks {
                    if let Err(e) = t.await? {
                        tracing::warn!("output error: {e}");
                    }
                }
                stats
            }
            Err(e) => {
                // A fatal read error still flushed held frames: give the outputs a bounded drain, then stop the
                // listeners (TCP, HTTP) that never finish on their own, so the error returns.
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
                for t in output_tasks {
                    let abort = t.abort_handle();
                    match tokio::time::timeout_at(deadline, t).await {
                        Ok(Ok(Err(oe))) => tracing::warn!("output error: {oe}"),
                        Err(_) => abort.abort(),
                        _ => {}
                    }
                }
                return Err(e);
            }
        };

        let voice = cfg.mode == Mode::Airband;
        for (freq, count, crc_ok) in &stats {
            if voice {
                tracing::info!("channel {:.3} MHz: {count} transmission(s)", *freq as f64 / 1e6);
            } else {
                tracing::info!(
                    "channel {:.3} MHz: {count} frame(s), {crc_ok} with valid CRC",
                    *freq as f64 / 1e6
                );
            }
        }
        let total: u64 = stats.iter().map(|s| s.1).sum();
        if voice {
            tracing::info!("session complete: {total} transmission(s)");
        } else {
            tracing::info!("session complete: {total} frame(s) decoded");
        }
        Ok(())
    })
}

pub(crate) fn decode_loop(
    source: &mut dyn IqSource,
    mut groups: Vec<ChannelGroup>,
    station: StationIdentity,
    sdr: Option<SdrInfo>,
    bus: MessageBus,
    stop: Arc<AtomicBool>,
    live: Option<(Arc<LiveState>, u64, f64)>,
    mut reasm: Option<&mut (xng_acars::reasm::Reassembler, xng_acars::miam::FileReassembler)>,
    label_filter: LabelFilter,
    ais_filter: AisFilter,
) -> anyhow::Result<Vec<(u64, u64, u64)>> {
    use std::sync::atomic::Ordering as AtomOrd;
    let mut spectrum_fft: Option<(std::sync::Arc<dyn rustfft::Fft<f32>>, Vec<f32>)> = None;
    let mut fbuf: Vec<Complex<f32>> = Vec::with_capacity(512);
    let mut chunk_count: u64 = 0;
    let mut buf = vec![Complex::new(0.0f32, 0.0f32); READ_CHUNK];
    // One stats row per CHANNEL in global (config) index order, whatever mix
    // of single- and multi-channel groups the collapse produced. Deliberate
    // differences from the old shared-ACARS special case: (a) shared-ACARS rows
    // now come out in config order (they used to be frequency-sorted and
    // appended after any per-channel rows), and (b) a frequency listed twice
    // gets two rows (it used to be merged), consistent with per-channel groups.
    let n_channels: usize = groups.iter().map(|g| g.freqs.len()).sum();
    let mut stats: Vec<(u64, u64, u64)> = vec![(0, 0, 0); n_channels];
    for g in &groups {
        for (k, &f) in g.freqs.iter().enumerate() {
            stats[g.base_index + k].0 = f;
        }
    }
    // Which radio a read error is about: a station runs several sessions,
    // and "Overflow" alone does not say which radio is dropping samples.
    let radio = {
        let mut r = sdr
            .as_ref()
            .map(|s| match &s.serial {
                Some(serial) if !serial.is_empty() => format!("{} {serial}", s.driver),
                _ => s.driver.clone(),
            })
            .unwrap_or_else(|| "radio".to_string());
        if let Some((_, center, rate)) = &live {
            r.push_str(&format!(" at {:.3} MHz, {} S/s", *center as f64 / 1e6, *rate as u64));
        }
        r
    };
    let base = SharedProvenance { station, app: AppInfo::xng(), sdr };
    let mut out: Vec<ChannelOut> = Vec::new();
    let mut consecutive_errors: u32 = 0;
    // A read error that ends the session, returned after the flush below.
    let mut fatal: Option<anyhow::Error> = None;
    let mut dedup = DedupFilter::new();
    let mut ais_gate = AisGate::default();

    // A shared capture cut into overlap-save blocks hands out whole blocks
    // (their new samples are this session's IQ); a shared capture of plain
    // chunks lends them; anything else is read into `buf`. No copy either way
    // on a shared radio.
    let block_mode = source.block_plan().is_some();
    if source.block_plan().is_some_and(|b| groups.iter().any(|g| g.dec.reads_spectrum(b))) {
        source.use_spectrum();
    }
    let lends = !block_mode && source.lends();
    // The splitter owns both the queued blocks and the unfinished hop.
    // Let it stop reading and send the tail before flushing the decoders.
    let drain = block_mode && source.drain_on_stop(stop.clone());
    while drain || !stop.load(Ordering::Relaxed) {
        let blk: Option<std::sync::Arc<xng_sdr::SharedBlock>>;
        let read: Result<&[Complex<f32>], SdrError> = if block_mode {
            match source.read_block() {
                Ok(b) => {
                    blk = Some(b);
                    Ok(blk.as_deref().map_or(&[][..], |b| b.new_samples()))
                }
                Err(e) => {
                    blk = None;
                    Err(e)
                }
            }
        } else if lends {
            blk = None;
            source.read_borrowed()
        } else {
            blk = None;
            source.read(&mut buf).map(|n| &buf[..n])
        };
        let iq: &[Complex<f32>] = match read {
            Ok(iq) => {
                consecutive_errors = 0;
                iq
            }
            Err(SdrError::EndOfStream) => break,
            Err(e) => {
                // Transient device hiccups (overflows, timeouts) are routine
                // on live streams; only give up if they persist.
                consecutive_errors += 1;
                if consecutive_errors >= 10 {
                    fatal = Some(anyhow::anyhow!("giving up after {consecutive_errors} consecutive read errors: {e}"));
                    break;
                }
                tracing::warn!("{radio}: read error ({consecutive_errors}/10): {e}");
                continue;
            }
        };
        let n = iq.len();
        if let Some((state, center_hz, sample_rate)) = &live {
            state.samples.fetch_add(n as u64, AtomOrd::Relaxed);
            chunk_count += 1;
            if chunk_count % 4 == 1 && n >= 512 && state.spectrum_wanted.load(AtomOrd::Relaxed) {
                let (fft, window) = spectrum_fft.get_or_insert_with(|| {
                    let window = (0..512)
                        .map(|k| 0.54 - 0.46 * (std::f32::consts::TAU * k as f32 / 511.0).cos())
                        .collect();
                    (rustfft::FftPlanner::new().plan_fft_forward(512), window)
                });
                fbuf.clear();
                fbuf.extend(iq[..512].iter().zip(window.iter()).map(|(&x, &w)| x * w));
                fft.process(&mut fbuf);
                // FFT-shift and convert to dB.
                let bins_db: Vec<f32> = (0..512)
                    .map(|k| {
                        let idx = (k + 256) % 512;
                        10.0 * (fbuf[idx].norm_sqr() / (512.0 * 512.0)).max(1e-12).log10()
                    })
                    .collect();
                *state.spectrum.lock().unwrap() = Some(SpectrumFrame {
                    bins_db,
                    center_hz: *center_hz,
                    span_hz: *sample_rate,
                });
            }
        }
        // A retune waits until every group has had this run of samples (it
        // may be borrowed from the source).
        let mut retune: Option<(usize, u64)> = None;
        for (gi, group) in groups.iter_mut().enumerate() {
            out.clear();
            group.dec.run(iq, blk.as_deref(), &group.freqs, group.base_index, &base, &mut out);
            for (k, co) in out.drain(..).enumerate() {
                let row = &mut stats[group.base_index + k];
                row.1 += co.seen;
                row.2 += co.ok;
                let (seen, ok) = (row.1, row.2);
                if let Some((state, _, _)) = &live {
                    let fec: u64 =
                        co.msgs.iter().map(|m| m.decode.fec_corrected.unwrap_or(0) as u64).sum();
                    state.record_fec(co.freq, fec);
                }
                for msg in co.msgs {
                    publish_msg(
                        msg, co.freq, &mut dedup, reasm.as_deref_mut(), &label_filter,
                        &ais_filter, &mut ais_gate, &live, &bus,
                    );
                }
                if let Some((state, _, _)) = &live {
                    state.record_channel(co.freq, seen, ok, co.level);
                }
            }
            // A scanning detector is done with this frequency: move the
            // radio (below). A source that cannot retune ends the scan, not
            // the session.
            if let ModeChannel::Fpv(det) = &mut group.dec {
                if let Some(hz) = det.take_retune() {
                    retune = Some((gi, hz));
                }
            }
        }
        if let Some((gi, hz)) = retune {
            if let ModeChannel::Fpv(det) = &mut groups[gi].dec {
                match source.retune(hz) {
                    Ok(()) => det.retuned(hz),
                    Err(e) => {
                        tracing::warn!(
                            "fpv scan off, watching {:.1} MHz only: {e}",
                            det.center_hz() as f64 / 1e6
                        );
                        det.scan_failed();
                    }
                }
            }
        }
    }
    // End of stream, stop or a failed source: flush decoders that hold
    // results back (what they hold came from reads that succeeded).
    for group in &mut groups {
        out.clear();
        group.dec.finish(&group.freqs, group.base_index, &base, &mut out);
        // The same accounting as a chunk's frames, so the live counters
        // match the session totals. A channel that flushed nothing keeps its
        // last live row (another session may share that frequency's row).
        for (k, co) in out.drain(..).enumerate() {
            let row = &mut stats[group.base_index + k];
            row.1 += co.seen;
            row.2 += co.ok;
            let (seen, ok) = (row.1, row.2);
            let flushed = co.seen > 0;
            if let (true, Some((state, _, _))) = (flushed, &live) {
                let fec: u64 =
                    co.msgs.iter().map(|m| m.decode.fec_corrected.unwrap_or(0) as u64).sum();
                state.record_fec(co.freq, fec);
            }
            for msg in co.msgs {
                publish_msg(
                    msg, co.freq, &mut dedup, reasm.as_deref_mut(), &label_filter,
                    &ais_filter, &mut ais_gate, &live, &bus,
                );
            }
            if let (true, Some((state, _, _))) = (flushed, &live) {
                state.record_channel(co.freq, seen, ok, co.level);
            }
        }
    }
    if let Some(e) = fatal {
        return Err(e);
    }
    Ok(stats)
}

/// Apply the full publish pipeline to one decoded message: cross-channel
/// dedup, multi-block reassembly, satellite enrichment, label/AIS filtering,
/// the per-label live tally, then publish to the bus. Called by `decode_loop`
/// for every decoded message of every channel.
#[allow(clippy::too_many_arguments)]
// The publish pipeline genuinely needs all of this session state; threading
// it as args keeps decode_loop's borrow checker happy without a context
// struct.
fn publish_msg(
    mut msg: Message,
    freq: u64,
    dedup: &mut DedupFilter,
    reasm: Option<&mut (xng_acars::reasm::Reassembler, xng_acars::miam::FileReassembler)>,
    label_filter: &LabelFilter,
    ais_filter: &AisFilter,
    ais_gate: &mut AisGate,
    live: &Option<(Arc<LiveState>, u64, f64)>,
    bus: &MessageBus,
) {
    if !skips_cross_channel_dedup(msg.mode) && dedup.is_duplicate(&msg) {
        return;
    }
    if let Some((r, files)) = reasm {
        apply_reassembly(&mut msg, r, files);
    }
    // Label Iridium ring alerts with the broadcasting satellite
    // (no-op unless a TLE satellite map was loaded at startup).
    crate::satmap::enrich(&mut msg);
    // Attribute space-based APRS (145.825 / ISS digipeat) to the
    // satellite(s) overhead (no-op unless init_aprs ran).
    crate::satmap::enrich_aprs(&mut msg);
    // Ring-alert Doppler → receiver location estimate (no-op unless enabled).
    let located = crate::doppler_locate::observe(&msg);
    if !label_filter.allows(&msg) {
        return;
    }
    // AIS output shaping (AIS-5h): type/MMSI filter, then rate
    // downsample + content dedup keyed on the message time.
    if !ais_filter.allows(&msg)
        || !ais_gate.pass(&msg, ais_filter, msg.timestamp.timestamp_millis() as f64 / 1e3)
    {
        return;
    }
    if let (Some((state, _, _)), xng_types::MessageBody::Acars(a)) = (live, &msg.body) {
        // ACARS-5.2 per-label tally — CRC-valid frames only. A bad-CRC frame
        // carries a garbled 2-byte label (raw 7-bit bytes); tallying it would
        // spawn an unbounded set of junk `label="…"` series and blow up
        // Prometheus cardinality.
        if msg.decode.crc_ok {
            state.record_acars_label(freq, &a.label);
            if let Some(app) = a.app.as_ref().map(xng_acars::structured_app) {
                if app.get("app").and_then(|v| v.as_str()) == Some("military")
                    && app.get("crc_ok").and_then(|v| v.as_bool()) == Some(true)
                {
                    state.record_acars_military(app.get("kind").and_then(|v| v.as_str()).unwrap_or(""));
                }
            }
        }
    }
    bus.publish(msg);
    if let Some(fix) = located {
        bus.publish(fix);
    }
}

/// Run several decode sessions (different modes/SDRs) in one process,
/// sharing one message bus and one set of outputs — the whole station
/// as a single unit.
pub fn run_station(sessions: Vec<(Box<dyn IqSource>, SessionConfig)>) -> anyhow::Result<()> {
    anyhow::ensure!(!sessions.is_empty(), "station config has no sessions");
    crate::airband::hub::hub().reset();

    struct Prepared {
        source: Box<dyn IqSource>,
        decoders: Vec<ChannelGroup>,
        cfg: SessionConfig,
        capture_center: u64,
    }
    let mut prepared = Vec::new();
    let mut sessions_desc = Vec::new();
    for (source, mut cfg) in sessions {
        let sample_rate = source.sample_rate();
        let capture_center =
            if cfg.center_hz > 0 { cfg.center_hz } else { source.center_freq_hz() };
        // A session none of whose channels fit is left out; the station's
        // other sessions keep running.
        let label = format!("[{}] ", cfg.mode);
        if let Err(e) = drop_out_of_capture(&mut cfg, sample_rate, capture_center, &label) {
            tracing::error!("{e}; leaving this session out");
            continue;
        }
        let mut decoders = Vec::new();
        for &freq in &cfg.channels_hz {
            let offset = freq as f64 - capture_center as f64;
            let mut dec =
                ModeChannel::new(cfg.mode, sample_rate, offset, freq, cfg.demod_effort, cfg.max_ppm)
                    .map_err(|e| anyhow::anyhow!("[{}] {:.3} MHz: {e}", cfg.mode, freq as f64 / 1e6))?;
            dec.set_receiver_position(cfg.receiver_pos);
            decoders.push(ChannelGroup { freqs: vec![freq], base_index: decoders.len(), dec });
        }
        let n_channels = decoders.len();
        decoders = collapse_shared_front_ends(decoders, sample_rate, capture_center, cfg.mode, cfg.max_ppm, source.block_plan());
        decoders = collapse_airband(decoders, sample_rate, capture_center, &cfg, source.block_plan())
            .map_err(|e| anyhow::anyhow!("[{}] {e}", cfg.mode))?;
        decoders = match add_sonde_scanner(decoders, sample_rate, capture_center, &cfg) {
            Ok(d) => d,
            Err(e) => {
                tracing::error!("[{}] {e}; leaving this session out", cfg.mode);
                continue;
            }
        };
        tracing::info!(
            "station session: {} with {} channel(s) at {:.0} S/s centered {:.3} MHz",
            cfg.mode,
            n_channels,
            sample_rate,
            capture_center as f64 / 1e6
        );
        sessions_desc.push(session_descriptor(
            &cfg.sdr,
            cfg.mode,
            capture_center,
            cfg.fixed_channels(),
            sample_rate,
            cfg.receiver_pos,
        ));
        prepared.push(Prepared { source, decoders, cfg, capture_center });
    }
    anyhow::ensure!(!prepared.is_empty(), "no station session has a channel its capture can hold");

    let station = StationIdentity::new(prepared[0].cfg.station_ident.clone());
    let stop = Arc::new(AtomicBool::new(false));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let bus = MessageBus::new();
        // One shared LiveState fed by every session's decode loop, so the
        // station's /metrics reflects real per-channel frame + per-label ACARS
        // counts (previously the served state was never updated → all zeros).
        // Only built when metrics is enabled, to keep the no-metrics path free
        // of the per-channel locking + spectrum FFT.
        let live = prepared[0].cfg.outputs.metrics.clone().map(|addr| {
            let live = LiveState::new();
            let served = live.clone();
            tokio::spawn(async move {
                if let Err(e) =
                    crate::outputs::metrics::serve(addr, served, "station".to_string()).await
                {
                    tracing::warn!("metrics endpoint failed: {e}");
                }
            });
            live
        });
        let output_tasks = spawn_outputs(&bus, &prepared[0].cfg.outputs, &station, &sessions_desc);

        // Own-ship AIVDO beacon (AIS-5c): when an own-ship MMSI is configured
        // and some session has a receiver-pos, inject a position report every
        // 30 s so it reaches the NMEA sinks / map like any AIS fix. Polls the
        // stop flag each second so it never keeps the bus open past shutdown.
        if let (Some(mmsi), Some(pos)) = (
            prepared[0].cfg.outputs.own_ship_mmsi,
            prepared.iter().find_map(|p| p.cfg.receiver_pos),
        ) {
            spawn_own_ship_beacon(&bus, &stop, &station, mmsi, pos);
        }

        spawn_interrupt_handler(stop.clone(), "station");

        let mut decode_tasks = Vec::new();
        let mut task_modes = Vec::new();
        for mut prep in prepared {
            task_modes.push(prep.cfg.mode);
            let bus = bus.clone();
            let stop = stop.clone();
            let station = station.clone();
            let live = live.clone();
            let capture_center = prep.capture_center;
            decode_tasks.push(tokio::task::spawn_blocking(move || {
                let reasm_timeout = match prep.cfg.mode {
                    Mode::AcarsPoa | Mode::Vdl2 => 120.0,
                    _ => 660.0,
                };
                let mut reasm = (
                    xng_acars::reasm::Reassembler::new(reasm_timeout),
                    xng_acars::miam::FileReassembler::new(),
                );
                let sample_rate = prep.source.sample_rate();
                let live = live.map(|l| (l, capture_center, sample_rate));
                decode_loop(
                    &mut *prep.source,
                    std::mem::take(&mut prep.decoders),
                    station,
                    prep.cfg.sdr.clone(),
                    bus,
                    stop,
                    live,
                    Some(&mut reasm),
                    prep.cfg.label_filter.clone(),
                    prep.cfg.ais_filter.clone(),
                )
            }));
        }
        let mut failed = None;
        for (t, mode) in decode_tasks.into_iter().zip(task_modes) {
            match t.await? {
                Ok(stats) => {
                    for (freq, seen, ok) in stats {
                        if mode == Mode::Airband {
                            tracing::info!("channel {:.3} MHz: {seen} transmission(s)", freq as f64 / 1e6);
                        } else {
                            tracing::info!(
                                "channel {:.3} MHz: {} frame(s), {} with valid CRC",
                                freq as f64 / 1e6,
                                seen,
                                ok
                            );
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("session ended with error: {e}");
                    failed.get_or_insert(anyhow::anyhow!("[{mode}] session ended with error: {e}"));
                }
            }
        }

        drop(bus);
        for t in output_tasks {
            if let Err(e) = t.await? {
                tracing::warn!("output error: {e}");
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(()),
        }
    })
}

/// Size the global decode worker pool (parallel channelization / burst
/// demod) to `threads` (min 1). The pool can only be sized before its first
/// use, so this returns false when it is already running.
pub fn set_decode_threads(threads: usize) -> bool {
    let sized = rayon::ThreadPoolBuilder::new().num_threads(threads.max(1)).build_global().is_ok();
    // Refused, the running pool keeps its size, and so does everything sized
    // from it.
    if sized {
        xng_dsp::set_decode_threads(threads.max(1));
    }
    sized
}

/// Own-ship AIVDO beacon (AIS-5c): inject a position report for `mmsi` at
/// `pos` every 30 s so it reaches the NMEA sinks / map like any AIS fix.
/// Polls `stop` each second so it never keeps the bus open past shutdown.
/// Must be called on a tokio runtime.
pub(crate) fn spawn_own_ship_beacon(
    bus: &MessageBus,
    stop: &Arc<AtomicBool>,
    station: &StationIdentity,
    mmsi: u32,
    (lat, lon): (f64, f64),
) {
    let (bus, stop, station) = (bus.clone(), stop.clone(), station.clone());
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        let mut n: u64 = 0;
        loop {
            tick.tick().await;
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if n % 30 == 0 {
                bus.publish(own_ship_message(mmsi, lat, lon, &station));
            }
            n += 1;
        }
    });
}

/// ACARS reassembly timeout for a mode: satellite/HF ACARS blocks arrive
/// minutes apart; VHF bearers are quick (libacars timeout profiles).
pub(crate) fn reasm_timeout_s(mode: Mode) -> f64 {
    match mode {
        Mode::AcarsPoa | Mode::Vdl2 => 120.0,
        _ => 660.0,
    }
}

/// Modes that skip [`DedupFilter`]. Their decoders already drop repeats
/// within a channel by sample time, and its wall-clock window spans far
/// more than 2.5 s of a file decoded faster than real time (~15 s at 6x),
/// so it dropped real repeats on the same channel.
/// - AIS: the same payload on channels A and B is two transmissions (base
///   stations repeat type 4/20 on both, and feeds expect both).
/// - EOT: the rear-unit and head-end channels never carry the same frame,
///   and units resend unchanged status, so a file decode dropped most
///   real repeats (it printed 43 of 288 packets from a 13-minute
///   recording).
fn skips_cross_channel_dedup(mode: Mode) -> bool {
    matches!(mode, Mode::Ais | Mode::Eot)
}

/// Suppresses cross-channel duplicates: the same transmission decoded
/// on two frequencies (ACARS uplinks especially) produces byte-identical
/// raw payloads within a short window. Keyed on the raw frame bytes.
pub(crate) struct DedupFilter {
    seen: std::collections::HashMap<u64, std::time::Instant>,
}

const DEDUP_WINDOW: std::time::Duration = std::time::Duration::from_millis(2500);

impl DedupFilter {
    pub(crate) fn new() -> Self {
        Self { seen: std::collections::HashMap::new() }
    }

    /// True when this message is a duplicate of one just published.
    pub(crate) fn is_duplicate(&mut self, msg: &Message) -> bool {
        let Some(raw) = &msg.raw else { return false };
        if raw.is_empty() {
            return false;
        }
        let now = std::time::Instant::now();
        if self.seen.len() > 1024 {
            self.seen.retain(|_, t| now.duration_since(*t) < DEDUP_WINDOW);
        }
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        raw.hash(&mut h);
        msg.mode.as_str().hash(&mut h);
        // An STD-C group call can carry the same bytes with and without its
        // (empty) last part: the whole one isn't a repeat of the other.
        if let MessageBody::StdC { details, .. } = &msg.body {
            details["complete"].as_bool().hash(&mut h);
        }
        let key = h.finish();
        match self.seen.get(&key) {
            Some(t) if now.duration_since(*t) < DEDUP_WINDOW => true,
            _ => {
                self.seen.insert(key, now);
                false
            }
        }
    }
}

/// Offer ACARS bodies to the multi-block reassembler; when a message
/// completes, replace the text with the full assembly and re-run the
/// application layer over it (long CPDLC/OHMA/MIAM payloads only decode
/// from complete text).
fn apply_reassembly(
    msg: &mut Message,
    r: &mut xng_acars::reasm::Reassembler,
    files: &mut xng_acars::miam::FileReassembler,
) {
    use xng_acars::reasm::Reasm;
    let MessageBody::Acars(core) = &mut msg.body else { return };
    if !msg.decode.crc_ok {
        return;
    }
    let now = msg.timestamp.timestamp_millis() as f64 / 1e3;
    // MIAM file transfers span many label-MA messages; on completion
    // the combined CORE PDU is attached to the closing segment.
    if core.label == "MA" {
        if let Some(tail) = core.tail.clone() {
            if let Some(pdu) = files.push(&tail, &core.text, now) {
                let mut app = core.app.take().unwrap_or_else(|| serde_json::json!({}));
                app["miam_file_complete"] = serde_json::to_value(&pdu).unwrap_or_default();
                core.app = Some(app);
            }
        }
    }
    let status = r.push(core, now);
    // Record the reassembler's verdict (libacars `assstat`) on every message
    // that passed through it, not just completed ones (ACARS-5.1).
    core.assstat = Some(status.assstat().to_string());
    if let Reasm::Complete(full) = status {
        let downlink = core.block_id.is_some_and(|b| b.is_ascii_digit());
        let dec = xng_acars::decode(&core.label, &full, downlink);
        core.text = full;
        core.reassembled = true;
        if let Some(app) = dec.app_value(downlink) {
            core.app = Some(app);
        }
    }
}

/// Build the station's own-ship AIS message (AIS-5c): an AIVDO Type 1 position
/// report carrying the receiver's own MMSI + location, so it flows to every
/// output (NMEA sinks, the map, JSONL) like any other AIS fix.
fn own_ship_message(mmsi: u32, lat: f64, lon: f64, station: &StationIdentity) -> Message {
    Message {
        mode: Mode::Ais,
        timestamp: chrono::Utc::now(),
        frequency_hz: 161_975_000,
        signal: Default::default(),
        decode: xng_types::DecodeQuality { crc_ok: true, fec_corrected: None, errors: None },
        body: MessageBody::Ais {
            nmea: vec![xng_mode_ais::own_ship_position(mmsi, lat, lon)],
            msg_type: Some(1),
            mmsi: Some(mmsi),
            details: Some(serde_json::json!({
                "mmsi": mmsi, "lat": lat, "lon": lon, "own_ship": true,
            })),
        },
        raw: None,
        source: Provenance {
            station: station.clone(),
            app: AppInfo::xng(),
            sdr: None,
            channel: None,
        },
    }
}

/// Build the per-channel decoders for a session config (shared between
/// the console runtime, the TUI and the [engine](crate::engine)). `blocks` is
/// the source's [`IqSource::block_plan`]: decoders that can read a shared
/// capture's transform.
pub(crate) fn build_decoders(
    sample_rate: f64,
    capture_center: u64,
    cfg: &SessionConfig,
    blocks: Option<(usize, usize)>,
) -> anyhow::Result<Vec<ChannelGroup>> {
    let channels = fitting_channels(cfg, sample_rate, capture_center, "")?;
    let mut decoders = Vec::new();
    for &freq in &channels {
        let offset = freq as f64 - capture_center as f64;
        let mut dec = ModeChannel::new(cfg.mode, sample_rate, offset, freq, cfg.demod_effort, cfg.max_ppm)
            .map_err(|e| anyhow::anyhow!("channel {:.3} MHz: {e}", freq as f64 / 1e6))?;
        dec.set_receiver_position(cfg.receiver_pos);
        decoders.push(ChannelGroup { freqs: vec![freq], base_index: decoders.len(), dec });
    }
    let decoders = collapse_shared_front_ends(decoders, sample_rate, capture_center, cfg.mode, cfg.max_ppm, blocks);
    let decoders = collapse_airband(decoders, sample_rate, capture_center, cfg, blocks)?;
    add_sonde_scanner(decoders, sample_rate, capture_center, cfg)
}

/// Turn detector events into messages and publish the detector's status for
/// the dashboard. `key` is the session's stats row (its first centre).
fn fpv_messages(
    det: &xng_mode_fpv::FpvDetector,
    events: &[xng_mode_fpv::FpvEvent],
    key: u64,
    prov: &Provenance,
) -> Vec<Message> {
    for e in events {
        let r = &e.report;
        match e.kind {
            xng_mode_fpv::EventKind::Detect => tracing::info!("fpv: {} (confidence {:.2}, {:.0} dB)", r.description, r.confidence, r.snr_db),
            xng_mode_fpv::EventKind::Lost => tracing::info!("fpv: lost {}", r.description),
            xng_mode_fpv::EventKind::Status => {}
        }
    }
    crate::fpv_scan::publish_status(key, det.status());
    let live = crate::video::hub().frequencies();
    events
        .iter()
        .map(|e| {
            let mut m = xng_mode_fpv::to_message(e, prov.clone());
            if e.kind != xng_mode_fpv::EventKind::Lost {
                if let Some(url) = fpv_video_url(e.report.channel_hz, e.report.center_hz, &live) {
                    if let xng_types::MessageBody::Drone { details, .. } = &mut m.body {
                        if let Some(o) = details.as_object_mut() {
                            o.insert("video_url".into(), serde_json::Value::String(url));
                        }
                    }
                }
            }
            m
        })
        .collect()
}

/// Farthest an analog-video channel may sit from a detected carrier and
/// still be showing that transmitter (FPV channels are 18 MHz or more
/// apart within a band; the picture decoder pulls in a few MHz of offset).
const FPV_VIDEO_MATCH_HZ: u64 = 4_000_000;

/// The live-view link for a detection: set only when an analog-video channel
/// is decoding that carrier, so the dashboard never links to a blank page.
fn fpv_video_url(channel_hz: u64, center_hz: u64, live: &[u64]) -> Option<String> {
    live.iter()
        .copied()
        .filter(|f| f.abs_diff(channel_hz).min(f.abs_diff(center_hz)) <= FPV_VIDEO_MATCH_HZ)
        .min_by_key(|f| f.abs_diff(center_hz))
        .map(xng_mode_atv::video_url)
}

/// FPV sessions: one detector over the whole capture, with the session's
/// settings and, when asked, a hop list to scan.
fn add_fpv_detector(
    sample_rate: f64,
    capture_center: u64,
    settings: &crate::fpv_scan::FpvSettings,
) -> anyhow::Result<Vec<ChannelGroup>> {
    let dcfg = settings.detector_config().map_err(|e| anyhow::anyhow!(e))?;
    let hops = settings.hops(sample_rate).map_err(|e| anyhow::anyhow!(e))?;
    let mut det = xng_mode_fpv::FpvDetector::new(sample_rate, capture_center, dcfg).map_err(|e| anyhow::anyhow!(e))?;
    if sample_rate < xng_mode_fpv::WIDE_RATE {
        tracing::info!(
            "fpv: {:.1} MS/s shows a slice of each transmitter; detection rests on line sync alone (8 MS/s or more sees the whole carrier)",
            sample_rate / 1e6
        );
    }
    if hops.is_empty() {
        tracing::info!("fpv: watching {:.1} MHz ± {:.1} MHz", capture_center as f64 / 1e6, sample_rate * 0.44 / 1e6);
    } else {
        tracing::info!(
            "fpv scan: {} hop(s) from {:.0} to {:.0} MHz ({})",
            hops.len(),
            hops[0] as f64 / 1e6,
            hops[hops.len() - 1] as f64 / 1e6,
            settings.scan.join(", ")
        );
        det.set_scan(hops);
    }
    crate::fpv_scan::publish_status(capture_center, det.status());
    Ok(vec![ChannelGroup { freqs: vec![capture_center], base_index: 0, dec: ModeChannel::Fpv(Box::new(det)) }])
}

/// Sonde sessions: add the band scanner (on unless turned off). Channels the
/// user listed keep their own decoders and the scanner leaves them alone;
/// channels that only came from the built-in plan are dropped, since the
/// scanner finds whatever transmits there.
fn add_sonde_scanner(
    mut groups: Vec<ChannelGroup>,
    sample_rate: f64,
    capture_center: u64,
    cfg: &SessionConfig,
) -> anyhow::Result<Vec<ChannelGroup>> {
    // The other whole-capture scanner: an FPV session is one detector.
    if cfg.mode == Mode::Fpv {
        return add_fpv_detector(sample_rate, capture_center, &cfg.fpv);
    }
    if cfg.mode != Mode::Sonde {
        return Ok(groups);
    }
    if !cfg.sonde.scan {
        anyhow::ensure!(!groups.is_empty(), "sonde scanning is off and no channels are listed");
        return Ok(groups);
    }
    let pinned: Vec<u64> = if cfg.sonde.channels_listed { cfg.channels_hz.clone() } else { Vec::new() };
    if !cfg.sonde.channels_listed {
        groups.clear();
    }
    let scan_cfg = cfg.sonde.scan_config(&pinned).map_err(|e| anyhow::anyhow!(e))?;
    match xng_mode_sonde::scanner::SondeScanner::new(sample_rate, capture_center, scan_cfg) {
        Ok(scanner) => {
            let st = scanner.status();
            let freq = (st.watch_lo_hz + st.watch_hi_hz) / 2;
            tracing::info!(
                "sonde scan: watching {:.3} to {:.3} MHz for sondes{}",
                st.watch_lo_hz as f64 / 1e6,
                st.watch_hi_hz as f64 / 1e6,
                if pinned.is_empty() {
                    String::new()
                } else {
                    format!(" ({} listed channel(s) decoded all the time)", pinned.len())
                }
            );
            let base_index = groups.iter().map(|g| g.freqs.len()).sum();
            crate::sonde_scan::publish_status(freq, st);
            groups.push(ChannelGroup { freqs: vec![freq], base_index, dec: ModeChannel::SondeScan(Box::new(scanner)) });
            Ok(groups)
        }
        Err(e) if !groups.is_empty() => {
            tracing::warn!("sonde scan off: {e}");
            Ok(groups)
        }
        Err(e) => Err(anyhow::anyhow!("sonde scan: {e}")),
    }
}

/// Fold an airband session's per-channel placeholders into one
/// [`ModeChannel::AirbandSet`] group: every channel behind one shared front
/// end (the radio's shared transform on a capture cut into `blocks`), with
/// the session's per-channel settings. Other modes pass through.
fn collapse_airband(
    decoders: Vec<ChannelGroup>,
    sample_rate: f64,
    capture_center: u64,
    cfg: &SessionConfig,
    blocks: Option<(usize, usize)>,
) -> anyhow::Result<Vec<ChannelGroup>> {
    if cfg.mode != Mode::Airband || decoders.is_empty() {
        return Ok(decoders);
    }
    let freqs: Vec<u64> = decoders.iter().flat_map(|g| g.freqs.iter().copied()).collect();
    let mut seen = std::collections::HashSet::new();
    if let Some(f) = freqs.iter().find(|&&f| !seen.insert(f)) {
        anyhow::bail!("airband channel {:.3} MHz is listed twice", *f as f64 / 1e6);
    }
    let sdr = cfg.sdr.as_ref().map(|s| s.serial.clone().unwrap_or_else(|| s.id.clone()));
    let plan = blocks.map(|(n, v)| xng_dsp::FastConvPlan { input_rate: sample_rate, n, v });
    let set = crate::airband::set::AirbandSet::new(sample_rate, capture_center, &freqs, &cfg.airband, sdr, plan)
        .map_err(|e| anyhow::anyhow!("airband: {e}"))?;
    if freqs.len() > 1 {
        let dec = set.decoder();
        tracing::info!(
            "airband: {} channels share one downconverter front end ({}{})",
            freqs.len(),
            dec.describe_front(),
            if dec.fastconv().is_some() { ", the radio's shared transform" } else { "" }
        );
    }
    Ok(vec![ChannelGroup { freqs, base_index: 0, dec: ModeChannel::AirbandSet(Box::new(set)) }])
}

/// When an ACARS, VDL2, Aero (L-band P-channel) or STD-C session has more
/// than one channel, replace the N independent per-channel groups with a
/// single shared group (`AcarsShared` / `Vdl2Shared` / `AeroShared` /
/// `StdCShared`) that uses one shared downconverter front end
/// (the CPU optimization). A single channel, or any other mode, is returned
/// unchanged. `max_ppm` is the session's VDL2 carrier-search limit, applied to
/// the shared VDL2 decoder exactly as `ModeChannel::new` applies it per channel.
///
/// On failure to build the shared decoder (e.g. a capture too narrow to span
/// every channel), the original per-channel decoders are kept — the shared
/// front end is a pure optimization, never a correctness requirement.
///
/// Other modes plug in here: add a multi-channel `ModeChannel` variant (handled
/// in `ModeChannel::run`) and a collapse rule for that mode; `decode_loop`
/// needs no changes.
fn collapse_shared_front_ends(
    decoders: Vec<ChannelGroup>,
    sample_rate: f64,
    capture_center: u64,
    mode: Mode,
    max_ppm: Option<f64>,
    blocks: Option<(usize, usize)>,
) -> Vec<ChannelGroup> {
    if decoders.len() < 2 {
        return decoders;
    }
    // On a capture cut into shared overlap-save blocks, read their transform.
    let plan = blocks.map(|(n, v)| xng_dsp::FastConvPlan { input_rate: sample_rate, n, v });
    let single = |pred: fn(&ModeChannel) -> bool| decoders.iter().all(|g| g.freqs.len() == 1 && pred(&g.dec));
    let freqs: Vec<u64> = decoders.iter().map(|g| g.freqs[0]).collect();
    let offsets: Vec<f64> = freqs.iter().map(|&f| f as f64 - capture_center as f64).collect();
    match mode {
        // Every entry is a single-channel ACARS decoder at this point.
        Mode::AcarsPoa if single(|d| matches!(d, ModeChannel::Acars(_))) => {
            let built = match &plan {
                Some(p) => AcarsMultiChannelDecoder::new_on_plan(p.clone(), &offsets).or_else(|e| {
                    tracing::warn!("ACARS: the radio's shared transform is unavailable ({e})");
                    AcarsMultiChannelDecoder::new(sample_rate, &offsets)
                }),
                None => AcarsMultiChannelDecoder::new(sample_rate, &offsets),
            };
            match built {
                Ok(dec) => {
                    tracing::info!(
                        "ACARS: {} channels share one downconverter front end ({}{})",
                        freqs.len(),
                        dec.describe_front(),
                        if plan.is_some() && dec.fastconv().is_some_and(|f| Some(f.plan()) == plan.as_ref()) {
                            ", the radio's shared transform"
                        } else {
                            ""
                        }
                    );
                    vec![ChannelGroup { freqs, base_index: 0, dec: ModeChannel::AcarsShared(dec) }]
                }
                Err(e) => {
                    tracing::warn!("shared ACARS front end unavailable ({e}); using per-channel DDCs");
                    decoders
                }
            }
        }
        Mode::Vdl2 if single(|d| matches!(d, ModeChannel::Vdl2(_))) => {
            let built = match &plan {
                Some(p) => Vdl2MultiChannelDecoder::new_on_plan(p.clone(), &offsets).or_else(|e| {
                    tracing::warn!("VDL2: the radio's shared transform is unavailable ({e})");
                    Vdl2MultiChannelDecoder::new(sample_rate, &offsets)
                }),
                None => Vdl2MultiChannelDecoder::new(sample_rate, &offsets),
            };
            match built {
                Ok(mut dec) => {
                    dec.set_max_ppm(max_ppm);
                    tracing::info!(
                        "VDL2: {} channels share one downconverter front end ({}{})",
                        freqs.len(),
                        dec.describe_front(),
                        if plan.is_some() && dec.fastconv().is_some_and(|f| Some(f.plan()) == plan.as_ref()) {
                            ", the radio's shared transform"
                        } else {
                            ""
                        }
                    );
                    vec![ChannelGroup { freqs, base_index: 0, dec: ModeChannel::Vdl2Shared(dec) }]
                }
                Err(e) => {
                    tracing::warn!("shared VDL2 front end unavailable ({e}); using per-channel DDCs");
                    decoders
                }
            }
        }
        Mode::AeroL if single(|d| matches!(d, ModeChannel::Aero(_))) => {
            let built = match &plan {
                Some(p) => AeroMultiChannelDecoder::new_on_plan(p.clone(), &offsets).or_else(|e| {
                    tracing::warn!("Aero: the radio's shared transform is unavailable ({e})");
                    AeroMultiChannelDecoder::new(sample_rate, &offsets)
                }),
                None => AeroMultiChannelDecoder::new(sample_rate, &offsets),
            };
            match built {
                Ok(dec) => {
                    tracing::info!(
                        "Aero: {} channels share one front end ({}{}), decoded in parallel",
                        freqs.len(),
                        dec.describe_front(),
                        if plan.is_some() && dec.fastconv().is_some_and(|f| Some(f.plan()) == plan.as_ref()) {
                            ", the radio's shared transform"
                        } else {
                            ""
                        }
                    );
                    vec![ChannelGroup { freqs, base_index: 0, dec: ModeChannel::AeroShared(Box::new(dec)) }]
                }
                Err(e) => {
                    tracing::warn!("shared Aero front end unavailable ({e}); using per-channel DDCs");
                    decoders
                }
            }
        }
        Mode::StdC if single(|d| matches!(d, ModeChannel::StdC(_))) => {
            let built = match &plan {
                Some(p) => StdcMultiChannelDecoder::new_on_plan(p.clone(), &offsets).or_else(|e| {
                    tracing::warn!("STD-C: the radio's shared transform is unavailable ({e})");
                    StdcMultiChannelDecoder::new(sample_rate, &offsets)
                }),
                None => StdcMultiChannelDecoder::new(sample_rate, &offsets),
            };
            match built {
                Ok(dec) => {
                    tracing::info!(
                        "STD-C: {} carriers share one front end ({}{})",
                        freqs.len(),
                        dec.describe_front(),
                        if plan.is_some() && dec.fastconv().is_some_and(|f| Some(f.plan()) == plan.as_ref()) {
                            ", the radio's shared transform"
                        } else {
                            ""
                        }
                    );
                    vec![ChannelGroup { freqs, base_index: 0, dec: ModeChannel::StdCShared(Box::new(dec)) }]
                }
                Err(e) => {
                    tracing::warn!("shared STD-C front end unavailable ({e}); using per-channel DDCs");
                    decoders
                }
            }
        }
        _ => decoders,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acars_msg(label: &str) -> Message {
        Message {
            mode: Mode::AcarsPoa,
            timestamp: chrono::Utc::now(),
            frequency_hz: 131_550_000,
            signal: Default::default(),
            decode: Default::default(),
            body: xng_types::MessageBody::Acars(xng_types::AcarsCore {
                label: label.into(),
                ..Default::default()
            }),
            raw: None,
            source: Provenance {
                station: StationIdentity::new("XX-TEST"),
                app: AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        }
    }

    fn ais_msg(msg_type: u8, mmsi: u32, details: Option<serde_json::Value>, ts_s: i64) -> Message {
        Message {
            mode: Mode::Ais,
            timestamp: chrono::DateTime::from_timestamp(ts_s, 0).unwrap(),
            frequency_hz: 161_975_000,
            signal: Default::default(),
            decode: Default::default(),
            body: xng_types::MessageBody::Ais {
                nmea: vec![],
                msg_type: Some(msg_type),
                mmsi: Some(mmsi),
                details,
            },
            raw: None,
            source: Provenance {
                station: StationIdentity::new("XX-TEST"),
                app: AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        }
    }

    #[test]
    fn own_ship_message_carries_aivdo() {
        let m = own_ship_message(366_123_456, 37.5, -122.3, &StationIdentity::new("XX-TEST"));
        assert_eq!(m.mode, Mode::Ais);
        assert!(m.decode.crc_ok);
        let MessageBody::Ais { nmea, mmsi, msg_type, .. } = &m.body else {
            panic!("expected AIS body");
        };
        assert_eq!(*mmsi, Some(366_123_456));
        assert_eq!(*msg_type, Some(1));
        assert!(nmea[0].starts_with("!AIVDO,"), "{nmea:?}");
    }

    #[test]
    fn ais_filter_type_and_mmsi_keep_drop() {
        // Include types 1 & 5 → type 3 dropped; non-AIS always passes.
        let f = AisFilter { include_types: vec![1, 5], ..Default::default() };
        assert!(f.allows(&ais_msg(1, 100, None, 0)));
        assert!(!f.allows(&ais_msg(3, 100, None, 0)));
        assert!(f.allows(&acars_msg("H1")));
        // Exclude one MMSI.
        let f2 = AisFilter { exclude_mmsi: vec![999], ..Default::default() };
        assert!(!f2.allows(&ais_msg(1, 999, None, 0)));
        assert!(f2.allows(&ais_msg(1, 100, None, 0)));
    }

    #[test]
    fn ais_gate_rate_downsamples_dynamic_reports() {
        let cfg = AisFilter { min_interval_s: Some(10.0), ..Default::default() };
        let mut g = AisGate::default();
        // Type-1 from MMSI 7: first kept, +5 s dropped, +12 s kept (from last kept).
        assert!(g.pass(&ais_msg(1, 7, None, 1000), &cfg, 1000.0));
        assert!(!g.pass(&ais_msg(1, 7, None, 1005), &cfg, 1005.0));
        assert!(g.pass(&ais_msg(1, 7, None, 1012), &cfg, 1012.0));
        // A different MMSI is independent; static type 5 is never throttled.
        assert!(g.pass(&ais_msg(1, 8, None, 1005), &cfg, 1005.0));
        assert!(g.pass(&ais_msg(5, 7, None, 1006), &cfg, 1006.0));
        assert!(g.pass(&ais_msg(5, 7, None, 1007), &cfg, 1007.0));
    }

    /// A group call without its empty last part, then the whole one: the same
    /// bytes, but not a repeat.
    #[test]
    fn a_whole_group_call_is_not_a_repeat_of_a_partial_one() {
        let call = |complete: bool| {
            let mut m = acars_msg("H1");
            m.mode = Mode::StdC;
            m.raw = Some(b"TEXT".to_vec());
            m.body = MessageBody::StdC {
                name: "egc-message".into(),
                text: Some("TEXT".into()),
                details: serde_json::json!({ "complete": complete }),
            };
            m
        };
        let mut dedup = DedupFilter::new();
        assert!(!dedup.is_duplicate(&call(false)));
        assert!(!dedup.is_duplicate(&call(true)));
        assert!(dedup.is_duplicate(&call(false)));
        assert!(dedup.is_duplicate(&call(true)));
    }

    #[test]
    fn eot_and_ais_skip_the_cross_channel_dedup() {
        assert!(skips_cross_channel_dedup(Mode::Ais));
        assert!(skips_cross_channel_dedup(Mode::Eot));
        assert!(!skips_cross_channel_dedup(Mode::AcarsPoa));
    }

    #[test]
    fn ais_gate_content_dedup_collapses_repeats() {
        let cfg = AisFilter { dedup_window_s: Some(10.0), ..Default::default() };
        let mut g = AisGate::default();
        let same = || Some(serde_json::json!({ "lat": 1.0, "lon": 2.0 }));
        // Identical content within the window → second dropped.
        assert!(g.pass(&ais_msg(1, 7, same(), 1000), &cfg, 1000.0));
        assert!(!g.pass(&ais_msg(1, 7, same(), 1003), &cfg, 1003.0));
        // Different content from the same MMSI is kept.
        assert!(g.pass(&ais_msg(1, 7, Some(serde_json::json!({ "lat": 9.0 })), 1004), &cfg, 1004.0));
        // Past the window, the original content is allowed again.
        assert!(g.pass(&ais_msg(1, 7, same(), 1011), &cfg, 1011.0));
    }

    #[test]
    fn ais_gate_dedup_drop_does_not_advance_rate_clock() {
        // Both knobs on, dedup window wider than the rate interval. A
        // content-duplicate that clears the rate gate but is then dropped by
        // dedup must NOT advance the per-MMSI rate clock — otherwise a
        // genuinely new fix arriving shortly after is wrongly throttled even
        // though nothing was emitted at the duplicate's time.
        let cfg = AisFilter { min_interval_s: Some(10.0), dedup_window_s: Some(30.0), ..Default::default() };
        let mut g = AisGate::default();
        let a = || Some(serde_json::json!({ "lat": 1.0, "lon": 2.0 }));
        let b = || Some(serde_json::json!({ "lat": 3.0, "lon": 4.0 }));
        // t=1000 content A → kept (rate clock = 1000).
        assert!(g.pass(&ais_msg(1, 7, a(), 1000), &cfg, 1000.0));
        // t=1012 same content A → passes rate (12 ≥ 10) but dropped by dedup
        // (12 < 30); the rate clock must stay at 1000, not advance to 1012.
        assert!(!g.pass(&ais_msg(1, 7, a(), 1012), &cfg, 1012.0));
        // t=1015 NEW content B → 1015-1000 = 15 ≥ 10, so it must be kept.
        // (With the pre-fix last_pos pollution it would read 1015-1012 = 3 and
        // be wrongly throttled.)
        assert!(g.pass(&ais_msg(1, 7, b(), 1015), &cfg, 1015.0), "new fix must not be throttled");
    }

    #[test]
    fn label_filter_include_exclude() {
        let empty = LabelFilter::default();
        assert!(empty.allows(&acars_msg("H1")));

        let only_h1 = LabelFilter { include: vec!["H1".into()], exclude: vec![] };
        assert!(only_h1.allows(&acars_msg("H1")));
        assert!(!only_h1.allows(&acars_msg("Q0")));

        let no_q0 = LabelFilter { include: vec![], exclude: vec!["Q0".into()] };
        assert!(no_q0.allows(&acars_msg("H1")));
        assert!(!no_q0.allows(&acars_msg("Q0")));

        // exclude wins over include
        let both = LabelFilter { include: vec!["Q0".into()], exclude: vec!["Q0".into()] };
        assert!(!both.allows(&acars_msg("Q0")));
    }

    #[test]
    fn reassembly_stamps_assstat() {
        let mut r = xng_acars::reasm::Reassembler::new(660.0);
        let mut files = xng_acars::miam::FileReassembler::new();

        // A plain single block (no block_id) is "skipped" by the reassembler,
        // but the verdict is still stamped on the message (ACARS-5.1).
        let mut msg = acars_msg("H1");
        msg.decode.crc_ok = true;
        apply_reassembly(&mut msg, &mut r, &mut files);
        let MessageBody::Acars(c) = &msg.body else { unreachable!() };
        assert_eq!(c.assstat.as_deref(), Some("skipped"));

        // A bad-CRC frame never reaches the reassembler → no verdict.
        let mut bad = acars_msg("H1");
        bad.decode.crc_ok = false;
        apply_reassembly(&mut bad, &mut r, &mut files);
        let MessageBody::Acars(c) = &bad.body else { unreachable!() };
        assert_eq!(c.assstat, None);
    }

    /// In-memory `IqSource` over a fixed capture, served in `READ_CHUNK` reads.
    struct MemSource {
        iq: Vec<Complex<f32>>,
        pos: usize,
        rate: f64,
        center: u64,
    }

    impl IqSource for MemSource {
        fn sample_rate(&self) -> f64 {
            self.rate
        }
        fn center_freq_hz(&self) -> u64 {
            self.center
        }
        fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
            if self.pos >= self.iq.len() {
                return Err(SdrError::EndOfStream);
            }
            let n = buf.len().min(self.iq.len() - self.pos);
            buf[..n].copy_from_slice(&self.iq[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn stopped_session_consumes_queued_blocks_through_the_radio_meter() {
        let src = MemSource { iq: vec![Complex::default(); 1750], pos: 0, rate: TEST_RATE, center: TEST_CENTER };
        let (src, radio) = crate::radio_stats::tap(Box::new(src), "test-drain", "test");
        let mut handles = crate::shared_capture::split(src, 2, true, "test".into(), Some((1000, 250)));
        // Wait for EOF on one reader so all blocks are queued on the other.
        let mut witness = handles.pop().unwrap();
        while witness.read_block().is_ok() {}
        let mut source = crate::radio_stats::meter(handles.pop().unwrap(), &radio, "aero");
        let live = LiveState::new();
        decode_loop(
            &mut *source,
            vec![],
            StationIdentity::new("XX-TEST"),
            None,
            MessageBus::new(),
            Arc::new(AtomicBool::new(true)),
            Some((live.clone(), TEST_CENTER, TEST_RATE)),
            None,
            LabelFilter::default(),
            AisFilter::default(),
        )
        .unwrap();
        assert_eq!(live.samples.load(Ordering::Relaxed), 1750);
    }

    /// A radio that is gone: the first read fails.
    struct DeadSource;

    impl IqSource for DeadSource {
        fn sample_rate(&self) -> f64 {
            2_400_000.0
        }
        fn center_freq_hz(&self) -> u64 {
            1_090_000_000
        }
        fn read(&mut self, _: &mut [Complex<f32>]) -> Result<usize, SdrError> {
            Err(SdrError::Device("unplugged".into()))
        }
    }

    #[test]
    fn a_failed_station_session_fails_the_station() {
        let cfg = || SessionConfig {
            mode: Mode::Adsb,
            center_hz: 1_090_000_000,
            channels_hz: vec![1_090_000_000],
            station_ident: "XX-TEST".into(),
            sdr: None,
            outputs: OutputConfig {
                console: ConsoleFormat::Off,
                jsonl: None,
                udp: vec![],
                hfdl: vec![],
                metrics: None,
                sbs: None,
                beast: None,
                uat_raw: None,
                uat_json: None,
                mode_s_only: false,
                beast_in: None,
                nmea_tcp: None,
                nmea_udp: Vec::new(),
                nmea_tag_blocks: false,
                gsmtap: None,
                iridium_satmap: None,
                http: None,
                map: Default::default(),
                mqtt: None,
                mqtt_topic: "xng".into(),
                zmq: vec![],
                display: vec![],
                airframes: None,
                own_ship_mmsi: None,
                airband: Default::default(),
                sonde: Default::default(),
            },
            receiver_pos: None,
            airband: Default::default(),
            label_filter: Default::default(),
            ais_filter: Default::default(),
            demod_effort: DemodEffort::Live,
            max_ppm: None,
            sonde: Default::default(),
            fpv: Default::default(),
        };
        let healthy = MemSource {
            iq: vec![Complex::default(); 240_000],
            pos: 0,
            rate: 2_400_000.0,
            center: 1_090_000_000,
        };
        let sessions: Vec<(Box<dyn IqSource>, SessionConfig)> =
            vec![(Box::new(DeadSource), cfg()), (Box::new(healthy), cfg())];
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(run_station(sessions)));
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap_or_else(|_| panic!("station never returned"));
        let err = result.expect_err("station reported success");
        assert!(err.to_string().contains("unplugged"), "{err}");
    }

    /// A simulated 20 MS/s radio over a 5.8 GHz scene: every read renders
    /// what the current centre shows, and `retune` moves it.
    struct HopSource {
        scene: xng_mode_fpv::modulate::Scene,
        center: u64,
        reads_left: usize,
        retunes: Vec<u64>,
        can_retune: bool,
    }

    impl IqSource for HopSource {
        fn sample_rate(&self) -> f64 {
            self.scene.sample_rate
        }
        fn center_freq_hz(&self) -> u64 {
            self.center
        }
        fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
            if self.reads_left == 0 {
                return Err(SdrError::EndOfStream);
            }
            self.reads_left -= 1;
            self.scene.duration_s = buf.len() as f64 / self.scene.sample_rate;
            self.scene.seed += 1;
            // Scene offsets are from 5800 MHz.
            let iq = xng_mode_fpv::modulate::generate_at(&self.scene, self.center as f64 - 5.8e9);
            let n = iq.len().min(buf.len());
            buf[..n].copy_from_slice(&iq[..n]);
            Ok(n)
        }
        fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
            if !self.can_retune {
                return Err(SdrError::Config("this source cannot retune".into()));
            }
            self.retunes.push(center_hz);
            self.center = center_hz;
            Ok(())
        }
    }

    fn fpv_run(mut source: HopSource, scan: &[&str]) -> (Vec<Message>, HopSource) {
        let settings = crate::fpv_scan::FpvSettings {
            scan: scan.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        let groups = add_fpv_detector(source.scene.sample_rate, source.center, &settings).unwrap();
        let bus = MessageBus::new();
        let mut rx = bus.subscribe();
        decode_loop(
            &mut source,
            groups,
            StationIdentity::new("XX-TEST"),
            None,
            bus,
            Arc::new(AtomicBool::new(false)),
            None,
            None,
            LabelFilter::default(),
            AisFilter::default(),
        )
        .unwrap();
        let mut msgs = Vec::new();
        while let Ok(m) = rx.try_recv() {
            msgs.push((*m).clone());
        }
        (msgs, source)
    }

    #[test]
    fn fpv_detection_links_to_the_live_view_only_when_that_carrier_is_decoded() {
        // No analog-video channel: no link.
        assert_eq!(fpv_video_url(5_800_000_000, 5_800_300_000, &[]), None);
        // A channel on another FPV channel (F4 is 5800, F5 is 5820): no link.
        assert_eq!(fpv_video_url(5_800_000_000, 5_800_300_000, &[5_820_000_000]), None);
        // A channel on this carrier, tuned a little off: its page.
        assert_eq!(
            fpv_video_url(5_800_000_000, 5_800_300_000, &[5_740_000_000, 5_801_000_000]).as_deref(),
            Some("/video?f=5801000000")
        );
    }

    fn fpv_scene() -> xng_mode_fpv::modulate::Scene {
        use xng_mode_fpv::modulate::{Scene, Vtx};
        // One PAL transmitter on Raceband 1 (5658 MHz).
        Scene { vtx: vec![Vtx { offset_hz: -142.0e6, ..Default::default() }], ..Default::default() }
    }

    /// An FPV session scanning 5.8 GHz retunes the radio hop by hop and
    /// reports the transmitter it finds as a drone message on its channel.
    #[test]
    fn fpv_session_scans_the_band_by_retuning_the_radio() {
        let reads = (3.0 * 20e6 / READ_CHUNK as f64) as usize;
        let source = HopSource { scene: fpv_scene(), center: 5_800_000_000, reads_left: reads, retunes: Vec::new(), can_retune: true };
        let (msgs, source) = fpv_run(source, &["5g8"]);
        assert!(source.retunes.len() > 30, "{} retunes", source.retunes.len());
        assert!(source.retunes.iter().all(|f| (5_640_000_000..=5_950_000_000).contains(f)));
        let detect: Vec<&Message> = msgs
            .iter()
            .filter(|m| matches!(&m.body, MessageBody::Drone { kind, .. } if kind == "detect"))
            .collect();
        assert_eq!(detect.len(), 1, "{msgs:?}");
        let m = detect[0];
        assert_eq!((m.mode, m.frequency_hz), (Mode::Fpv, 5_658_000_000));
        assert!(m.decode.crc_ok, "position-less drone entities need it");
        let MessageBody::Drone { protocol, details, .. } = &m.body else { unreachable!() };
        assert_eq!(protocol, "analog_fpv");
        assert_eq!(details["id"], "5658");
        assert_eq!(details["channel_label"], "R1");
        assert_eq!(details["standard"], "pal");
        assert_eq!(details["video"], true);
        assert_eq!(m.source.channel.as_ref().unwrap().frequency_hz, 5_800_000_000, "the session's one row");
        assert!(msgs.iter().all(|m| !matches!(&m.body, MessageBody::Drone { kind, .. } if kind == "lost")));
    }

    /// A source that cannot retune (a file) ends the scan, not the session:
    /// the detector keeps watching where it is.
    #[test]
    fn fpv_scan_falls_back_to_the_tuned_centre() {
        let reads = (0.5 * 20e6 / READ_CHUNK as f64) as usize;
        let source = HopSource { scene: fpv_scene(), center: 5_660_000_000, reads_left: reads, retunes: Vec::new(), can_retune: false };
        let (msgs, source) = fpv_run(source, &["5g8"]);
        assert!(source.retunes.is_empty());
        let labels: Vec<&str> = msgs
            .iter()
            .filter_map(|m| match &m.body {
                MessageBody::Drone { kind, details, .. } if kind == "detect" => details["channel_label"].as_str(),
                _ => None,
            })
            .collect();
        assert_eq!(labels, ["R1"]);
    }

    const TEST_RATE: f64 = 2_400_000.0;
    const TEST_CENTER: u64 = 131_500_000;
    /// Config order deliberately unsorted; 131.475 is quiet.
    const TEST_CHANNELS: [u64; 4] = [131_550_000, 131_475_000, 131_425_000, 131_600_000];
    /// Expected decoded frames per channel (config order).
    const TEST_EXPECTED: [u64; 4] = [1, 0, 1, 1];

    /// Synthetic 2.4 MS/s multi-channel ACARS capture: one distinct burst on
    /// each of 131.550 / 131.425 / 131.600 MHz, nothing on 131.475 MHz.
    fn synthetic_acars_capture() -> Vec<Complex<f32>> {
        use xng_mode_acars::modulate::{burst_iq, FrameSpec};
        let spec = |tail: &'static str, label: &'static str, text: &'static str| FrameSpec {
            mode: '2',
            tail,
            ack: None,
            label,
            block_id: '3',
            msg_num: Some("M42A"),
            flight: Some("XG0042"),
            text,
            etb: false,
        };
        let bursts = [
            (burst_iq(&spec("N471XG", "H1", "POSN 4737.2N"), TEST_RATE, 50_000.0, 0.4), 24_000usize),
            (burst_iq(&spec("N818WX", "Q0", "TEST TWO"), TEST_RATE, -75_000.0, 0.35), 120_000),
            (burst_iq(&spec("N123AB", "5Z", "TEST THREE"), TEST_RATE, 100_000.0, 0.35), 60_000),
        ];
        let total = bursts.iter().map(|(b, d)| b.len() + d).max().unwrap() + 48_000;
        let mut iq = vec![Complex::new(0.0f32, 0.0f32); total];
        for (b, d) in &bursts {
            for (i, s) in b.iter().enumerate() {
                iq[i + d] += s;
            }
        }
        let mut state = 0x2545_f491_4f6c_dd1du64;
        for s in &mut iq {
            let mut n = || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state as f32 / u64::MAX as f32) * 2.0 - 1.0
            };
            *s += Complex::new(n() * 0.008, n() * 0.008);
        }
        iq
    }

    fn per_channel_groups() -> Vec<ChannelGroup> {
        TEST_CHANNELS
            .iter()
            .enumerate()
            .map(|(i, &f)| {
                let offset = f as f64 - TEST_CENTER as f64;
                let dec = ModeChannel::new(Mode::AcarsPoa, TEST_RATE, offset, f, DemodEffort::Live, None)
                    .unwrap();
                ChannelGroup { freqs: vec![f], base_index: i, dec }
            })
            .collect()
    }

    /// One end-to-end `decode_loop` scenario: a capture plus the channels it
    /// carries (config order) and the frames expected on each.
    struct Scenario<'a> {
        iq: Vec<Complex<f32>>,
        center: u64,
        channels: &'a [u64],
        expected: &'a [u64],
        channel_rate: f64,
    }

    /// Drive `decode_loop` end to end and check the per-channel invariants:
    /// provenance index/freq/rate, one stats row per channel in config order,
    /// and a live row for every channel (quiet included).
    fn run_and_check(groups: Vec<ChannelGroup>, sc: Scenario<'_>) {
        let mut source = MemSource { iq: sc.iq, pos: 0, rate: TEST_RATE, center: sc.center };
        let bus = MessageBus::new();
        let mut rx = bus.subscribe();
        let live = LiveState::new();
        let stats = decode_loop(
            &mut source,
            groups,
            StationIdentity::new("XX-TEST"),
            None,
            bus,
            Arc::new(AtomicBool::new(false)),
            Some((live.clone(), sc.center, TEST_RATE)),
            None,
            LabelFilter::default(),
            AisFilter::default(),
        )
        .unwrap();

        let expected: Vec<(u64, u64, u64)> =
            sc.channels.iter().zip(sc.expected).map(|(&f, &n)| (f, n, n)).collect();
        assert_eq!(stats, expected);

        let mut per_channel = vec![0u64; sc.channels.len()];
        while let Ok(msg) = rx.try_recv() {
            let ch = msg.source.channel.as_ref().expect("channel provenance");
            let idx = ch.index as usize;
            assert_eq!(ch.frequency_hz, sc.channels[idx]);
            assert_eq!(msg.frequency_hz, sc.channels[idx]);
            assert_eq!(ch.sample_rate, sc.channel_rate);
            per_channel[idx] += 1;
        }
        assert_eq!(per_channel, sc.expected);

        let rows = live.stats.lock().unwrap().clone();
        assert_eq!(rows.len(), sc.channels.len());
        for (i, &f) in sc.channels.iter().enumerate() {
            let row = rows.iter().find(|r| r.0 == f).expect("live row for every channel");
            assert_eq!((row.1, row.2), (sc.expected[i], sc.expected[i]));
            assert!(row.3.is_finite(), "level for {f}");
        }
    }

    fn acars_scenario() -> Scenario<'static> {
        Scenario {
            iq: synthetic_acars_capture(),
            center: TEST_CENTER,
            channels: &TEST_CHANNELS,
            expected: &TEST_EXPECTED,
            channel_rate: xng_mode_acars::CHANNEL_RATE,
        }
    }

    #[test]
    fn decode_loop_shared_acars_tags_channels_in_config_order() {
        let groups = collapse_shared_front_ends(per_channel_groups(), TEST_RATE, TEST_CENTER, Mode::AcarsPoa, None, None);
        assert_eq!(groups.len(), 1);
        assert!(matches!(groups[0].dec, ModeChannel::AcarsShared(_)));
        assert_eq!(groups[0].freqs, TEST_CHANNELS);
        run_and_check(groups, acars_scenario());
    }

    #[test]
    fn decode_loop_per_channel_acars_tags_channels_in_config_order() {
        let groups = per_channel_groups();
        assert!(groups.iter().all(|g| matches!(g.dec, ModeChannel::Acars(_))));
        run_and_check(groups, acars_scenario());
    }

    /// The spectrum FFT only runs when a consumer has asked for it.
    #[test]
    fn decode_loop_spectrum_only_when_wanted() {
        for wanted in [false, true] {
            // Several READ_CHUNK reads so the every-4th-chunk spectrum tick fires.
            let iq = vec![Complex::new(0.01f32, -0.01f32); READ_CHUNK * 5];
            let mut source = MemSource { iq, pos: 0, rate: TEST_RATE, center: TEST_CENTER };
            let live = LiveState::new();
            live.spectrum_wanted.store(wanted, Ordering::Relaxed);
            decode_loop(
                &mut source,
                per_channel_groups(),
                StationIdentity::new("XX-TEST"),
                None,
                MessageBus::new(),
                Arc::new(AtomicBool::new(false)),
                Some((live.clone(), TEST_CENTER, TEST_RATE)),
                None,
                LabelFilter::default(),
                AisFilter::default(),
            )
            .unwrap();
            assert_eq!(live.samples.load(Ordering::Relaxed), (READ_CHUNK * 5) as u64);
            let frame = live.spectrum.lock().unwrap().take();
            if wanted {
                let frame = frame.expect("spectrum frame when wanted");
                assert_eq!(frame.bins_db.len(), 512);
                assert!(frame.bins_db.iter().all(|b| b.is_finite()));
                assert_eq!(frame.center_hz, TEST_CENTER);
            } else {
                assert!(frame.is_none(), "no spectrum when not wanted");
            }
        }
    }

    const VDL2_CENTER: u64 = 136_812_500;
    /// Config order deliberately unsorted; 136.775 is quiet.
    const VDL2_CHANNELS: [u64; 4] = [136_825_000, 136_775_000, 136_650_000, 136_975_000];
    const VDL2_EXPECTED: [u64; 4] = [1, 0, 1, 1];

    /// Valid downlink AVLC UI frame carrying an ACARS block, unique per `n`.
    fn vdl2_aoa_frame(n: u32) -> Vec<u8> {
        use xng_mode_vdl2::avlc::{encode_address, AddressType};
        let mut f = Vec::new();
        f.extend(encode_address(AddressType::GroundIcao, 0x10A234, false, false));
        f.extend(encode_address(AddressType::Aircraft, 0xA0_0000 + n, false, true));
        f.push(0x03); // UI
        f.push(0xFF); // AOA IPI
        f.extend(xng_acars::block::build(
            '2',
            &format!("N70{n}XG"),
            None,
            "H1",
            '3',
            Some("M42A"),
            Some(&format!("XG070{n}")),
            "SHARED FRONT END",
            false,
        ));
        f
    }

    /// Synthetic 2.4 MS/s VDL2 capture: one distinct RC-shaped burst on each
    /// of 136.825 / 136.650 / 136.975 MHz, nothing on 136.775 MHz.
    fn synthetic_vdl2_capture() -> Vec<Complex<f32>> {
        use xng_mode_vdl2::modulate::burst_iq_shaped;
        // ~5 ms noise lead, staggered bursts, then a long tail: the decoder
        // can hold a burst back until more samples arrive.
        const LEAD: usize = 12_000;
        const TAIL: usize = 1_200_000;
        let bursts: Vec<(Vec<Complex<f32>>, usize)> = [(0usize, 0usize), (2, 30_000), (3, 60_000)]
            .iter()
            .map(|&(ch, at)| {
                let off = VDL2_CHANNELS[ch] as f64 - VDL2_CENTER as f64;
                (burst_iq_shaped(&[vdl2_aoa_frame(ch as u32)], TEST_RATE, off, 0.3), LEAD + at)
            })
            .collect();
        let total = bursts.iter().map(|(b, d)| b.len() + d).max().unwrap() + TAIL;
        let mut iq = vec![Complex::new(0.0f32, 0.0f32); total];
        for (b, d) in &bursts {
            for (i, s) in b.iter().enumerate() {
                iq[i + d] += s;
            }
        }
        let mut state = 0x0bad_cafe_dead_beefu64;
        for s in &mut iq {
            let mut n = || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state as f32 / u64::MAX as f32) * 2.0 - 1.0
            };
            *s += Complex::new(n() * 0.01, n() * 0.01);
        }
        iq
    }

    /// Several Aero or STD-C channels collapse into one multi-channel group
    /// in config order; a single channel keeps its own decoder.
    #[test]
    fn aero_and_stdc_sessions_collapse_into_one_shared_group() {
        let center = 1_545_500_000u64;
        let rate = 2_000_000.0;
        for (mode, freqs) in [
            (Mode::AeroL, vec![1_545_075_000u64, 1_545_020_000, 1_546_062_500]),
            (Mode::StdC, vec![1_545_700_000u64, 1_545_525_000]),
        ] {
            let groups = |fs: &[u64]| -> Vec<ChannelGroup> {
                fs.iter()
                    .enumerate()
                    .map(|(k, &f)| ChannelGroup {
                        freqs: vec![f],
                        base_index: k,
                        dec: ModeChannel::new(mode, rate, f as f64 - center as f64, f, Default::default(), None).unwrap(),
                    })
                    .collect()
            };
            let shared = collapse_shared_front_ends(groups(&freqs), rate, center, mode, None, None);
            assert_eq!(shared.len(), 1, "{mode}");
            assert_eq!(shared[0].freqs, freqs, "{mode}: config order");
            assert!(matches!(shared[0].dec, ModeChannel::AeroShared(_) | ModeChannel::StdCShared(_)), "{mode}");
            let one = collapse_shared_front_ends(groups(&freqs[..1]), rate, center, mode, None, None);
            assert!(matches!(one[0].dec, ModeChannel::Aero(_) | ModeChannel::StdC(_)), "{mode}: one channel stays single");
        }
    }

    /// ACARS, VDL2, Aero, STD-C, HFDL and airband start, with one channel or
    /// several, at the rates wideband radios run at. All but airband build
    /// their channels one by one before a shared front end takes over, so a
    /// rate has to suit both (HFDL has no shared one).
    #[test]
    fn vhf_l_band_and_hf_modes_start_at_wideband_rates() {
        let mhz = |v: &[f64]| -> Vec<u64> { v.iter().map(|f| (f * 1e6).round() as u64).collect() };
        for rate in [16e6, 20e6, 24e6, 25e6, 28e6, 30.72e6, 32e6, 40e6, 50e6, 56e6, 61.44e6, 64e6, 80e6] {
            for (mode, center, freqs) in [
                (Mode::AcarsPoa, 131_000_000u64, mhz(&[129.125, 131.55, 131.725])),
                (Mode::Vdl2, 136_000_000, mhz(&[136.65, 136.975])),
                (Mode::AeroL, 1_545_000_000, mhz(&[1545.075, 1546.0625])),
                (Mode::StdC, 1_540_000_000, mhz(&[1537.7, 1539.525])),
                (Mode::Hfdl, 10_000_000, mhz(&[8.927, 10.081])),
            ] {
                let groups: Vec<ChannelGroup> = freqs
                    .iter()
                    .enumerate()
                    .map(|(k, &f)| ChannelGroup {
                        freqs: vec![f],
                        base_index: k,
                        dec: ModeChannel::new(mode, rate, f as f64 - center as f64, f, Default::default(), None)
                            .unwrap_or_else(|e| panic!("{mode} at {rate} S/s: {e}")),
                    })
                    .collect();
                let n = groups.len();
                let built = collapse_shared_front_ends(groups, rate, center, mode, None, None);
                assert_eq!(built.len(), if mode == Mode::Hfdl { n } else { 1 }, "{mode} at {rate} S/s");
            }
            for offsets in [&[1.5e6][..], &[1.5e6, -2.0e6 + 25e3 / 3.0]] {
                let cfgs = vec![Default::default(); offsets.len()];
                xng_mode_airband::AirbandMultiChannelDecoder::new(rate, offsets, cfgs)
                    .unwrap_or_else(|e| panic!("airband at {rate} S/s: {e}"));
            }
        }
    }

    #[test]
    fn decode_loop_shared_vdl2_tags_channels_in_config_order() {
        let per_channel: Vec<ChannelGroup> = VDL2_CHANNELS
            .iter()
            .enumerate()
            .map(|(i, &f)| {
                let offset = f as f64 - VDL2_CENTER as f64;
                let dec = ModeChannel::new(Mode::Vdl2, TEST_RATE, offset, f, DemodEffort::Live, None).unwrap();
                ChannelGroup { freqs: vec![f], base_index: i, dec }
            })
            .collect();
        let groups = collapse_shared_front_ends(per_channel, TEST_RATE, VDL2_CENTER, Mode::Vdl2, None, None);
        assert_eq!(groups.len(), 1);
        assert!(matches!(groups[0].dec, ModeChannel::Vdl2Shared(_)));
        assert_eq!(groups[0].freqs, VDL2_CHANNELS);
        run_and_check(
            groups,
            Scenario {
                iq: synthetic_vdl2_capture(),
                center: VDL2_CENTER,
                channels: &VDL2_CHANNELS,
                expected: &VDL2_EXPECTED,
                channel_rate: 100_000.0,
            },
        );
    }

    #[test]
    fn vdl2_provenance_reports_true_channel_rate() {
        const FREQ: u64 = 136_975_000;
        for (rate, offset, expected) in
            [(105_000.0, 0.0, 105_000.0), (2_400_000.0, 12_500.0, 100_000.0), (2_048_000.0, 12_500.0, 50_000.0)]
        {
            let dec = ModeChannel::new(Mode::Vdl2, rate, offset, FREQ, DemodEffort::Live, None).unwrap();
            assert!(matches!(dec, ModeChannel::Vdl2(_)));
            assert_eq!(dec.channel_rate(), expected, "input rate {rate}");
        }

        // End to end: one RC-shaped burst through a single-channel decoder at 105 kS/s.
        use xng_mode_vdl2::modulate::burst_iq_shaped;
        const RATE: f64 = 105_000.0;
        const LEAD: usize = 2_000;
        const TAIL: usize = 60_000;
        let burst = burst_iq_shaped(&[vdl2_aoa_frame(7)], RATE, 0.0, 0.3);
        let mut iq = vec![Complex::new(0.0f32, 0.0f32); LEAD + burst.len() + TAIL];
        for (i, s) in burst.iter().enumerate() {
            iq[LEAD + i] += s;
        }
        let dec = ModeChannel::new(Mode::Vdl2, RATE, 0.0, FREQ, DemodEffort::Live, None).unwrap();
        let groups = vec![ChannelGroup { freqs: vec![FREQ], base_index: 0, dec }];
        let mut source = MemSource { iq, pos: 0, rate: RATE, center: FREQ };
        let bus = MessageBus::new();
        let mut rx = bus.subscribe();
        let stats = decode_loop(
            &mut source,
            groups,
            StationIdentity::new("XX-TEST"),
            None,
            bus,
            Arc::new(AtomicBool::new(false)),
            None,
            None,
            LabelFilter::default(),
            AisFilter::default(),
        )
        .unwrap();
        assert_eq!(stats, vec![(FREQ, 1, 1)]);
        let msg = rx.try_recv().expect("one published message");
        let ch = msg.source.channel.as_ref().expect("channel provenance");
        assert_eq!(ch.frequency_hz, FREQ);
        assert_eq!(ch.sample_rate, 105_000.0);
        assert!(rx.try_recv().is_err());
    }

    /// A recording of `parts` in quiet noise that stops `tail` samples
    /// after the last one.
    fn recording(parts: &[&[Complex<f32>]], tail: usize) -> Vec<Complex<f32>> {
        let gap = vec![Complex::new(0.0f32, 0.0f32); 4_000];
        let mut iq = gap.repeat(5);
        for (i, p) in parts.iter().enumerate() {
            if i > 0 {
                iq.extend_from_slice(&gap);
            }
            iq.extend_from_slice(p);
        }
        iq.resize(iq.len() + tail, Complex::new(0.0, 0.0));
        let mut state = 0x2545_f491_4f6c_dd1du64;
        for s in &mut iq {
            let mut n = || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state as f32 / u64::MAX as f32) * 2.0 - 1.0
            };
            *s += Complex::new(n() * 0.008, n() * 0.008);
        }
        iq
    }

    /// Play a recording through `decode_loop` on one channel: its (seen, ok)
    /// counts and the published messages.
    fn play(mode: Mode, rate: f64, freq: u64, iq: Vec<Complex<f32>>) -> ((u64, u64), Vec<Arc<Message>>) {
        let dec = ModeChannel::new(mode, rate, 0.0, freq, DemodEffort::Live, None).unwrap();
        let groups = vec![ChannelGroup { freqs: vec![freq], base_index: 0, dec }];
        let mut source = MemSource { iq, pos: 0, rate, center: freq };
        let bus = MessageBus::new();
        let mut rx = bus.subscribe();
        let stats = decode_loop(
            &mut source,
            groups,
            StationIdentity::new("XX-TEST"),
            None,
            bus,
            Arc::new(AtomicBool::new(false)),
            None,
            None,
            LabelFilter::default(),
            AisFilter::default(),
        )
        .unwrap();
        let msgs = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        ((stats[0].1, stats[0].2), msgs)
    }

    /// A legacy advertisement on channel 37, preceded by one cut off after
    /// its header: the demodulator still waits for the long packet's bytes
    /// when the recording ends, with the good one queued behind it.
    fn ble_tail(adv_data: &[u8]) -> Vec<Complex<f32>> {
        use xng_mode_bluetooth::ble::{build_adv_pdu, demod::air_bits, PduType};
        let packet = |data: &[u8]| {
            let pdu = build_adv_pdu(PduType::AdvNonconnInd, true, &[0xC0, 0xFF, 0xEE, 0x12, 0x34, 0x56], data);
            xng_mode_bluetooth::gfsk::modulate(&air_bits(37, &pdu), 4, 0.5, 0.5)
        };
        recording(&[&packet(&[0; 200])[..400], &packet(adv_data)], 64)
    }

    #[test]
    fn end_of_recording_flushes_ble() {
        let (stats, msgs) = play(Mode::Ble, 4e6, 2_402_000_000, ble_tail(&[2, 1, 6]));
        assert_eq!(stats, (1, 1));
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].mode, Mode::Ble);
    }

    #[test]
    fn end_of_recording_flushes_rid_bt() {
        // Service data carrying one Basic ID message (serial number).
        let mut ad = vec![0x1E, 0x16, 0xFA, 0xFF, 0x0D, 0x00, 0x02, 0x12];
        ad.extend_from_slice(b"XNGTEST0000000001");
        ad.resize(31, 0);
        let (stats, msgs) = play(Mode::RidBt, 4e6, 2_402_000_000, ble_tail(&ad));
        assert_eq!(stats, (1, 1));
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].mode, Mode::RidBt);
    }

    #[test]
    fn end_of_recording_flushes_ble5() {
        use xng_mode_ble5::{ll, modulate::modulate_adv, pdu::ExtPayload};
        const CH: u8 = 12;
        let packet = |len: usize| {
            let e = ExtPayload {
                adv_a: Some([0xC4, 0x5A, 0x10, 1, 2, 3]),
                adi: Some((1, 0x101)),
                adv_data: vec![7; len],
                ..Default::default()
            };
            modulate_adv(&e.to_pdu(true, false), ll::Phy::Le1M, CH, 4e6)
        };
        // As for BLE: a long packet cut off, then a complete one.
        let iq = recording(&[&packet(200)[..400], &packet(3)], 64);
        let (stats, msgs) = play(Mode::Ble5, 4e6, ll::channel_freq_hz(CH).unwrap(), iq);
        assert_eq!(stats, (1, 1));
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].mode, Mode::Ble5);
    }

    #[test]
    fn end_of_recording_flushes_bt_classic() {
        use xng_mode_bluetooth::{classic, gfsk::modulate};
        // Two inquiry ID packets confirm each other into one sighting. The
        // demodulator holds any packet in the last 2.8 ms.
        let id = modulate(&classic::id_packet(classic::GIAC_LAP), 4, 0.32, 0.5);
        let (stats, msgs) = play(Mode::BtClassic, 4e6, 2_441_000_000, recording(&[&id, &id], 64));
        assert_eq!(stats, (2, 1));
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].mode, Mode::BtClassic);
    }

    #[test]
    fn end_of_recording_flushes_dji_droneid() {
        use xng_mode_droneid::{frame::FlightInfoBuilder, modulate::modulate_burst};
        let frame = FlightInfoBuilder::default().frame();
        let burst: Vec<_> = modulate_burst(&frame, true).iter().map(|s| s * 0.25).collect();
        let iq = recording(&[&burst], 1_000);
        let (stats, msgs) = play(Mode::DjiDroneid, xng_mode_droneid::CHANNEL_RATE, 2_414_500_000, iq);
        assert_eq!(stats, (1, 1));
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].mode, Mode::DjiDroneid);
    }
}
