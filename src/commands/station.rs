//! Station config file: several decode sessions (mode + SDR/file +
//! channels) plus one shared output set, run as a single process.
//!
//! ```toml
//! station-id = "XX-KSEA-1"
//!
//! [outputs]
//! feed-airframes = true
//! jsonl = "/var/log/xng/messages.jsonl"
//! metrics = "0.0.0.0:9090"
//!
//! # Optional per-mode Airframes feeding. Without it, `feed-airframes`
//! # governs (ACARS-only, id verbatim). With it, each mode feeds its own
//! # ingest in its native format under its own id.
//! [outputs.airframes]
//! enabled = true
//! station-id = "XX-KSEA"   # base; auto-suffix derives XX-KSEA-ACARS, …
//! auto-suffix = true
//!
//! # Optionally send a mode to several places, e.g. Airframes and acarshub.
//! [outputs.airframes.vdl2]
//! targets = ["tcp://feed.airframes.io:5553", "192.168.1.20:5555"]
//!
//! [[session]]
//! sdr = "driver=rtlsdr,serial=00000001"
//! gain = 48
//! mode = "acars"
//! sample-rate = 2400000
//! center = "131.000M"
//! channels = ["130.025", "131.550", "131.725"]
//!
//! [[session]]
//! sdr = "driver=airspy"
//! mode = "vdl2"          # rate/center/channels from the mode's plan
//! feed = false           # decode locally but don't feed this decoder
//! ```
//!
//! Sessions naming the same `sdr` share the radio: it is opened once, at a
//! rate and center that hold all their channels (see `shared_capture`).

use crate::outputs::airframes::{
    auto_suffix, default_endpoint, has_serializer, AirframesRouter, AirframesTarget, Proto, Route,
    AIRFRAMES_HOST,
};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use xng_types::Mode;

/// A setting that takes one string or a list of them
/// (`nmea-udp = "h:1"` or `nmea-udp = ["h:1", "h:2"]`).
fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match OneOrMany::deserialize(d)? {
        OneOrMany::One(s) => vec![s],
        OneOrMany::Many(v) => v,
    })
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct StationFile {
    pub station_id: String,
    /// The station's UUID on Airframes (see `outputs::station_uuid`). Keeps
    /// the feed on its station when the station is renamed. Optional: xng
    /// keeps one per station by itself.
    pub station_uuid: Option<String>,
    #[serde(default)]
    pub outputs: OutputsToml,
    #[serde(rename = "session")]
    pub sessions: Vec<SessionToml>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct OutputsToml {
    #[serde(default)]
    pub feed_airframes: bool,
    /// Airband audio outputs: recordings, UDP, Icecast, scanner, ATC feed.
    #[serde(default)]
    pub airband: crate::airband::AirbandOutputs,
    /// Radiosonde tracking, history, SondeHub and APRS (`[outputs.sonde]`).
    #[serde(default)]
    pub sonde: crate::outputs::sonde::SondeOutputs,
    pub jsonl: Option<PathBuf>,
    pub metrics: Option<String>,
    #[serde(default)]
    pub udp: Vec<String>,
    /// dumphfdl-compatible HFDL feeder outputs (as `--hfdl-output`).
    #[serde(default)]
    pub hfdl_output: Vec<String>,
    /// As `--hfdl-mpdus`, `--hfdl-corrupted-pdus`, `--hfdl-raw-frames`,
    /// `--hfdl-utc`, `--hfdl-milliseconds`.
    #[serde(default)]
    pub hfdl_mpdus: bool,
    #[serde(default)]
    pub hfdl_corrupted_pdus: bool,
    #[serde(default)]
    pub hfdl_raw_frames: bool,
    #[serde(default)]
    pub hfdl_utc: bool,
    #[serde(default)]
    pub hfdl_milliseconds: bool,
    /// As `--hfdl-system-table` and `--hfdl-system-table-save`.
    pub hfdl_system_table: Option<PathBuf>,
    pub hfdl_system_table_save: Option<PathBuf>,
    /// As `--statsd` and `--statsd-prefix`.
    pub statsd: Option<String>,
    pub statsd_prefix: Option<String>,
    pub sbs: Option<String>,
    pub beast: Option<String>,
    /// As `--mode-s-only`, `--uat-raw` and `--uat-json`.
    #[serde(default)]
    pub mode_s_only: bool,
    pub uat_raw: Option<String>,
    pub uat_json: Option<String>,
    /// As `--beast-in`.
    pub beast_in: Option<String>,
    pub nmea_tcp: Option<String>,
    /// One `host:port` or a list of them (one copy of every sentence each).
    #[serde(default, deserialize_with = "one_or_many")]
    pub nmea_udp: Vec<String>,
    pub nmea_tag_blocks: Option<bool>,
    pub gsmtap: Option<String>,
    pub iridium_satmap: Option<String>,
    pub http: Option<String>,
    /// Dashboard basemap (`[outputs.map]`).
    pub map: Option<MapToml>,
    pub aircraft_db: Option<PathBuf>,
    pub mqtt: Option<String>,
    pub mqtt_topic: Option<String>,
    /// ZMQ PUB endpoints; emits `[mode, json]` multipart frames. One shared
    /// PUB socket attaches to every endpoint (fan-out). Each binds by default
    /// (`tcp://…`/`ipc://…`); prefix `connect:` to connect instead.
    #[serde(default)]
    pub zmq: Vec<String>,
    /// Screens that show live figures, as `--display`.
    #[serde(default, deserialize_with = "one_or_many")]
    pub display: Vec<String>,
    /// Own-ship MMSI: emit an AIVDO position report for the station's own
    /// `receiver-pos` so chart plotters show the receiver (AIS-5c).
    pub own_ship_mmsi: Option<u32>,
    /// Removed with asf-2.0: still read so old configs load, then ignored
    /// with a warning.
    pub asf2_grpc: Option<String>,
    pub asf2_quic: Option<String>,
    #[serde(default)]
    pub json: bool,
    /// Per-mode Airframes feeding. When omitted, the legacy `feed-airframes`
    /// boolean governs (ACARS-only, station id verbatim).
    pub airframes: Option<AirframesToml>,
}

/// Dashboard basemap: an OpenFreeMap style (vector, keyless) by default, any
/// MapLibre style via `style-url`, or OpenStreetMap raster tiles.
#[derive(Deserialize, Debug, Default, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct MapToml {
    /// OpenFreeMap style: dark (default), positron, bright, liberty, fiord.
    pub style: Option<String>,
    /// Any MapLibre style URL (e.g. a self-hosted OpenFreeMap); overrides `style`.
    pub style_url: Option<String>,
    /// `vector` (default) or `raster` (OpenStreetMap tiles).
    pub format: Option<String>,
}

/// Per-mode Airframes feeding configuration. Each supported mode feeds its
/// own ingest in that ingest's native wire format under its own station id,
/// or its own stream on the feed gateway connection.
#[derive(Deserialize, Debug, Default, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AirframesToml {
    /// Master switch for per-port Airframes feeding (default: on when the
    /// block is present).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Base station id; defaults to the top-level `station-id`.
    pub station_id: Option<String>,
    /// UUID of the base station; defaults to the top-level `station-uuid`.
    pub station_uuid: Option<String>,
    /// Derive a per-mode station id by appending the mode suffix
    /// (e.g. `KE-KSEA` → `KE-KSEA-ACARS`). Off by default (id used verbatim).
    #[serde(default)]
    pub auto_suffix: bool,
    pub acars: Option<AirframesModeToml>,
    pub vdl2: Option<AirframesModeToml>,
    pub hfdl: Option<AirframesModeToml>,
    pub ais: Option<AirframesModeToml>,
    /// Inmarsat Aero (both `aero-l` and `aero-c` sessions).
    pub aero: Option<AirframesModeToml>,
    pub iridium: Option<AirframesModeToml>,
    /// Radiosondes (payload summaries to the sonde intake, UDP 5573).
    pub sonde: Option<AirframesModeToml>,
    /// `quic` (default): every feed as its own stream on one connection to
    /// the feed gateway (TLS over TCP when UDP is blocked), per port while it
    /// is down; or `ports`: one UDP/TCP/HTTP ingest per mode only (modes
    /// with no per-port ingest are then not sent). Also `quic-only` and
    /// `tls`. A mode with its own `host` (not Airframes) stays per port.
    pub transport: Option<String>,
    /// Feed gateway `host:port` (default feed.airframes.io:5580).
    pub quic_endpoint: Option<String>,
    /// PEM certificate/CA to trust for a self-hosted feed gateway.
    pub quic_ca: Option<std::path::PathBuf>,
    /// Lab only: no certificate check for the feed gateway.
    #[serde(default)]
    pub quic_insecure: bool,
    /// Also feed drone detections (Remote ID, DJI DroneID, drone links, RF
    /// fingerprints, FPV video). Off by default.
    #[serde(default)]
    pub drones: bool,
}

/// Per-mode override block under `[outputs.airframes.<mode>]`.
#[derive(Deserialize, Debug, Default, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AirframesModeToml {
    /// Enable/disable this mode's feed (default: the block's `enabled`).
    pub enabled: Option<bool>,
    /// Station id for this mode (overrides `auto-suffix` and the base).
    pub station_id: Option<String>,
    /// UUID of that station (with `station-id`).
    pub station_uuid: Option<String>,
    /// Override the ingest host (default: the verified public ingest).
    pub host: Option<String>,
    /// Override the ingest port.
    pub port: Option<u16>,
    /// Send this mode to several places instead of one, e.g. Airframes and a
    /// local acarshub: `["tcp://feed.airframes.io:5553", "192.168.1.20:15555"]`.
    /// Each entry is `host:port`, optionally prefixed `udp://`, `tcp://` or
    /// (AIS) `http://`; without a prefix it uses the mode's usual transport.
    /// Every message goes to every target. Replaces `host`/`port`.
    pub targets: Option<Vec<FeedTargetToml>>,
}

/// One `targets` entry: `[udp|tcp|http://]host:port`.
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(try_from = "String")]
pub struct FeedTargetToml {
    /// `None` = the mode's usual transport.
    pub proto: Option<Proto>,
    pub host: String,
    pub port: u16,
}

impl TryFrom<String> for FeedTargetToml {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        let (proto, rest) = match s.split_once("://") {
            Some((scheme, rest)) => (Some(scheme.parse::<Proto>()?), rest),
            None => (None, s.as_str()),
        };
        let example = "like `feed.airframes.io:5550` or `tcp://192.168.1.20:5553`";
        let (host, port) = rest
            .rsplit_once(':')
            .ok_or_else(|| format!("target `{s}` needs host:port, {example}"))?;
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|&p| p != 0)
            .ok_or_else(|| format!("target `{s}`: `{port}` isn't a port number"))?;
        if host.is_empty() || host.contains('/') {
            return Err(format!("target `{s}` needs host:port, {example}"));
        }
        Ok(Self { proto, host: host.to_string(), port })
    }
}

fn default_true() -> bool {
    true
}

impl AirframesToml {
    /// The checks that read from disk, to run once relative paths are
    /// resolved (against the station file's folder, for an app that opens it
    /// from elsewhere): a CA file the gateway uplink could not read.
    pub fn check_files(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        for (name, block, _) in self.blocks() {
            let Some(b) = block.as_ref().filter(|b| b.enabled != Some(false)) else { continue };
            let gateway = b.targets.iter().flatten().any(|t| t.proto == Some(Proto::Gateway));
            if !gateway {
                continue;
            }
            let uplink = crate::outputs::airframes_quic::QuicSettings::for_transport(
                self.transport.as_deref(),
                self.quic_endpoint.clone(),
                self.quic_ca.clone(),
                self.quic_insecure,
            );
            if let Ok(Some(q)) = uplink {
                q.validate_trust()
                    .map_err(|e| format!("[outputs.airframes.{name}]: `gateway://` needs the feed gateway: {e:#}"))?;
            }
            // One uplink serves every block.
            break;
        }
        Ok(())
    }

    fn blocks(&self) -> [(&'static str, &Option<AirframesModeToml>, Mode); 7] {
        [
            ("acars", &self.acars, Mode::AcarsPoa),
            ("vdl2", &self.vdl2, Mode::Vdl2),
            ("hfdl", &self.hfdl, Mode::Hfdl),
            ("ais", &self.ais, Mode::Ais),
            ("aero", &self.aero, Mode::AeroL),
            ("iridium", &self.iridium, Mode::Iridium),
            ("sonde", &self.sonde, Mode::Sonde),
        ]
    }

    /// Catch the `targets` mistakes the schema can't: giving it together with
    /// `host`/`port`, an empty list, or a transport the mode's format can't
    /// use (AIS posts batches over HTTP; the others send lines over UDP or TCP),
    /// and a `gateway://` entry naming some other host, which would not get it.
    pub fn check(&self) -> Result<(), String> {
        // Nothing under a disabled block is fed.
        if !self.enabled {
            return Ok(());
        }
        let gateway = self.quic_endpoint.as_deref().and_then(|e| e.rsplit_once(':')).map(|(host, _)| host);
        for (name, block, mode) in self.blocks() {
            // The router skips a disabled block, so it need not be valid.
            let Some(b) = block.as_ref().filter(|b| b.enabled != Some(false)) else { continue };
            let Some(targets) = b.targets.as_ref() else { continue };
            let at = format!("[outputs.airframes.{name}]");
            if b.host.is_some() || b.port.is_some() {
                return Err(format!("{at}: give either `targets` or `host`/`port`, not both"));
            }
            if targets.is_empty() {
                return Err(format!(
                    "{at}: `targets` is empty; leave it out to feed the usual ingest, or set `enabled = false`"
                ));
            }
            for t in targets {
                let Some(p) = t.proto else { continue };
                if p == Proto::Gateway {
                    // The router builds its uplink from these; if they are
                    // refused it feeds per port, and this target gets nothing.
                    let uplink = crate::outputs::airframes_quic::QuicSettings::for_transport(
                        self.transport.as_deref(),
                        self.quic_endpoint.clone(),
                        self.quic_ca.clone(),
                        self.quic_insecure,
                    );
                    match uplink {
                        Ok(Some(q)) => {
                            if let Err(e) = q.validate() {
                                return Err(format!("{at}: `gateway://` needs the feed gateway: {e:#}"));
                            }
                        }
                        Ok(None) => {
                            let usable = if mode == Mode::Ais { "http" } else { "udp or tcp" };
                            return Err(format!(
                                "{at}: `gateway://` needs the feed gateway, which `transport = \"ports\"` turns off; use {usable}"
                            ));
                        }
                        Err(e) => return Err(format!("{at}: `gateway://` needs the feed gateway: {e:#}")),
                    }
                }
                // `gateway://` sends to the feed gateway whatever host it names.
                if p == Proto::Gateway
                    && !t.host.eq_ignore_ascii_case(AIRFRAMES_HOST)
                    && !gateway.is_some_and(|g| t.host.eq_ignore_ascii_case(g))
                {
                    let usable = if mode == Mode::Ais { "http" } else { "udp or tcp" };
                    return Err(format!(
                        "{at}: `gateway://` sends to the feed gateway, not to {}; use {usable}",
                        t.host
                    ));
                }
                if mode == Mode::Ais && p != Proto::Http {
                    return Err(format!("{at}: AIS is posted over http, not {}", p.as_str()));
                }
                if mode != Mode::Ais && p == Proto::Http {
                    return Err(format!("{at}: {name} is sent over udp or tcp, not http"));
                }
            }
        }
        Ok(())
    }

    fn mode_cfg(&self, mode: Mode) -> Option<&AirframesModeToml> {
        match mode {
            Mode::AcarsPoa => self.acars.as_ref(),
            Mode::Vdl2 => self.vdl2.as_ref(),
            Mode::Hfdl => self.hfdl.as_ref(),
            Mode::Ais => self.ais.as_ref(),
            Mode::AeroL | Mode::AeroC => self.aero.as_ref(),
            Mode::Iridium => self.iridium.as_ref(),
            Mode::Sonde => self.sonde.as_ref(),
            _ => None,
        }
    }
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SessionToml {
    /// SDR selector (`driver=rtlsdr,serial=…`); mutually exclusive
    /// with `file`.
    pub sdr: Option<String>,
    /// IQ file replay instead of live hardware.
    pub file: Option<PathBuf>,
    /// Sample format for `file` (cf32/cs16/cs8/cu8); guessed from the
    /// extension when omitted.
    pub format: Option<String>,
    pub gain: Option<f64>,
    pub mode: String,
    pub sample_rate: Option<f64>,
    pub center: Option<String>,
    #[serde(default)]
    pub channels: Vec<String>,
    pub receiver_pos: Option<String>,
    pub demod_effort: Option<String>,
    /// VDL2 only: reject bursts whose carrier offset exceeds this many ppm.
    pub max_ppm: Option<f64>,
    /// AIS output shaping (AIS-5h) — empty/None = pass everything.
    #[serde(default)]
    pub ais_include_types: Vec<u8>,
    #[serde(default)]
    pub ais_exclude_types: Vec<u8>,
    #[serde(default)]
    pub ais_include_mmsi: Vec<u32>,
    #[serde(default)]
    pub ais_exclude_mmsi: Vec<u32>,
    /// Minimum seconds between dynamic AIS position reports per MMSI.
    pub ais_min_interval: Option<f64>,
    /// Drop content-duplicate AIS reports within this many seconds.
    pub ais_dedup_window: Option<f64>,
    /// Disable Airframes feeding for this decoder even when feeding is on
    /// globally.
    pub feed: Option<bool>,
    /// Override the Airframes station id used for this decoder's messages.
    pub airframes_station_id: Option<String>,
    /// UUID of that station (with `airframes-station-id`).
    pub airframes_station_uuid: Option<String>,
    /// Airband channel defaults, per-channel overrides and the mix stream.
    #[serde(default)]
    pub airband: crate::airband::AirbandConfig,
    /// Sonde band scanning (`[session.sonde]`).
    #[serde(default)]
    pub sonde: crate::sonde_scan::SondeScanSettings,
    /// Analog FPV detection and band scanning (`[session.fpv]`).
    #[serde(default)]
    pub fpv: crate::fpv_scan::FpvSettings,
}

pub fn load(path: &Path) -> anyhow::Result<StationFile> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("read {}: {e}", path.display()))?;
    let f: StationFile = toml::from_str(&text)
        .map_err(|e| anyhow::anyhow!("parse {}: {e}", path.display()))?;
    anyhow::ensure!(!f.sessions.is_empty(), "{}: no [[session]] entries", path.display());
    if let Some(af) = &f.outputs.airframes {
        af.check().map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    }
    if let Some(addr) = &f.outputs.beast_in {
        crate::outputs::beast_in::check_addr(addr)
            .map_err(|e| anyhow::anyhow!("{}: beast-in: {e}", path.display()))?;
    }
    for target in &f.outputs.nmea_udp {
        crate::outputs::nmea_udp::check_target(target)
            .map_err(|e| anyhow::anyhow!("{}: nmea-udp: {e}", path.display()))?;
    }
    for (i, sess) in f.sessions.iter().enumerate() {
        anyhow::ensure!(
            sess.sdr.is_some() ^ sess.file.is_some(),
            "session {}: exactly one of `sdr` or `file` is required",
            i + 1
        );
    }
    Ok(f)
}

impl StationFile {
    /// Read the file's relative paths (recordings, the JSONL log, the
    /// aircraft database) from `dir` instead of the working directory. A
    /// front end started from anywhere passes the station file's own
    /// folder; `xng station` keeps the shell's working directory.
    pub fn resolve_paths(&mut self, dir: &Path) {
        let fix = |p: &mut Option<PathBuf>| {
            if let Some(path) = p {
                if path.is_relative() {
                    *path = dir.join(&*path);
                }
            }
        };
        fix(&mut self.outputs.jsonl);
        fix(&mut self.outputs.hfdl_system_table);
        fix(&mut self.outputs.hfdl_system_table_save);
        // A relative `file:path=` of an HFDL output, like `jsonl`.
        for spec in &mut self.outputs.hfdl_output {
            if let Some((head, opts)) = spec.split_once(":file:") {
                let opts: Vec<String> = opts
                    .split(',')
                    .map(|kv| match kv.strip_prefix("path=") {
                        Some(p) if p != "-" && Path::new(p).is_relative() => {
                            format!("path={}", dir.join(p).display())
                        }
                        _ => kv.to_string(),
                    })
                    .collect();
                *spec = format!("{head}:file:{}", opts.join(","));
            }
        }
        fix(&mut self.outputs.aircraft_db);
        fix(&mut self.outputs.airband.record_dir);
        if let Some(a) = &mut self.outputs.airband.atc {
            fix(&mut a.credentials);
            fix(&mut a.ca);
        }
        if let Some(a) = &mut self.outputs.airframes {
            fix(&mut a.quic_ca);
        }
        for s in &mut self.sessions {
            fix(&mut s.file);
        }
    }
}

/// Turn a loaded station file into the sessions it describes, opening each
/// SDR or recording, exactly as `xng station` runs them. The shared outputs
/// ride on every session's config (the first one's are used). `console` is
/// the caller's choice: the CLI prints, an embedding front end shows its own
/// views.
pub fn build(
    st: &StationFile,
    console: crate::outputs::console::ConsoleFormat,
) -> anyhow::Result<Vec<(Box<dyn xng_sdr::IqSource>, crate::runtime::SessionConfig)>> {
    use crate::sdr_open::{open_sdr, open_sdr_for};
    use crate::tuning::{parse_receiver_pos, parse_tune, resolve_tune_auto};
    use xng_sdr::{FileIqSource, IqFormat};

    // Paths are resolved by now (the CLI reads them from the working
    // directory, an app from the file's folder).
    if let Some(af) = &st.outputs.airframes {
        af.check_files().map_err(anyhow::Error::msg)?;
    }

    // Shared outputs (the first session's SessionConfig carries them).
    // Airframes feeding is routed per-mode/per-session by the router below,
    // not appended to the generic `udp` sinks.
    let udp = st.outputs.udp.clone();
    let hfdl = crate::outputs::hfdl_output::parse_sinks(&st.outputs.hfdl_output)
        .map_err(|e| anyhow::anyhow!("[outputs] hfdl-output: {e}"))?;
    crate::outputs::hfdl_output::HfdlSettings {
        mpdus: st.outputs.hfdl_mpdus,
        corrupted_pdus: st.outputs.hfdl_corrupted_pdus,
        raw_frames: st.outputs.hfdl_raw_frames,
        utc: st.outputs.hfdl_utc,
        milliseconds: st.outputs.hfdl_milliseconds,
        system_table: st.outputs.hfdl_system_table.clone(),
        system_table_save: st.outputs.hfdl_system_table_save.clone(),
    }
    .apply()
    .map_err(|e| anyhow::anyhow!("[outputs] {e}"))?;
    if let Some(target) = &st.outputs.statsd {
        let prefix = st.outputs.statsd_prefix.clone().unwrap_or_else(|| {
            crate::outputs::statsd::default_prefix(Some(AsRef::<str>::as_ref(&st.station_id)).filter(|s| !s.is_empty()))
        });
        crate::outputs::statsd::start(target, prefix).map_err(|e| anyhow::anyhow!("[outputs] {e}"))?;
    }
    // dumphfdl output on stdout must be the only thing there.
    let console = if hfdl.iter().any(|s| s.is_stdout()) {
        crate::outputs::console::ConsoleFormat::Off
    } else {
        console
    };
    if st.outputs.asf2_grpc.is_some() || st.outputs.asf2_quic.is_some() {
        eprintln!("{}", crate::outputs::ASF2_REMOVED);
    }
    let outputs = crate::runtime::OutputConfig {
        console,
        jsonl: st.outputs.jsonl.clone(),
        udp,
        hfdl,
        metrics: st.outputs.metrics.clone(),
        sbs: st.outputs.sbs.clone(),
        beast: st.outputs.beast.clone(),
        uat_raw: st.outputs.uat_raw.clone(),
        uat_json: st.outputs.uat_json.clone(),
        mode_s_only: st.outputs.mode_s_only,
        nmea_tcp: st.outputs.nmea_tcp.clone(),
        // Trimmed and deduplicated by the output (`nmea_udp::targets`).
        nmea_udp: st.outputs.nmea_udp.clone(),
        nmea_tag_blocks: st.outputs.nmea_tag_blocks.unwrap_or(false),
        gsmtap: st.outputs.gsmtap.clone(),
        iridium_satmap: st.outputs.iridium_satmap.clone(),
        http: st.outputs.http.clone(),
        beast_in: st.outputs.beast_in.clone(),
        map: match &st.outputs.map {
            Some(m) => crate::outputs::map::MapConfig::new(m.style.as_deref(), m.style_url.as_deref(), m.format.as_deref())?,
            None => Default::default(),
        },
        mqtt: st.outputs.mqtt.clone(),
        mqtt_topic: st.outputs.mqtt_topic.clone().unwrap_or_else(|| "xng".into()),
        zmq: st.outputs.zmq.clone(),
        display: crate::outputs::display::targets(&st.outputs.display).map_err(|e| anyhow::anyhow!("[outputs] {e}"))?,
        airframes: {
            if let Some(af) = &st.outputs.airframes {
                af.check().map_err(|e| anyhow::anyhow!(e))?;
            }
            Some(airframes_router(st))
        },
        own_ship_mmsi: st.outputs.own_ship_mmsi,
        sonde: {
            st.outputs.sonde.validate().map_err(|e| anyhow::anyhow!("[outputs.sonde]: {e}"))?;
            st.outputs.sonde.clone()
        },
        airband: {
            st.outputs.airband.validate().map_err(|e| anyhow::anyhow!("[outputs.airband]: {e}"))?;
            st.outputs.airband.clone()
        },
    };

    if let Some(p) = &st.outputs.aircraft_db {
        let n = crate::outputs::dbinfo::AircraftDb::load(p)?;
        tracing::info!("aircraft db: {n} entries");
    }
    if let Some(src) = &st.outputs.iridium_satmap {
        match crate::satmap::init(src) {
            Ok(n) => {
                tracing::info!("iridium satmap: {n} satellites ({src})");
                // Receiver location from ring-alert Doppler needs the TLEs.
                crate::doppler_locate::enable(0.0);
            }
            Err(e) => tracing::warn!("iridium satmap disabled: {e}"),
        }
    }
    // APRS satellite (TLE) overhead correlation: if an APRS session carries a
    // receiver position, fetch the amateur-satellite TLEs so a space-based APRS
    // reception (145.825 MHz / ISS digipeat) can be attributed to the
    // satellite(s) in view. Best-effort (network) — failure just leaves it off.
    if let Some(pos) = st
        .sessions
        .iter()
        .filter(|s| s.mode.eq_ignore_ascii_case("aprs"))
        .find_map(|s| parse_receiver_pos(&s.receiver_pos).ok().flatten())
    {
        match crate::satmap::init_aprs("auto", pos) {
            Ok(n) => tracing::info!("APRS satellite map: {n} amateur sats (space-reception correlation on)"),
            Err(e) => tracing::warn!("APRS satellite correlation disabled: {e}"),
        }
    }
    // Sessions naming the same SDR share one capture (see shared_capture).
    let mut by_sdr: std::collections::HashMap<&str, Vec<usize>> = std::collections::HashMap::new();
    for (i, sess) in st.sessions.iter().enumerate() {
        if let Some(sdr) = &sess.sdr {
            by_sdr.entry(sdr.trim()).or_default().push(i);
        }
    }
    let shared_group = |i: usize| -> Option<&Vec<usize>> {
        st.sessions[i].sdr.as_deref().and_then(|s| by_sdr.get(s.trim())).filter(|g| g.len() > 1)
    };

    let make_cfg = |sess: &SessionToml,
                    tune: &crate::tuning::Tune,
                    mode: xng_types::Mode,
                    center_hz: u64,
                    channels: Vec<u64>,
                    sdr_info: Option<xng_types::SdrInfo>|
     -> anyhow::Result<crate::runtime::SessionConfig> {
        Ok(crate::runtime::SessionConfig {
            mode,
            center_hz,
            channels_hz: channels,
            station_ident: st.station_id.clone(),
            sdr: sdr_info,
            outputs: outputs.clone(),
            receiver_pos: parse_receiver_pos(&sess.receiver_pos)?,
            label_filter: Default::default(),
            ais_filter: crate::runtime::AisFilter {
                include_types: sess.ais_include_types.clone(),
                exclude_types: sess.ais_exclude_types.clone(),
                include_mmsi: sess.ais_include_mmsi.clone(),
                exclude_mmsi: sess.ais_exclude_mmsi.clone(),
                min_interval_s: sess.ais_min_interval,
                dedup_window_s: sess.ais_dedup_window,
            },
            demod_effort: tune.demod_effort.unwrap_or(crate::runtime::DemodEffort::Live),
            max_ppm: tune.max_ppm,
            airband: sess.airband.clone(),
            sonde: crate::sonde_scan::SondeScanSettings {
                channels_listed: !sess.channels.is_empty(),
                ..sess.sonde.clone()
            },
            fpv: sess.fpv.clone(),
        })
    };

    let mut slots: Vec<Option<(Box<dyn xng_sdr::IqSource>, crate::runtime::SessionConfig)>> =
        (0..st.sessions.len()).map(|_| None).collect();
    let mut tunes = Vec::with_capacity(st.sessions.len());
    for (i, sess) in st.sessions.iter().enumerate() {
        let label = format!("session {} ({})", i + 1, sess.mode);
        sess.airband.validate().map_err(|e| anyhow::anyhow!("{label} [session.airband]: {e}"))?;
        // Airband sessions may list their channels only as
        // [[session.airband.channel]] tables.
        let mut chan_list = sess.channels.clone();
        if chan_list.is_empty() {
            chan_list = sess.airband.channels.iter().map(|c| c.freq.clone()).collect();
        }
        // Tuning: explicit values, or the mode plan via the same
        // derivation the TUI uses.
        tunes.push(crate::tuning::Tune {
            mode: sess.mode.clone(),
            sample_rate: sess.sample_rate,
            center_freq: sess.center.clone(),
            channels: chan_list,
            receiver_pos: sess.receiver_pos.clone(),
            filter_labels: Vec::new(),
            exclude_labels: Vec::new(),
            demod_effort: sess
                .demod_effort
                .as_deref()
                .map(str::parse)
                .transpose()
                .map_err(|e: String| anyhow::anyhow!("{label}: {e}"))?,
            max_ppm: sess.max_ppm,
        });
    }

    for (i, sess) in st.sessions.iter().enumerate() {
        if shared_group(i).is_some() {
            continue;
        }
        let label = format!("session {} ({})", i + 1, sess.mode);
        let tune = &tunes[i];
        let (mode, rate, center_hz, channels) = if tune.sample_rate.is_some()
            && tune.center_freq.is_some()
            && !tune.channels.is_empty()
        {
            parse_tune(tune)?
        } else if let Some(sdr) = &sess.sdr {
            resolve_tune_auto(tune, sdr)?
        } else {
            anyhow::bail!("{label}: file sessions need sample-rate, center, and channels");
        };

        let (source, sdr_info): (Box<dyn xng_sdr::IqSource>, Option<xng_types::SdrInfo>) =
            match (&sess.sdr, &sess.file) {
                (Some(sdr), None) => {
                    let (src, backend) = open_sdr_for(sdr, rate, center_hz, sess.gain, Some(mode))?;
                    let (src, radio) = crate::radio_stats::tap(src, sdr, backend);
                    let src = crate::radio_stats::meter(src, &radio, mode.as_str());
                    let info = xng_types::SdrInfo {
                        id: sdr.trim().to_string(),
                        driver: backend.to_string(),
                        serial: None,
                    };
                    (src, Some(info))
                }
                (None, Some(path)) => {
                    let fmt = match &sess.format {
                        Some(f) => f
                            .parse::<IqFormat>()
                            .map_err(|e| anyhow::anyhow!("{label}: {e}"))?,
                        None => IqFormat::from_extension(path)
                            .ok_or_else(|| anyhow::anyhow!("{label}: pass `format`"))?,
                    };
                    let src = FileIqSource::open(path, fmt, rate, center_hz)?;
                    (
                        Box::new(src),
                        Some(xng_types::SdrInfo {
                            id: "file".into(),
                            driver: "file".into(),
                            serial: None,
                        }),
                    )
                }
                _ => unreachable!("validated in station::load"),
            };
        slots[i] = Some((source, make_cfg(sess, tune, mode, center_hz, channels, sdr_info)?));
    }

    // Shared radios: one capture that holds every session's channels.
    let mut groups: Vec<&Vec<usize>> = by_sdr.values().filter(|g| g.len() > 1).collect();
    groups.sort();
    for group in groups {
        let sdr = st.sessions[group[0]].sdr.as_deref().expect("sdr session").trim().to_string();
        let names: Vec<String> = group.iter().map(|&i| format!("{} ({})", i + 1, st.sessions[i].mode)).collect();
        let label = format!("sessions {} on {sdr}", names.join(", "));
        let mut members = Vec::with_capacity(group.len());
        for &i in group {
            let mode: xng_types::Mode =
                tunes[i].mode.parse().map_err(|e: String| anyhow::anyhow!("{label}: {e}"))?;
            let channels = crate::tuning::parse_channels(&tunes[i].channels)?;
            members.push(crate::shared_capture::Member { mode, auto: channels.is_empty(), channels });
        }
        let gains: Vec<Option<f64>> = group.iter().map(|&i| st.sessions[i].gain).collect();
        let gain = shared_gain(&label, &sdr, &gains)?;
        let caps = crate::sdr_open::probe_rate_caps(&sdr);
        let rtl = crate::sdr_args::SdrArgs::parse(&sdr)
            .driver
            .is_some_and(|d| d.eq_ignore_ascii_case("rtlsdr"));
        // A `sample-rate` or `center` set on any of the sessions is the
        // radio's: the ones that are set must agree.
        let rates: Vec<f64> = group.iter().filter_map(|&i| st.sessions[i].sample_rate).collect();
        anyhow::ensure!(
            rates.windows(2).all(|w| (w[0] - w[1]).abs() < 1e-6),
            "{label}: sessions sharing a radio must use the same sample-rate"
        );
        let explicit_rate = rates.first().copied();
        if let Some(r) = explicit_rate {
            anyhow::ensure!(
                !rtl || r <= crate::shared_capture::RTL_MAX_RATE + 1e-6,
                "{label}: sample-rate {:.2} MS/s is above the {:.1} MS/s an RTL-SDR captures reliably",
                r / 1e6,
                crate::shared_capture::RTL_MAX_RATE / 1e6
            );
        }
        let centers = group
            .iter()
            .filter_map(|&i| st.sessions[i].center.as_deref())
            .map(|c| crate::freq::parse_hz(c).map_err(|e| anyhow::anyhow!("{label}: center: {e}")))
            .collect::<anyhow::Result<Vec<u64>>>()?;
        anyhow::ensure!(
            centers.windows(2).all(|w| w[0] == w[1]),
            "{label}: sessions sharing a radio must use the same center"
        );
        // What the radio runs at beyond the rates it lists (an Airspy Mini's
        // 10 MS/s) is there for the asking, not picked automatically.
        let unlisted = crate::sdr_open::with_unlisted_rates(&sdr, &caps);
        let caps = match (&unlisted, explicit_rate) {
            (Some(all), Some(_)) => all.clone(),
            _ => caps,
        };
        let cap = explicit_rate
            .or_else(|| crate::shared_capture::max_rate(&caps, rtl))
            .unwrap_or_else(|| {
                members.iter().map(|m| crate::commands::scan::plan(m.mode).0).fold(0.0, f64::max)
            });
        let budget = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) * 4;
        let fixed = crate::shared_capture::Fixed { rate: explicit_rate, center: centers.first().copied() };
        let shared = crate::shared_capture::plan(&members, &caps, cap, budget, fixed).map_err(|e| {
            let hint = unlisted_rate_hint(&members, unlisted.as_ref(), budget, fixed).unwrap_or_default();
            anyhow::anyhow!("{label}: {e}{hint}")
        })?;
        tracing::info!(
            "{label}: one capture at {:.0} S/s centered {:.3} MHz",
            shared.sample_rate,
            shared.center_hz as f64 / 1e6
        );
        let blocks = crate::shared_capture::fastconv_blocks(&members, &shared);
        if let Some((n, v)) = blocks {
            tracing::info!("{label}: multi-channel sessions share one fast-convolution transform (N={n}, V={v})");
        }
        // Evaluation aid: replay a raw Airspy recording (u16r) as this radio.
        let replay = std::env::var("XNG_SHARED_REPLAY").ok().filter(|_| cfg!(feature = "airspy"));
        let (src, backend): (Box<dyn xng_sdr::IqSource>, &'static str) = match &replay {
            #[cfg(feature = "airspy")]
            Some(path) => (
                Box::new(xng_sdr::FileIqSource::open(
                    path,
                    xng_sdr::IqFormat::U16r,
                    shared.sample_rate,
                    shared.center_hz,
                )?),
                "file",
            ),
            _ => open_sdr(&sdr, shared.sample_rate, shared.center_hz, gain)?,
        };
        let (src, radio) = crate::radio_stats::tap(src, &sdr, backend);
        let handles =
            crate::shared_capture::split(src, group.len(), replay.is_some(), sdr.clone(), blocks);
        for (k, (handle, channels)) in handles.into_iter().zip(shared.channels).enumerate() {
            let i = group[k];
            let handle = crate::radio_stats::meter(handle, &radio, members[k].mode.as_str());
            let info = xng_types::SdrInfo { id: sdr.clone(), driver: backend.to_string(), serial: None };
            let cfg =
                make_cfg(&st.sessions[i], &tunes[i], members[k].mode, shared.center_hz, channels, Some(info))?;
            slots[i] = Some((handle, cfg));
        }
    }
    let sessions: Vec<_> = slots.into_iter().map(|s| s.expect("every session resolved")).collect();
    // Airband streams are named by frequency, so a frequency may be heard by
    // one session only.
    let mut seen = std::collections::HashSet::new();
    for (_, cfg) in &sessions {
        if cfg.mode == xng_types::Mode::Airband {
            for &f in &cfg.channels_hz {
                anyhow::ensure!(
                    seen.insert(f),
                    "airband channel {:.3} MHz is listed more than once (each frequency can be heard by one session)",
                    f as f64 / 1e6
                );
            }
        }
    }
    Ok(sessions)
}

/// Build the per-session Airframes feed router from a station config.
///
/// Precedence for a session's feed: a session `feed = false` disables it;
/// otherwise `[outputs.airframes.<mode>].enabled` (default = block `enabled`).
/// The station id is the first of: session `airframes-station-id`, the mode
/// block's `station-id`, `auto-suffix(base, mode)` when enabled, then the base
/// (`[outputs.airframes].station-id` or the top-level `station-id`).
///
/// Modes without a per-port ingest (STD-C, SARSAT, ...) go through the feed
/// gateway only, once it lists them; ADS-B and UAT are never fed.
pub fn airframes_router(f: &StationFile) -> AirframesRouter {
    // Resolve the effective config, honoring the legacy `feed-airframes` bool
    // (ACARS-only, verbatim id) when no `[outputs.airframes]` block is given.
    let (af, legacy_acars_only) = match &f.outputs.airframes {
        Some(a) => (a.clone(), false),
        None if f.outputs.feed_airframes => (AirframesToml { enabled: true, ..Default::default() }, true),
        None => return AirframesRouter::default(),
    };
    if !af.enabled {
        return AirframesRouter::default();
    }
    crate::outputs::airframes_quic::set_feed_drones(af.drones);

    let quic = match crate::outputs::airframes_quic::QuicSettings::for_transport(
        af.transport.as_deref(),
        af.quic_endpoint.clone(),
        af.quic_ca.clone(),
        af.quic_insecure,
    ) {
        Ok(q) => q,
        Err(e) => {
            tracing::error!("{e:#}; feeding per port");
            None
        }
    };
    let base = af.station_id.clone().unwrap_or_else(|| f.station_id.clone());
    let base_uuid = af
        .station_uuid
        .clone()
        .or_else(|| f.station_uuid.clone())
        .or_else(crate::outputs::station_uuid::from_env);
    let mut routes = Vec::new();
    let mut links = Vec::new();
    let mut gateway_only = Vec::new();
    let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();

    for sess in &f.sessions {
        let Ok(mode) = sess.mode.parse::<Mode>() else { continue };
        if legacy_acars_only && mode != Mode::AcarsPoa {
            continue;
        }
        if sess.feed == Some(false) {
            continue;
        }
        let mode_cfg = af.mode_cfg(mode);
        if mode_cfg.and_then(|m| m.enabled) == Some(false) {
            continue;
        }
        // A session is one SDR (or a file); messages carry this id in their
        // provenance, letting the router target it precisely.
        let sdr_id = sess.sdr.as_deref().map_or_else(|| "file".to_string(), |s| s.trim().to_string());
        // The station and its UUID slot: where its name is set, so renaming
        // it keeps the UUID (see `outputs::station_uuid`).
        // AeroL and AeroC share one `[outputs.airframes.aero]` block and one
        // auto-suffixed ident, so they share their mode/base slots too.
        let slot_mode = match mode {
            Mode::AeroL | Mode::AeroC => "aero",
            m => m.as_str(),
        };
        let (station_id, slot, explicit_uuid) = if let Some(id) = &sess.airframes_station_id {
            (id.clone(), format!("session:{sdr_id}:{}", mode.as_str()), sess.airframes_station_uuid.clone())
        } else if let Some(id) = mode_cfg.and_then(|m| m.station_id.clone()) {
            (id, format!("mode:{slot_mode}"), mode_cfg.and_then(|m| m.station_uuid.clone()))
        } else if af.auto_suffix {
            (auto_suffix(&base, mode), format!("base:{slot_mode}"), None)
        } else {
            (base.clone(), "base".to_string(), base_uuid.clone())
        };
        let station_uuid = crate::outputs::station_uuid::resolve(&slot, &station_id, explicit_uuid.as_deref());
        // Once linked to an account, the station's name on Airframes.
        let station_id = crate::outputs::station_uuid::effective_ident(&slot, &station_id);
        if let Some(source_type) = crate::outputs::station_link::source_type(mode) {
            if !links.iter().any(|l: &crate::outputs::station_link::StationLink| l.slot == slot) {
                links.push(crate::outputs::station_link::StationLink {
                    slot: slot.clone(),
                    ident: station_id.clone(),
                    uuid: station_uuid.clone(),
                    source_type,
                    explicit_uuid: explicit_uuid.as_deref().and_then(crate::outputs::station_uuid::parse).is_some(),
                });
            }
        }
        let per_port = default_endpoint(mode).filter(|_| has_serializer(mode));
        let Some((dhost, dport, proto)) = per_port else {
            if quic.is_some() && crate::outputs::airframes_quic::gateway_eligible(mode) {
                // No per-port ingest: through the feed gateway once it lists the mode.
                gateway_only.push((Some(sdr_id), mode, station_id, Some(station_uuid)));
            } else if mode_cfg.is_some() {
                tracing::info!(
                    "airframes: {} has no per-port ingest and is not fed",
                    mode.as_str()
                );
            }
            continue;
        };

        // One target by default (the public ingest, or `host`/`port`), or
        // every entry of `targets`.
        let endpoints: Vec<(String, u16, Proto)> = match mode_cfg.and_then(|m| m.targets.as_ref()) {
            Some(targets) => targets
                .iter()
                .map(|t| (t.host.clone(), t.port, t.proto.unwrap_or(proto)))
                .collect(),
            None => vec![(
                mode_cfg.and_then(|m| m.host.clone()).unwrap_or_else(|| dhost.to_string()),
                mode_cfg.and_then(|m| m.port).unwrap_or(dport),
                proto,
            )],
        };
        for (host, port, proto) in endpoints {
            let key = (station_id.clone(), format!("{host}:{port}"));
            if !seen.insert(key) {
                tracing::warn!(
                    "airframes: two decoders feed the same id+endpoint ({station_id} → {host}:{port}); Airframes dedup may inflate counts"
                );
            }
            routes.push(Route {
                sdr_id: Some(sdr_id.clone()),
                mode,
                target: AirframesTarget {
                    host,
                    port,
                    proto,
                    station_id: station_id.clone(),
                    station_uuid: Some(station_uuid.clone()),
                },
            });
        }
    }

    let quic = quic.filter(|_| !routes.is_empty() || !gateway_only.is_empty());
    let mut router = AirframesRouter { routes, quic, links };
    crate::outputs::airframes::add_gateway_routes(&mut router, &gateway_only);
    router
}


/// What to add to the error when sessions don't fit the rates a radio lists but
/// would at one it doesn't (`unlisted`, see [`crate::sdr_open::with_unlisted_rates`]).
fn unlisted_rate_hint(
    members: &[crate::shared_capture::Member],
    unlisted: Option<&crate::commands::scan::RateCaps>,
    budget: usize,
    fixed: crate::shared_capture::Fixed,
) -> Option<String> {
    let caps = unlisted?;
    let rate = f64::from(crate::sdr_open::AIRSPY_MINI_UNLISTED_RATE);
    if fixed.rate == Some(rate) {
        return None;
    }
    let fixed = crate::shared_capture::Fixed { rate: Some(rate), ..fixed };
    crate::shared_capture::plan(members, caps, rate, budget, fixed).ok()?;
    Some(format!("; they fit at 10 MS/s, which an Airspy Mini runs at when asked: set sample-rate = {rate:.0}"))
}

/// One gain for a radio that sessions share. A gain the device string sets
/// (Airspy `sensitivity=` and the like) is the radio's whatever the sessions'
/// `gain` says, and they all name that string; otherwise the `gain`s that are
/// set must agree.
fn shared_gain(label: &str, sdr: &str, gains: &[Option<f64>]) -> anyhow::Result<Option<f64>> {
    if let Some(g) = crate::sdr_open::device_gain(sdr) {
        if gains.iter().any(Option::is_some) {
            tracing::warn!("{label}: using {g} from the device string; the sessions' gain is ignored");
        }
        return Ok(None);
    }
    let set: Vec<f64> = gains.iter().flatten().copied().collect();
    anyhow::ensure!(
        set.windows(2).all(|w| (w[0] - w[1]).abs() < 1e-9),
        "{label}: sessions sharing a radio must use the same gain"
    );
    Ok(set.first().copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ACARS and VDL2 from 131.550 to 137.000 MHz on one Airspy Mini: too wide
    /// for the 6 MS/s it lists, fine at the 10 MS/s it doesn't.
    #[test]
    fn an_airspy_mini_shares_a_wide_capture_at_10_msps_when_asked() {
        use crate::commands::scan::RateCaps;
        use crate::shared_capture::{max_rate, plan, Fixed, Member};
        let m = |mode, channels: &[u64]| Member { mode, channels: channels.to_vec(), auto: false };
        let members = [
            m(xng_types::Mode::AcarsPoa, &[131_550_000, 131_725_000]),
            m(xng_types::Mode::Vdl2, &[136_975_000, 137_000_000]),
        ];
        let listed = RateCaps::Discrete(vec![6_000_000, 3_000_000]);
        let all = crate::sdr_open::with_unlisted_rates("driver=airspy", &listed).expect("a Mini");

        let asked = Fixed { rate: Some(10e6), center: Some(134_000_000) };
        let p = plan(&members, &all, 10e6, 16, asked).unwrap();
        assert_eq!((p.sample_rate, p.center_hz), (10e6, 134_000_000));
        // Any other rate it doesn't have is still refused.
        assert!(plan(&members, &all, 8e6, 16, Fixed { rate: Some(8e6), ..asked }).is_err());

        // Not asked: the listed rates don't hold it, and the error says what does.
        let auto = Fixed::default();
        assert!(plan(&members, &listed, max_rate(&listed, false).unwrap(), 16, auto).is_err());
        let hint = unlisted_rate_hint(&members, Some(&all), 16, auto).expect("fits at 10 MS/s");
        assert!(hint.contains("sample-rate = 10000000"), "{hint}");
        // No hint for another radio, or when 10 MS/s wouldn't help either.
        assert!(unlisted_rate_hint(&members, None, 16, auto).is_none());
        let wider = [members[0].clone(), m(xng_types::Mode::Vdl2, &[145_000_000])];
        assert!(unlisted_rate_hint(&wider, Some(&all), 16, auto).is_none());
    }

    #[test]
    fn parses_uat_outputs() {
        let t: OutputsToml = toml::from_str("uat-raw = \"0.0.0.0:30978\"\nuat-json = \"0.0.0.0:30979\"\nmode-s-only = true").unwrap();
        assert_eq!((t.uat_raw.as_deref(), t.uat_json.as_deref(), t.mode_s_only), (Some("0.0.0.0:30978"), Some("0.0.0.0:30979"), true));
        assert!(!toml::from_str::<OutputsToml>("").unwrap().mode_s_only);
    }

    #[test]
    fn parses_beast_in() {
        let t: OutputsToml = toml::from_str(r#"beast-in = "pi.local:30005""#).unwrap();
        assert_eq!(t.beast_in.as_deref(), Some("pi.local:30005"));
    }

    #[test]
    fn load_rejects_a_beast_in_without_a_port() {
        let path = std::env::temp_dir().join(format!("xng-beast-in-{}.toml", std::process::id()));
        let load_with = |addr: &str| {
            let text = format!(
                "station-id = \"T\"\n[outputs]\nbeast-in = \"{addr}\"\n[[session]]\nmode = \"acars\"\nfile = \"x.cu8\"\n"
            );
            std::fs::write(&path, text).unwrap();
            load(&path)
        };
        load_with("pi.local:30005").unwrap();
        let err = load_with("pi.local").err().expect("no port").to_string();
        assert!(err.contains("beast-in") && err.contains("HOST:PORT"), "{err}");
        std::fs::remove_file(&path).unwrap();
    }

    /// A device-string Airspy gain is the shared radio's whatever the
    /// sessions' `gain` says; without one the `gain`s must agree.
    #[test]
    fn shared_radio_gain() {
        let ok = |sdr: &str, g: &[Option<f64>]| shared_gain("t", sdr, g).map_err(|e| e.to_string());
        assert_eq!(ok("driver=airspy", &[Some(20.0), Some(20.0)]), Ok(Some(20.0)));
        assert_eq!(ok("driver=airspy", &[Some(20.0), None]), Ok(Some(20.0)));
        assert!(ok("driver=airspy", &[Some(10.0), Some(20.0)]).is_err());
        let native = cfg!(feature = "airspy");
        let r = ok("driver=airspy,sensitivity=18", &[Some(10.0), Some(20.0)]);
        assert_eq!(r.is_ok(), native, "{r:?}");
        if native {
            assert_eq!(r, Ok(None));
        }
        // backend=soapy ignores the keys, so the dB gains still have to agree.
        assert!(ok("driver=airspy,backend=soapy,sensitivity=18", &[Some(10.0), Some(20.0)]).is_err());
    }

    /// Configs written for the removed asf-2.0 outputs must still load.
    #[test]
    fn removed_asf2_keys_still_parse() {
        let toml = r#"
station-id = "XX-TEST"
[outputs]
asf2-grpc = "http://127.0.0.1:6001"
asf2-quic = "ingest:6011"
[[session]]
sdr = "driver=rtlsdr"
mode = "acars"
"#;
        let f: StationFile = toml::from_str(toml).unwrap();
        assert!(f.outputs.asf2_grpc.is_some() && f.outputs.asf2_quic.is_some());
    }

    #[test]
    fn parses_example_config() {
        let f: StationFile =
            toml::from_str(include_str!("../../contrib/station.example.toml")).unwrap();
        assert_eq!(f.station_id, "XX-KSEA-1");
        assert_eq!(f.sessions.len(), 3);
        assert!(f.outputs.feed_airframes);
        assert_eq!(f.sessions[1].mode, "vdl2");
        assert!(f.sessions[1].channels.is_empty()); // plan-derived
    }

    #[test]
    fn parses_airband_example() {
        let mut f: StationFile =
            toml::from_str(include_str!("../../contrib/station.airband.example.toml")).unwrap();
        assert_eq!(f.sessions.len(), 2);
        let a = &f.sessions[0].airband;
        a.validate().unwrap();
        assert!(a.mix);
        assert_eq!(a.channels.len(), 3);
        assert_eq!(a.channel(120_500_000).1.unwrap().atc_frequency.as_deref(), Some("airport:KSFO:TWR:120500"));
        assert_eq!(
            a.channel(120_900_000).0.squelch,
            xng_mode_airband::squelch::SquelchMode::Manual { dbfs: -48.0 }
        );
        assert_eq!(f.sessions[1].airband.channel(135_100_000).0.modulation, xng_mode_airband::Modulation::Nfm);
        let o = &f.outputs.airband;
        // The example uses Ogg recordings, Icecast and the ATC feed, which
        // all need Opus.
        #[cfg(feature = "opus")]
        o.validate().unwrap();
        #[cfg(not(feature = "opus"))]
        assert!(o.validate().is_err());
        assert_eq!(o.scan.as_ref().unwrap().priority, vec!["120.5".to_string()]);
        let atc = o.atc.as_ref().unwrap();
        assert_eq!(atc.location_precision_m, 500);
        assert_eq!(atc.server, "atc-ingest.airframes.io:4433");
        f.resolve_paths(Path::new("/srv"));
        assert_eq!(f.outputs.airband.record_dir.as_deref(), Some(Path::new("/var/lib/xng/airband")));
    }

    #[test]
    fn relative_paths_resolve_against_a_given_folder() {
        let toml = r#"
station-id = "X"
[outputs]
jsonl = "log/out.jsonl"
hfdl-output = ["decoded:json:file:path=log/hfdl.log,rotate=daily", "decoded:json:file:path=-", "udp://127.0.0.1:5542"]
aircraft-db = "/abs/db.csv"
[[session]]
file = "rec/a.cf32"
mode = "acars"
[[session]]
sdr = "driver=rtlsdr"
mode = "vdl2"
"#;
        let mut f: StationFile = toml::from_str(toml).unwrap();
        f.resolve_paths(Path::new("/stations/home"));
        assert_eq!(f.outputs.jsonl.as_deref(), Some(Path::new("/stations/home/log/out.jsonl")));
        // The joined path uses the platform's separator.
        let joined = Path::new("/stations/home").join("log/hfdl.log");
        assert_eq!(
            f.outputs.hfdl_output,
            [
                format!("decoded:json:file:path={},rotate=daily", joined.display()),
                "decoded:json:file:path=-".to_string(),
                "udp://127.0.0.1:5542".to_string(),
            ]
        );
        assert_eq!(f.outputs.aircraft_db.as_deref(), Some(Path::new("/abs/db.csv")));
        assert_eq!(f.sessions[0].file.as_deref(), Some(Path::new("/stations/home/rec/a.cf32")));
        assert!(f.sessions[1].file.is_none());
    }

    #[test]
    fn rejects_sdr_and_file_together() {
        let toml = r#"
station-id = "X"
[[session]]
sdr = "driver=rtlsdr"
file = "x.cf32"
mode = "acars"
"#;
        let f: StationFile = toml::from_str(toml).unwrap();
        // load() enforces the exclusivity; emulate via the same check
        assert!(!(f.sessions[0].sdr.is_some() ^ f.sessions[0].file.is_some()));
    }

    #[test]
    fn rejects_unknown_fields() {
        let toml = r#"
station-id = "X"
typo-field = 1
[[session]]
sdr = "driver=rtlsdr"
mode = "acars"
"#;
        assert!(toml::from_str::<StationFile>(toml).is_err());
    }

    #[test]
    fn legacy_feed_airframes_routes_acars_only() {
        // The old boolean still feeds ACARS only, station id verbatim — the
        // live-station behavior must not change.
        let toml = r#"
station-id = "KE-KSEA-TEST"
[outputs]
feed-airframes = true
[[session]]
sdr = "driver=rtlsdr,serial=1"
mode = "acars"
[[session]]
sdr = "driver=rtlsdr,serial=2"
mode = "vdl2"
"#;
        let f: StationFile = toml::from_str(toml).unwrap();
        let r = airframes_router(&f);
        assert_eq!(r.routes.len(), 1, "only the ACARS session feeds");
        let route = &r.routes[0];
        assert_eq!(route.mode, Mode::AcarsPoa);
        assert_eq!(route.target.station_id, "KE-KSEA-TEST"); // verbatim, no suffix
        assert_eq!(route.target.port, 5550);
        assert_eq!(route.sdr_id.as_deref(), Some("driver=rtlsdr,serial=1"));
    }

    #[test]
    fn airframes_transport_quic() {
        let toml = r#"
station-id = "KE-KSEA"
[outputs.airframes]
transport = "quic"
quic-endpoint = "gw.example:5580"
[[session]]
sdr = "rtl-acars"
mode = "acars"
"#;
        let f: StationFile = toml::from_str(toml).unwrap();
        let q = airframes_router(&f).quic.expect("quic uplink");
        // A mode with no per-port ingest is routed through the gateway only.
        let with_stdc = format!("{toml}[[session]]\nsdr = \"rtl-stdc\"\nmode = \"std-c\"\n");
        let r = airframes_router(&toml::from_str(&with_stdc).unwrap());
        let stdc = r.routes.iter().find(|x| x.mode == Mode::StdC).expect("std-c route");
        assert_eq!(stdc.target.proto, crate::outputs::airframes::Proto::Gateway);
        assert_eq!(q.endpoint, "gw.example:5580");
        assert_eq!(q.transport, "auto");
        // Default: the feed gateway too.
        let f: StationFile = toml::from_str(&toml.replace("transport = \"quic\"\n", "")).unwrap();
        assert_eq!(airframes_router(&f).quic.expect("quic by default").transport, "auto");
        // `ports` opts out: per-port only.
        let f: StationFile = toml::from_str(&toml.replace("transport = \"quic\"", "transport = \"ports\"")).unwrap();
        assert!(airframes_router(&f).quic.is_none());
    }

    #[test]
    fn airframes_block_resolves_per_session() {
        let toml = r#"
station-id = "KE-KSEA"
[outputs.airframes]
enabled = true
auto-suffix = true
[[session]]
sdr = "rtl-acars"
mode = "acars"
[[session]]
sdr = "rtl-acars2"
mode = "acars"
feed = false
[[session]]
sdr = "rtl-acars3"
mode = "acars"
airframes-station-id = "KE-KSEA-CUSTOM"
"#;
        let f: StationFile = toml::from_str(toml).unwrap();
        let r = airframes_router(&f);
        assert_eq!(r.routes.len(), 2, "feed=false session is dropped");
        let s1 = r.routes.iter().find(|x| x.sdr_id.as_deref() == Some("rtl-acars")).unwrap();
        assert_eq!(s1.target.station_id, "KE-KSEA-ACARS"); // auto-suffix
        let s3 = r.routes.iter().find(|x| x.sdr_id.as_deref() == Some("rtl-acars3")).unwrap();
        assert_eq!(s3.target.station_id, "KE-KSEA-CUSTOM"); // session override wins
        assert!(r.routes.iter().all(|x| x.sdr_id.as_deref() != Some("rtl-acars2")));
    }

    #[test]
    fn airframes_routes_carry_station_uuids() {
        let toml = r#"
station-id = "KE-UUID"
station-uuid = "3F2B8C1E-7D4A-4C9E-9B1F-2A6E5D4C3B2A"
[outputs.airframes]
[outputs.airframes.vdl2]
station-id = "KE-UUID-VDL2"
station-uuid = "11111111-2222-4333-8444-555555555555"
[[session]]
sdr = "uuid-acars"
mode = "acars"
[[session]]
sdr = "uuid-vdl2"
mode = "vdl2"
[[session]]
sdr = "uuid-hfdl"
mode = "hfdl"
airframes-station-id = "KE-UUID-HF"
"#;
        let f: StationFile = toml::from_str(toml).unwrap();
        let r = airframes_router(&f);
        let by = |sdr: &str| r.routes.iter().find(|x| x.sdr_id.as_deref() == Some(sdr)).unwrap();
        // The base station takes the top-level UUID, lower-cased.
        assert_eq!(by("uuid-acars").target.station_uuid.as_deref(), Some("3f2b8c1e-7d4a-4c9e-9b1f-2a6e5d4c3b2a"));
        assert_eq!(by("uuid-vdl2").target.station_uuid.as_deref(), Some("11111111-2222-4333-8444-555555555555"));
        // No UUID set: one is kept for the session's slot, first derived from
        // its ident.
        let hf = by("uuid-hfdl").target.station_uuid.clone().unwrap();
        assert!(crate::outputs::station_uuid::parse(&hf).is_some());
        assert_eq!(airframes_router(&f).routes[2].target.station_uuid.as_deref(), Some(hf.as_str()));
    }

    #[test]
    fn aero_l_and_aero_c_share_one_station_uuid() {
        // Both read `[outputs.airframes.aero]`, so they feed one station.
        // After a rename, a newly added aero-c session must keep the UUID
        // the aero-l one saved.
        let tag = uuid::Uuid::new_v4().simple().to_string()[..8].to_uppercase();
        let old = format!(
            "station-id = \"KE-{tag}\"\n[outputs.airframes]\n[outputs.airframes.aero]\nstation-id = \"KE-{tag}-OLD\"\n[[session]]\nsdr = \"aero-l\"\nmode = \"aero-l\"\n"
        );
        let f: StationFile = toml::from_str(&old).unwrap();
        let first = airframes_router(&f).routes[0].target.station_uuid.clone().unwrap();
        let renamed = format!(
            "{}[[session]]\nsdr = \"aero-c\"\nmode = \"aero-c\"\n",
            old.replace("-OLD", "-NEW")
        );
        let f: StationFile = toml::from_str(&renamed).unwrap();
        let r = airframes_router(&f);
        assert_eq!(r.routes.len(), 2);
        for route in &r.routes {
            assert_eq!(route.target.station_uuid.as_deref(), Some(first.as_str()));
        }
    }

    #[test]
    fn airframes_disabled_block_feeds_nothing() {
        let toml = r#"
station-id = "KE-KSEA"
[outputs.airframes]
enabled = false
[[session]]
sdr = "rtl-acars"
mode = "acars"
"#;
        let f: StationFile = toml::from_str(toml).unwrap();
        assert!(airframes_router(&f).is_empty());
    }

    #[test]
    fn vdl2_routes_via_dumpvdl2_serializer() {
        // VDL2's native serializer (FEED-2.1, dumpvdl2 decoded:json) is wired,
        // so a configured VDL2 decoder routes to the VDL2 ingest (:5552).
        let toml = r#"
station-id = "KE-KSEA"
[outputs.airframes]
enabled = true
[outputs.airframes.vdl2]
enabled = true
[[session]]
sdr = "rtl-vdl2"
mode = "vdl2"
"#;
        let f: StationFile = toml::from_str(toml).unwrap();
        let r = airframes_router(&f);
        let target = r.resolve(xng_types::Mode::Vdl2, Some("rtl-vdl2")).expect("VDL2 routed");
        assert_eq!(target.port, 5552);
    }

    #[test]
    fn sonde_targets_are_checked_like_the_other_modes() {
        let toml = r#"
station-id = "XX-KHVN"
[outputs.airframes]
[outputs.airframes.sonde]
targets = ["http://192.168.1.20:5573"]
[[session]]
sdr = "rtl-sonde"
mode = "sonde"
"#;
        let f: StationFile = toml::from_str(toml).unwrap();
        let e = f.outputs.airframes.as_ref().unwrap().check().unwrap_err();
        assert!(e.contains("[outputs.airframes.sonde]") && e.contains("not http"), "{e}");
    }

    #[test]
    fn disabled_blocks_are_not_checked() {
        let check = |block: &str| {
            let toml = format!("station-id = \"X\"\n[outputs.airframes]\n[outputs.airframes.sonde]\n{block}\n[[session]]\nsdr = \"r\"\nmode = \"sonde\"\n");
            toml::from_str::<StationFile>(&toml).unwrap().outputs.airframes.unwrap().check()
        };
        let bad = "targets = [\"http://h:1\"]";
        check(&format!("enabled = false\n{bad}")).unwrap();
        assert!(check(bad).is_err());
        assert!(check(&format!("enabled = true\n{bad}")).is_err());
    }

    fn check_sonde(parent: &str, targets: &str) -> Result<(), String> {
        let toml = format!("station-id = \"X\"\n[outputs.airframes]\n{parent}\n[outputs.airframes.sonde]\ntargets = [\"{targets}\"]\n[[session]]\nsdr = \"r\"\nmode = \"sonde\"\n");
        toml::from_str::<StationFile>(&toml).unwrap().outputs.airframes.unwrap().check()
    }

    /// A self-signed certificate written to `path`.
    fn write_ca(path: &Path) {
        let cert = rcgen::generate_simple_self_signed(vec!["gw.lab".to_string()]).unwrap();
        std::fs::write(path, cert.cert.pem()).unwrap();
    }

    /// A CA file with one certificate, as a path a TOML string can hold.
    fn ca_file() -> String {
        // One file per call: the tests run on parallel threads.
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("xng-station-ca-{}-{n}.pem", std::process::id()));
        write_ca(&path);
        path.to_string_lossy().replace('\\', "/")
    }

    /// [`check_sonde`], then the checks of what is read from disk.
    fn check_sonde_files(parent: &str, targets: &str) -> Result<(), String> {
        let toml = format!("station-id = \"X\"\n[outputs.airframes]\n{parent}\n[outputs.airframes.sonde]\ntargets = [\"{targets}\"]\n[[session]]\nsdr = \"r\"\nmode = \"sonde\"\n");
        let af = toml::from_str::<StationFile>(&toml).unwrap().outputs.airframes.unwrap();
        af.check()?;
        af.check_files()
    }

    #[test]
    fn a_disabled_airframes_block_is_not_checked() {
        check_sonde("enabled = false", "http://h:1").unwrap();
        assert!(check_sonde("enabled = true", "http://h:1").is_err());
    }

    #[test]
    fn a_gateway_target_needs_the_gateway() {
        // `transport = "ports"` has no gateway, so nothing would be sent.
        let ports = "transport = \"ports\"";
        assert!(check_sonde(ports, "gateway://feed.airframes.io:5573").is_err());
        check_sonde(ports, "udp://192.168.1.20:5573").unwrap();
        check_sonde("transport = \"quic-only\"", "gateway://feed.airframes.io:5573").unwrap();
    }

    // The router builds its uplink from these settings; when they are refused
    // it logs that and feeds per port, so a gateway target would get nothing.
    #[test]
    fn a_gateway_target_needs_settings_that_make_an_uplink() {
        let gateway = "gateway://feed.airframes.io:5573";
        let err = check_sonde("transport = \"tcp\"", gateway).unwrap_err();
        assert!(err.contains("[outputs.airframes.sonde]") && err.contains("got \"tcp\""), "{err}");
        let err = check_sonde("quic-ca = \"ca.pem\"\nquic-insecure = true", gateway).unwrap_err();
        assert!(err.contains("[outputs.airframes.sonde]") && err.contains("mutually exclusive"), "{err}");
        // Each of the two alone makes one, as does every named transport.
        check_sonde(&format!("quic-ca = \"{}\"", ca_file()), gateway).unwrap();
        check_sonde("quic-insecure = true", gateway).unwrap();
        for ok in ["quic", "quic-only", "tls"] {
            check_sonde(&format!("transport = \"{ok}\""), gateway).unwrap();
        }
        // A target that is not the gateway does not use them, nor does a
        // disabled block.
        check_sonde("transport = \"tcp\"", "udp://192.168.1.20:5573").unwrap();
        check_sonde("enabled = false\ntransport = \"tcp\"", gateway).unwrap();
    }

    #[test]
    fn a_gateway_target_must_name_airframes() {
        // Only the feed gateway carries these, so no other host is reached.
        assert!(check_sonde("", "gateway://192.168.1.20:5573").is_err());
        check_sonde("", "gateway://feed.airframes.io:5573").unwrap();
        // A self-hosted gateway may be named too.
        let lab = "quic-endpoint = \"gw.lab:5580\"";
        check_sonde(lab, "gateway://gw.lab:5580").unwrap();
        assert!(check_sonde(lab, "gateway://192.168.1.20:5573").is_err());
    }

    // The router builds the uplink from these. A CA file it cannot read stops
    // the uplink at start, and an endpoint that is not host:port fails every
    // connect: every gateway message is then dropped, with only a log line.
    #[test]
    fn a_gateway_target_needs_an_uplink_that_can_start() {
        let gateway = "gateway://feed.airframes.io:5573";
        for bad in ["https://feed.airframes.io:5573", "feed.airframes.io", "feed.airframes.io:port", "bad/host:5580"] {
            let err = check_sonde(&format!("quic-endpoint = \"{bad}\""), gateway).unwrap_err();
            assert!(err.contains("host:port"), "{bad}: {err}");
        }
        // Loading checks the shape only: a relative CA is read from the
        // station file's folder, which loading does not know yet.
        let missing = "quic-ca = \"/nonexistent/xng-ca.pem\"";
        check_sonde(missing, gateway).unwrap();
        let err = check_sonde_files(missing, gateway).unwrap_err();
        assert!(err.contains("cannot read CA file"), "{err}");
        // The insecure mode reads no file, and a CA file that reads is fine.
        check_sonde_files("quic-insecure = true", gateway).unwrap();
        check_sonde_files(&format!("quic-ca = \"{}\"", ca_file()), gateway).unwrap();
        check_sonde_files("quic-endpoint = \"[::1]:5580\"", "gateway://[::1]:5580").unwrap();
    }

    // A desktop opens the file from another working directory and resolves
    // its relative paths against the file's folder after loading.
    #[test]
    fn a_relative_ca_is_read_from_the_station_files_folder() {
        let dir = std::env::temp_dir().join(format!("xng-station-rel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("station.toml");
        std::fs::write(
            &path,
            "station-id = \"X\"\n[outputs.airframes]\nquic-ca = \"rel-ca.pem\"\n[outputs.airframes.sonde]\ntargets = [\"gateway://feed.airframes.io:5573\"]\n[[session]]\nsdr = \"r\"\nmode = \"sonde\"\n",
        )
        .unwrap();
        let mut f = load(&path).unwrap();
        f.resolve_paths(&dir);
        let af = f.outputs.airframes.as_ref().unwrap();
        let err = af.check_files().unwrap_err();
        assert!(err.contains("cannot read CA file") && err.contains("rel-ca.pem"), "{err}");
        write_ca(&dir.join("rel-ca.pem"));
        af.check_files().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_gateway_host_is_matched_without_regard_to_case() {
        // Host names are case-insensitive, and the target keeps the case it was written in.
        check_sonde("", "gateway://FEED.AIRFRAMES.IO:5573").unwrap();
        check_sonde("quic-endpoint = \"GW.LAB:5580\"", "gateway://gw.lab:5580").unwrap();
        check_sonde("quic-endpoint = \"gw.lab:5580\"", "gateway://GW.LAB:5580").unwrap();
        assert!(check_sonde("", "gateway://OTHER.EXAMPLE:5573").is_err());
        assert!(check_sonde("quic-endpoint = \"GW.LAB:5580\"", "gateway://other.lab:5580").is_err());
    }

    #[test]
    fn a_mode_can_feed_several_targets() {
        let toml = r#"
station-id = "XX-KHVN"
[outputs.airframes]
[outputs.airframes.vdl2]
station-id = "XX-KHVN-VDL2"
targets = ["tcp://feed.airframes.io:5553", "192.168.1.20:15555"]
[outputs.airframes.acars]
targets = ["feed.airframes.io:5550", "udp://192.168.1.20:15550"]
[[session]]
sdr = "rtl-vdl2"
mode = "vdl2"
[[session]]
sdr = "rtl-acars"
mode = "acars"
"#;
        let f: StationFile = toml::from_str(toml).unwrap();
        f.outputs.airframes.as_ref().unwrap().check().unwrap();
        let r = airframes_router(&f);
        let got = |mode, sdr| -> Vec<(String, Proto, String)> {
            r.resolve_all(mode, Some(sdr))
                .iter()
                .map(|t| (t.endpoint(), t.proto, t.station_id.clone()))
                .collect()
        };
        assert_eq!(
            got(Mode::Vdl2, "rtl-vdl2"),
            [
                ("feed.airframes.io:5553".into(), Proto::Tcp, "XX-KHVN-VDL2".into()),
                // No prefix: VDL2's usual transport.
                ("192.168.1.20:15555".into(), Proto::Udp, "XX-KHVN-VDL2".into()),
            ]
        );
        assert_eq!(
            got(Mode::AcarsPoa, "rtl-acars"),
            [
                ("feed.airframes.io:5550".into(), Proto::Udp, "XX-KHVN".into()),
                ("192.168.1.20:15550".into(), Proto::Udp, "XX-KHVN".into()),
            ]
        );
    }

    #[test]
    fn feed_target_strings_are_checked() {
        let parse = |s: &str| FeedTargetToml::try_from(s.to_string());
        assert_eq!(
            parse("tcp://feed.airframes.io:5553").unwrap(),
            FeedTargetToml { proto: Some(Proto::Tcp), host: "feed.airframes.io".into(), port: 5553 }
        );
        assert_eq!(parse("[::1]:5550").unwrap().host, "[::1]");
        for bad in ["feed.airframes.io", "zmq://h:1", "h:0", "h:port", ":5550", "tcp://h:5553/x"] {
            assert!(parse(bad).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn nmea_udp_takes_one_target_or_a_list() {
        let parse = |line: &str| {
            let toml = format!("station-id = \"X\"\n[outputs]\n{line}\n[[session]]\nsdr = \"r\"\nmode = \"ais\"\n");
            toml::from_str::<StationFile>(&toml).unwrap().outputs.nmea_udp
        };
        assert_eq!(parse("nmea-udp = \"data.aishub.net:2345\""), vec!["data.aishub.net:2345"]);
        assert_eq!(
            parse("nmea-udp = [\"5.9.207.224:10412\", \"ais.vesselfinder.com:5733\"]"),
            vec!["5.9.207.224:10412", "ais.vesselfinder.com:5733"]
        );
        assert!(parse("nmea-tcp = \"0.0.0.0:10110\"").is_empty(), "no target, no output");
        // Blanks parse as sent; the output drops them (`nmea_udp::targets`).
        assert_eq!(parse("nmea-udp = [\"a:1\", \"\"]"), vec!["a:1", ""]);
    }

    #[test]
    fn target_mistakes_are_refused() {
        let check = |block: &str| {
            let toml = format!("station-id = \"X\"\n[outputs.airframes]\n{block}\n[[session]]\nsdr = \"r\"\nmode = \"vdl2\"\n");
            toml::from_str::<StationFile>(&toml).unwrap().outputs.airframes.unwrap().check()
        };
        let err = check("[outputs.airframes.vdl2]\nport = 5553\ntargets = [\"h:1\"]").unwrap_err();
        assert!(err.contains("not both"), "{err}");
        let err = check("[outputs.airframes.vdl2]\ntargets = []").unwrap_err();
        assert!(err.contains("empty"), "{err}");
        let err = check("[outputs.airframes.vdl2]\ntargets = [\"http://h:1\"]").unwrap_err();
        assert!(err.contains("udp or tcp"), "{err}");
        let err = check("[outputs.airframes.ais]\ntargets = [\"udp://h:1\"]").unwrap_err();
        assert!(err.contains("http"), "{err}");
        assert!(check("[outputs.airframes.ais]\ntargets = [\"h:5599\", \"http://h2:80\"]").is_ok());
        // A malformed entry fails while parsing.
        let toml = "station-id = \"X\"\n[outputs.airframes.vdl2]\ntargets = [\"nope\"]\n[[session]]\nsdr = \"r\"\nmode = \"vdl2\"\n";
        assert!(toml::from_str::<StationFile>(toml).is_err());
    }

    #[test]
    fn rejects_unknown_airframes_mode_table() {
        // ADS-B has no Airframes ingest; the schema rejects the sub-table.
        let toml = r#"
station-id = "X"
[outputs.airframes.adsb]
enabled = true
[[session]]
sdr = "rtl"
mode = "adsb"
"#;
        assert!(toml::from_str::<StationFile>(toml).is_err());
    }
}
