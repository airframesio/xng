//! xng — next-generation multi-mode SDR decoder.
//!
//! M1: native ACARS decoding from SDR hardware or IQ recordings, with
//! console/JSONL outputs and acarsdec-compatible Airframes feeding.


use clap::{Args, Parser, Subcommand};
use xng::sdr_open::open_sdr_for;
use xng::tuning::{self, parse_receiver_pos, parse_tune, resolve_tune_auto};
use xng::{commands, outputs, runtime, satmap, sdr_args, tui};
use xng::outputs::console::ConsoleFormat;
use std::path::PathBuf;
use xng_sdr::{FileIqSource, IqFormat};

#[derive(Parser)]
#[command(name = "xng", version, about = "Next-generation multi-mode SDR decoder (ACARS, VDL2, HFDL, satcom, AIS, ...)")]
struct Cli {
    /// Increase log verbosity (-v info, -vv debug, -vvv trace)
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    verbose: u8,

    /// Decode worker threads for parallel channelization / burst demod
    /// (Iridium wideband FFT + per-burst extract, and other parallel decode
    /// paths). Default: auto — all available CPU cores.
    #[arg(long, global = true)]
    decode_threads: Option<usize>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Args, Clone)]
struct TuneOpts {
    /// Decode mode: acars, vdl2, hfdl, aero, aero-c, std-c, ais, adsb, iridium,
    /// uat, sarsat, dsc, navtex, sonde, ads-l, atcs, itc, aprs, pocsag, eot, flex,
    /// ft8, ft4, wspr (amateur weak-signal modes; the channel is the dial frequency),
    /// vdes, time, dme, meshtastic, meshcore, fanet, vor, ils (localizer and
    /// glideslope), rid-wifi (drone Remote ID, 20 MS/s on the Wi-Fi channel), dji-droneid (DJI drones, 15.36 MS/s),
    /// fpv (analog FPV video transmitter detection),
    /// ble (advertising on 2402/2426/2480 MHz), bt-classic,
    /// ble5 (Bluetooth 5 extended advertising and long range),
    /// analog-video (PAL/NTSC drone video, tuned to the carrier),
    /// drone-link (encrypted drone control and video links, found by signal),
    /// or drone-rf (drone and controller RF fingerprinting);
    /// rid-bt (drone Remote ID over Bluetooth) listens on a Bluetooth
    /// advertising channel (2402, 2426 or 2480 MHz at 2 MS/s or more), and
    /// `decode` also takes a pcap, pcapng or btsnoop capture, or `-` for one
    /// piped on stdin
    #[arg(short, long, default_value = "acars")]
    mode: String,
    /// Capture sample rate in Hz (must be an integer multiple of the
    /// mode's channel rate: 24 kHz for ACARS, 48 kHz for AIS; 2400000
    /// works for both). The tui derives it from the mode's plan when
    /// omitted; decode/listen require it.
    #[arg(short = 'r', long)]
    sample_rate: Option<f64>,
    /// Capture center frequency (e.g. 131.500M). The tui derives it from
    /// the channel set when omitted; decode/listen require it.
    #[arg(short = 'c', long)]
    center_freq: Option<String>,
    /// Channel frequencies, comma separated (e.g. 131.550,131.725). The
    /// tui falls back to the mode's built-in plan (as many channels as
    /// fit the capture width and CPU budget); decode/listen require it.
    /// Airband listen/decode: `auto` picks the ATC channels near
    /// --receiver-pos from the Airframes ATC catalog (listen also picks -c,
    /// and -r 2400000, unless given). The tui does not take `auto`.
    #[arg(long, value_delimiter = ',')]
    channels: Vec<String>,
    /// Receiver location as lat,lon (e.g. 38.69,-121.59) — enables
    /// ADS-B surface-position decoding
    #[arg(long)]
    receiver_pos: Option<String>,
    /// Only pass ACARS messages with these labels (comma separated,
    /// e.g. H1,Q0). Non-ACARS messages always pass.
    #[arg(long, value_delimiter = ',')]
    filter_labels: Vec<String>,
    /// Drop ACARS messages with these labels (comma separated)
    #[arg(long, value_delimiter = ',')]
    exclude_labels: Vec<String>,
    /// Demod effort: 'max' scans every timing grid (default for file
    /// decode), 'live' trims to a real-time budget (default for SDR
    /// commands; matters on Pi-class hardware)
    #[arg(long)]
    demod_effort: Option<runtime::DemodEffort>,
    /// VDL2 only: reject bursts whose carrier offset exceeds this many ppm
    #[arg(long)]
    max_ppm: Option<f64>,
    /// Meshtastic/MeshCore/FANET: LoRa preset (fanet-eu, fanet-us, fanet-as;
    /// LongFast, MediumFast, ShortTurbo, ...
    /// or meshcore-us, meshcore-eu, meshcore-anz). Default: LongFast for
    /// meshtastic; meshcore-us, or meshcore-eu in the 868 MHz band
    #[arg(long)]
    lora_preset: Option<String>,
    /// Meshtastic/MeshCore: spreading factor(s) to listen for, comma
    /// separated (overrides the preset; each adds one demodulator)
    #[arg(long, value_delimiter = ',')]
    lora_sf: Vec<u8>,
    /// Meshtastic/MeshCore: LoRa bandwidth in kHz (overrides the preset)
    #[arg(long)]
    lora_bw: Option<f64>,
    /// Meshtastic: extra channel to decrypt, as NAME=BASE64KEY (repeatable;
    /// the default key on every preset's channel is always tried)
    #[arg(long)]
    meshtastic_key: Vec<String>,
    /// MeshCore: extra group channel, as #hashtag or NAME=BASE64KEY
    /// (repeatable; the Public channel is always tried)
    #[arg(long)]
    meshcore_channel: Vec<String>,
    /// Sonde: scan the capture's part of 400-406 MHz and decode every sonde
    /// found (default true; listed --channels are always decoded too)
    #[arg(long)]
    sonde_scan: Option<bool>,
    /// Sonde: never decode these frequencies or ranges (comma separated MHz,
    /// e.g. 403.500,401.100-401.200)
    #[arg(long, value_delimiter = ',')]
    sonde_lockout: Vec<String>,
    /// Sonde: scan threshold over the noise floor in dB (default 8)
    #[arg(long)]
    sonde_threshold: Option<f32>,
    /// Sonde: most sondes decoded at once by the scanner (default 6)
    #[arg(long)]
    sonde_max_channels: Option<usize>,
    /// Sonde: band to scan, lo-hi in MHz (default 400-406)
    #[arg(long)]
    sonde_band: Option<String>,
    /// FPV: scan these band groups by retuning the radio (comma separated:
    /// 5g8 = bands A/B/E/F/R, 5g8x = H, 5g3 = D/U/O/L, 1g2, all). Without
    /// it the session watches the tuned centre only
    #[arg(long, value_delimiter = ',')]
    fpv_scan: Vec<String>,
    /// FPV: detection threshold over the noise floor in dB (default 5)
    #[arg(long)]
    fpv_threshold: Option<f32>,
    /// FPV: report only carriers whose video line sync was confirmed
    #[arg(long)]
    fpv_confirmed_only: bool,
    /// FPV: milliseconds analysed per decision and per scan hop (default 40)
    #[arg(long)]
    fpv_dwell_ms: Option<f64>,
    /// Bluetooth 5: decode only LE Coded (long range) packets, skipping
    /// extended advertising on LE 1M and LE 2M (less CPU per channel)
    #[arg(long)]
    ble5_coded_only: bool,
}

impl TuneOpts {
    /// Install the session's LoRa mesh settings (first call wins).
    fn install_lora(&self) {
        let mut cfg = xng_mode_lora::LoraConfig {
            preset: self.lora_preset.clone(),
            sfs: self.lora_sf.clone(),
            bw_hz: self.lora_bw.map(|k| k * 1e3),
            ..Default::default()
        };
        if let Some(p) = &cfg.preset {
            if xng_mode_lora::named_preset(p).is_none() {
                eprintln!("xng: unknown --lora-preset {p}");
                std::process::exit(2);
            }
        }
        for k in &self.meshtastic_key {
            match xng_mode_lora::parse_meshtastic_key(k) {
                Ok(c) => cfg.meshtastic_channels.push(c),
                Err(e) => {
                    // The value may hold a private key: never echo it.
                    eprintln!("xng: --meshtastic-key: {e}");
                    std::process::exit(2);
                }
            }
        }
        for c in &self.meshcore_channel {
            match xng_mode_lora::parse_meshcore_channel(c) {
                Ok(c) => cfg.meshcore_channels.push(c),
                Err(e) => {
                    eprintln!("xng: --meshcore-channel: {e}");
                    std::process::exit(2);
                }
            }
        }
        xng_mode_lora::set_config(cfg);
    }

    /// The FPV detection settings these flags describe.
    fn fpv(&self) -> xng::fpv_scan::FpvSettings {
        xng::fpv_scan::FpvSettings {
            scan: self.fpv_scan.clone(),
            threshold_db: self.fpv_threshold,
            confirmed_only: self.fpv_confirmed_only,
            dwell_ms: self.fpv_dwell_ms,
            settle_ms: None,
        }
    }

    /// The sonde scanning settings these flags describe.
    fn sonde(&self) -> xng::sonde_scan::SondeScanSettings {
        xng::sonde_scan::SondeScanSettings {
            scan: self.sonde_scan.unwrap_or(true),
            lockout: self.sonde_lockout.clone(),
            threshold_db: self.sonde_threshold,
            max_channels: self.sonde_max_channels,
            band: self.sonde_band.clone(),
            channels_listed: !self.channels.is_empty(),
        }
    }

    /// The library-level tune request these flags describe.
    fn tune(&self) -> tuning::Tune {
        self.install_lora();
        xng_mode_ble5::set_config(xng_mode_ble5::Ble5Config {
            uncoded: !self.ble5_coded_only,
            ..Default::default()
        });
        tuning::Tune {
            mode: self.mode.clone(),
            sample_rate: self.sample_rate,
            center_freq: self.center_freq.clone(),
            channels: self.channels.clone(),
            receiver_pos: self.receiver_pos.clone(),
            filter_labels: self.filter_labels.clone(),
            exclude_labels: self.exclude_labels.clone(),
            demod_effort: self.demod_effort,
            max_ppm: self.max_ppm,
        }
    }
}

#[derive(Args)]
struct OutputOpts {
    /// Print messages as raw JSON instead of pretty one-liners
    #[arg(long)]
    json: bool,
    /// Append normalized messages to a JSONL file
    #[arg(long)]
    jsonl: Option<PathBuf>,
    /// Send JSON datagrams to host:port (repeatable): acarsdec-compatible
    /// for ACARS, dumphfdl-compatible for HFDL
    #[arg(long)]
    udp: Vec<String>,
    /// Send HFDL as dumphfdl sends it (its decoded:json, one message per
    /// datagram or line), for HFDL Observer, acars_router and acarshub
    /// (repeatable). Takes dumphfdl's own --output value
    /// (decoded:json:udp:address=HOST,port=PORT, also tcp and
    /// file:path=FILE[,rotate=hourly|daily]); decoded:text:... or text:
    /// before a short form writes dumphfdl's text instead
    /// or HOST:PORT, udp://HOST:PORT, tcp://HOST:PORT, or - for stdout
    /// (which replaces the normal console output)
    #[arg(long, value_name = "TARGET")]
    hfdl_output: Vec<String>,
    /// HFDL: also report each MPDU, ahead of its LPDUs (dumphfdl
    /// --output-mpdus)
    #[arg(long)]
    hfdl_mpdus: bool,
    /// HFDL: also report PDUs that fail their checksum (dumphfdl
    /// --output-corrupted-pdus); a failed MPDU shows with --hfdl-mpdus
    #[arg(long)]
    hfdl_corrupted_pdus: bool,
    /// HFDL text output: a hex dump of each PDU (dumphfdl --raw-frames)
    #[arg(long)]
    hfdl_raw_frames: bool,
    /// HFDL text output: times in UTC instead of local time
    #[arg(long)]
    hfdl_utc: bool,
    /// HFDL text output: times with milliseconds
    #[arg(long)]
    hfdl_milliseconds: bool,
    /// HFDL system table file to use in place of the built-in one
    /// (dumphfdl's systable.conf format, or JSON as xng saves it)
    #[arg(long, value_name = "FILE")]
    hfdl_system_table: Option<PathBuf>,
    /// Write a newer HFDL system table heard on the air to this file
    /// (dumphfdl's format; JSON when the name ends in .json)
    #[arg(long, value_name = "FILE")]
    hfdl_system_table_save: Option<PathBuf>,
    /// Send HFDL link counters to a StatsD server at host:port, under
    /// dumphfdl's metric names
    #[arg(long, value_name = "HOST:PORT")]
    statsd: Option<String>,
    /// StatsD name prefix (default xng.hfdl.<station-id>; dumphfdl's is
    /// dumphfdl.<station-id>)
    #[arg(long, value_name = "PREFIX")]
    statsd_prefix: Option<String>,
    /// Feed Airframes (acarsdec JSON to feed.airframes.io:5550); requires --station-id
    #[arg(long)]
    feed_airframes: bool,
    /// Station ident (e.g. XX-KSEA-ACARS1)
    #[arg(long)]
    station_id: Option<String>,
    /// How --feed-airframes sends: `quic` (the default: every feed as its
    /// own stream on one connection to the feed gateway, TLS over TCP when
    /// UDP is blocked; per-port while it is down) or `ports` (one
    /// UDP/TCP/HTTP ingest per mode only). Also `quic-only` and `tls`.
    #[arg(long)]
    airframes_transport: Option<String>,
    /// Feed gateway host:port for the quic transport
    /// (default feed.airframes.io:5580)
    #[arg(long)]
    airframes_quic_endpoint: Option<String>,
    /// PEM certificate/CA to trust for the feed gateway (self-hosted)
    #[arg(long)]
    airframes_quic_ca: Option<PathBuf>,
    /// DANGEROUS: no certificate check for the feed gateway. Lab use only.
    #[arg(long)]
    airframes_quic_insecure: bool,
    /// Also feed drone detections (Remote ID, DJI DroneID, drone links, RF
    /// fingerprints, FPV video) to Airframes. Off by default; they go
    /// through the feed gateway once it lists them.
    #[arg(long)]
    airframes_drones: bool,
    /// Removed: asf-2.0 is gone (feed Airframes with --feed-airframes).
    /// Still accepted so old command lines start; warns and does nothing.
    #[arg(long, hide = true)]
    asf2_grpc: Option<String>,
    /// Removed with asf-2.0; accepted and ignored.
    #[arg(long, hide = true)]
    asf2_quic: Option<String>,
    /// Removed with asf-2.0; accepted and ignored.
    #[arg(long, hide = true)]
    asf2_quic_ca: Option<PathBuf>,
    /// Removed with asf-2.0; accepted and ignored.
    #[arg(long, hide = true)]
    asf2_quic_insecure: bool,
    /// Serve Prometheus metrics on this address (e.g. 0.0.0.0:9090)
    #[arg(long)]
    metrics: Option<String>,
    /// Serve SBS-1/BaseStation output on this address (e.g. 0.0.0.0:30003;
    /// Mode S/ADS-B messages only)
    #[arg(long)]
    sbs: Option<String>,
    /// Serve Beast binary frames (Mode S) over TCP, dump1090-style
    /// (e.g. 0.0.0.0:30005)
    #[arg(long)]
    beast: Option<String>,
    /// Keep positions from other modes (UAT, HFDL, ACARS) off --sbs and
    /// --beast, so they carry only received Mode S. For a station that
    /// feeds ADS-B networks from one of them
    #[arg(long)]
    mode_s_only: bool,
    /// Serve UAT 978 MHz frames over TCP as dump978-fa does (e.g.
    /// 0.0.0.0:30978), for readsb, PiAware and skyaware978
    #[arg(long)]
    uat_raw: Option<String>,
    /// Serve decoded UAT aircraft messages as dump978-fa's JSON (e.g.
    /// 0.0.0.0:30979), for rbfeeder
    #[arg(long)]
    uat_json: Option<String>,
    /// Show a remote Beast feed (HOST:PORT) on the web dashboard only; needs --http. Never forwarded to any output
    #[arg(long, value_parser = outputs::beast_in::check_addr)]
    beast_in: Option<String>,
    /// Serve raw NMEA AIVDM over TCP (e.g. 0.0.0.0:10110)
    #[arg(long)]
    nmea_tcp: Option<String>,
    /// Push raw NMEA AIVDM as UDP datagrams to this target (e.g. host:10110).
    /// Repeat it, or separate targets with commas, to feed several AIS
    /// networks at once; each gets every sentence.
    #[arg(long, value_delimiter = ',', value_parser = outputs::nmea_udp::check_target)]
    nmea_udp: Vec<String>,
    /// Prefix NMEA output with a tag-block (\s:<station>,c:<unix_ts>*HH\)
    #[arg(long)]
    nmea_tag_blocks: bool,
    /// Send Iridium GSM (CC/MM/SMS) frames to Wireshark via GSMTAP/UDP
    /// (default 127.0.0.1:4729 when given without an address)
    #[arg(long, num_args = 0..=1, default_missing_value = "127.0.0.1:4729")]
    gsmtap: Option<String>,
    /// Label Iridium ring alerts with the broadcasting satellite via SGP4
    /// (default: auto-fetch Iridium-NEXT TLEs from Celestrak; or give a
    /// local TLE file path)
    #[arg(long, num_args = 0..=1, default_missing_value = "auto")]
    iridium_satmap: Option<String>,
    /// JSON file mapping hex VDL2 ground-station addresses to names
    /// (shown in console output)
    #[arg(long)]
    gs_file: Option<PathBuf>,
    /// Aircraft database CSV (tar1090/Mictronics format: icao;reg;type)
    /// enriching the web dashboard with registrations and types
    #[arg(long)]
    aircraft_db: Option<PathBuf>,
    /// Serve the live web dashboard (map of decoded aircraft/vessels
    /// + message stream) on this address (e.g. 0.0.0.0:8080)
    #[arg(long)]
    http: Option<String>,
    /// Publish messages as JSON to an MQTT broker
    /// (mqtt://[user:pass@]host[:port])
    #[arg(long)]
    mqtt: Option<String>,
    /// MQTT topic prefix; messages publish to <prefix>/<mode>
    #[arg(long, default_value = "xng")]
    mqtt_topic: String,
    /// Publish messages as [mode, json] over a ZMQ PUB socket (repeatable; one
    /// socket fans out to all). Each binds by default (e.g. tcp://0.0.0.0:5555
    /// or ipc:///tmp/xng.sock); prefix with connect: to connect to a collector
    #[arg(long)]
    zmq: Vec<String>,
    /// Rotate live figures (messages, aircraft, nearest, vessels, drones,
    /// latest) over a screen, e.g. a Divoom Timebox-Evo:
    /// "driver=timebox-evo,address=11:22:33:44:55:66",
    /// or port= or tcp=HOST:PORT instead of address=. A Divoom Pixoo 64 is
    /// "driver=pixoo-64,address=192.168.1.50".
    /// Also brightness=0-100, show=aircraft+latest, seconds=8, and
    /// logo=5: seconds the Airframes logo stays when it comes online. Repeatable;
    /// see `xng display` to list, find and try displays
    #[arg(long, value_name = "DISPLAY")]
    display: Vec<outputs::display::DisplayTarget>,
    /// Upload decoded radiosondes (and the station's receiver-pos) to
    /// SondeHub under this callsign
    #[arg(long, value_name = "CALLSIGN")]
    sondehub: Option<String>,
    /// Send radiosondes to APRS-IS as objects under this amateur callsign
    /// (e.g. KE7ABC-11; the passcode is computed)
    #[arg(long, value_name = "CALLSIGN")]
    aprs: Option<String>,
}

impl OutputOpts {
    /// The Airframes per-mode router for a single-session command, with the
    /// feed gateway uplink when `--airframes-transport quic` is given.
    fn airframes_router(&self, station_ident: &str, modes: &[xng_types::Mode]) -> anyhow::Result<outputs::airframes::AirframesRouter> {
        let mut r = outputs::airframes::cli_router(self.feed_airframes, station_ident, modes);
        if self.feed_airframes {
            outputs::airframes_quic::set_feed_drones(self.airframes_drones);
            r.quic = outputs::airframes_quic::QuicSettings::for_transport(
                self.airframes_transport.as_deref(),
                self.airframes_quic_endpoint.clone(),
                self.airframes_quic_ca.clone(),
                self.airframes_quic_insecure,
            )?;
            if r.quic.is_some() {
                // Modes without a per-port ingest go through the gateway once it lists them.
                let uuid = Some(outputs::station_uuid::resolve(
                    "base",
                    station_ident,
                    outputs::station_uuid::from_env().as_deref(),
                ));
                let ident = outputs::station_uuid::effective_ident("base", station_ident);
                let extra: Vec<_> = modes.iter().map(|&m| (None, m, ident.clone(), uuid.clone())).collect();
                outputs::airframes::add_gateway_routes(&mut r, &extra);
            }
        }
        Ok(r)
    }

    /// [`Self::build`] plus the Airframes router, for packet-capture commands,
    /// whose modes are fixed rather than tuned.
    fn build_for(&self, modes: &[xng_types::Mode]) -> anyhow::Result<(runtime::OutputConfig, String)> {
        let (mut outputs, station_ident) = self.build()?;
        outputs.airframes = Some(self.airframes_router(&station_ident, modes)?);
        Ok((outputs, station_ident))
    }

    /// `--sondehub` / `--aprs` as an `[outputs.sonde]` block.
    fn sonde_outputs(&self) -> anyhow::Result<outputs::sonde::SondeOutputs> {
        let o = outputs::sonde::SondeOutputs {
            sondehub: self.sondehub.as_ref().map(|c| outputs::sonde::SondeHubToml {
                enabled: true,
                callsign: Some(c.clone()),
                contact_email: None,
                share_position: true,
                upload_interval_s: None,
                station_interval_s: None,
                predictions: true,
                dev: false,
                url: None,
            }),
            aprs: self.aprs.as_ref().map(|c| outputs::sonde::AprsToml {
                enabled: true,
                callsign: Some(c.clone()),
                passcode: None,
                server: None,
                object_interval_s: None,
                beacon: true,
                beacon_interval_s: None,
                comment: String::new(),
            }),
            ..Default::default()
        };
        o.validate().map_err(|e| anyhow::anyhow!(e))?;
        Ok(o)
    }

    /// Turn the CLI output flags into an output config (default basemap) and
    /// the station identity they name.
    fn build(&self) -> anyhow::Result<(runtime::OutputConfig, String)> {
        if self.asf2_grpc.is_some()
            || self.asf2_quic.is_some()
            || self.asf2_quic_ca.is_some()
            || self.asf2_quic_insecure
        {
            eprintln!("{}", outputs::ASF2_REMOVED);
        }
        let udp = self.udp.clone();
        let hfdl = outputs::hfdl_output::parse_sinks(&self.hfdl_output).map_err(|e| anyhow::anyhow!("--hfdl-output: {e}"))?;
        // dumphfdl output on stdout must be the only thing there.
        let hfdl_stdout = hfdl.iter().any(|s| s.is_stdout());
        outputs::hfdl_output::HfdlSettings {
            mpdus: self.hfdl_mpdus,
            corrupted_pdus: self.hfdl_corrupted_pdus,
            raw_frames: self.hfdl_raw_frames,
            utc: self.hfdl_utc,
            milliseconds: self.hfdl_milliseconds,
            system_table: self.hfdl_system_table.clone(),
            system_table_save: self.hfdl_system_table_save.clone(),
        }
        .apply()
        .map_err(|e| anyhow::anyhow!(e))?;
        if let Some(target) = &self.statsd {
            let prefix = self
                .statsd_prefix
                .clone()
                .unwrap_or_else(|| outputs::statsd::default_prefix(self.station_id.as_deref()));
            outputs::statsd::start(target, prefix).map_err(|e| anyhow::anyhow!(e))?;
        }
        if self.feed_airframes {
            anyhow::ensure!(
                self.station_id.is_some(),
                "--feed-airframes requires --station-id (e.g. XX-KSEA-ACARS1)"
            );
            // Airframes feeding itself is wired per-session by the caller via
            // `outputs::airframes::cli_router` (the mode isn't known here).
        }
        if let Some(p) = &self.gs_file {
            outputs::console::load_gs_names(p)?;
        }
        if let Some(p) = &self.aircraft_db {
            let n = outputs::dbinfo::AircraftDb::load(p)?;
            tracing::info!("aircraft db: {n} entries");
        }
        if let Some(src) = &self.iridium_satmap {
            match satmap::init(src) {
                Ok(n) => {
                    tracing::info!("iridium satmap: {n} satellites ({src})");
                    // Receiver location from ring-alert Doppler needs the TLEs.
                    xng::doppler_locate::enable(0.0);
                }
                Err(e) => tracing::warn!("iridium satmap disabled: {e}"),
            }
        }
        let ident = self.station_id.clone().unwrap_or_else(|| "XNG-DEV".to_owned());
        Ok((
            runtime::OutputConfig {
                console: if hfdl_stdout {
                    ConsoleFormat::Off
                } else if self.json {
                    ConsoleFormat::Json
                } else {
                    ConsoleFormat::Pretty
                },
                jsonl: self.jsonl.clone(),
                udp,
                hfdl,
                metrics: self.metrics.clone(),
                sbs: self.sbs.clone(),
                beast: self.beast.clone(),
                uat_raw: self.uat_raw.clone(),
                uat_json: self.uat_json.clone(),
                mode_s_only: self.mode_s_only,
                nmea_tcp: self.nmea_tcp.clone(),
                nmea_udp: self.nmea_udp.clone(),
                nmea_tag_blocks: self.nmea_tag_blocks,
                gsmtap: self.gsmtap.clone(),
                iridium_satmap: self.iridium_satmap.clone(),
                http: self.http.clone(),
                beast_in: self.beast_in.clone(),
                map: Default::default(),
                mqtt: self.mqtt.clone(),
                mqtt_topic: self.mqtt_topic.clone(),
                zmq: self.zmq.clone(),
                display: self.display.clone(),
                // Set per-session by the caller once the mode is known.
                airframes: None,
                own_ship_mmsi: None,
                sonde: self.sonde_outputs()?,
                airband: Default::default(),
            },
            ident,
        ))
    }
}

#[derive(Subcommand)]
enum Command {
    /// List available SDR devices (native backends + SoapySDR)
    Devices {
        /// SoapySDR filter args, e.g. "driver=rtlsdr" (native devices
        /// are always listed)
        #[arg(default_value = "")]
        filter: String,
    },
    /// Screens that show live figures (`--display`): list what xng can drive, find paired ones, try one
    Display {
        #[command(subcommand)]
        cmd: commands::display::DisplayCommand,
    },
    /// Decode from a recorded IQ file (multi-channel, mode via --mode)
    Decode {
        /// Path to the IQ file
        file: PathBuf,
        /// Sample format (cf32, cs16, cs8, cu8, or audio for a receiver-audio WAV
        /// of an FM mode such as POCSAG, FLEX, EOT or APRS); guessed from the
        /// file if omitted (a mono WAV is audio)
        #[arg(short, long)]
        format: Option<String>,
        #[command(flatten)]
        tune: TuneOpts,
        #[command(flatten)]
        output: OutputOpts,
        #[command(flatten)]
        airband: xng::airband::cli::AirbandOpts,
    },
    /// Decode live from an SDR (multi-channel, mode via --mode)
    Listen {
        /// SDR device args, e.g. "driver=rtlsdr" (SoapySDR) or
        /// "driver=airspyhf,serial=..." (native backend when built with
        /// --features airspy/airspyhf/hackrf/sdrplay/rtlsdr; fobos is on by default; add backend=soapy to override).
        /// driver=bladerf, driver=plutosdr[,uri=...] and driver=uhd[,type=...]
        /// are native too when built with --features bladerf/pluto/usrp.
        /// SoapySDR devices also take antenna=NAME, ppm=N (frequency
        /// correction; native Airspy R2/Mini, HackRF, RTL-SDR and Fobos SDR too; on a Fobos SDR antenna=HF1 or HF2 takes an HF input), offset=FREQ (a frequency converter in front of the
        /// radio, any backend: offset=120M for a SpyVerter, 125M for a Ham
        /// It Up; negative, or downconverter=FREQ, for a downconverter),
        /// gain.NAME=dB (one gain stage) and set.KEY=VALUE (a driver setting).
        /// Airspy R2/Mini take linearity=N or sensitivity=N (0-21), or
        /// lna=N,mixer=N,vga=N, which win over --gain. A native LimeSDR
        /// (driver=lime, --features limesdr) takes antenna=LNAH|LNAL|LNAW,
        /// bandwidth=FREQ, ppm=N, channel=N and calibrate=0
        #[arg(long, default_value = "")]
        sdr: String,
        /// Tuner gain in dB (hardware AGC when omitted)
        #[arg(short, long)]
        gain: Option<f64>,
        #[command(flatten)]
        tune: TuneOpts,
        #[command(flatten)]
        output: OutputOpts,
        #[command(flatten)]
        airband: xng::airband::cli::AirbandOpts,
    },
    /// Run a whole station from a config file: several decode
    /// sessions (modes + SDRs) in one process with shared outputs
    Station {
        /// Path to the station TOML config
        config: PathBuf,
    },
    /// Show a running station's sessions and live decode status (queries
    /// its web dashboard endpoint)
    Status {
        /// Dashboard address of the running station (host:port)
        #[arg(long, default_value = "127.0.0.1:8080")]
        http: String,
    },
    /// Inspect a recorded IQ file: duration, power, spectral peaks
    IqInfo {
        /// Path to the IQ file
        file: PathBuf,
        /// Sample rate of the recording in Hz
        #[arg(short = 'r', long)]
        sample_rate: f64,
        /// Sample format (cf32, cs16, cs8, cu8); guessed from extension if omitted
        #[arg(short, long)]
        format: Option<String>,
        /// RF center frequency in Hz (for absolute peak frequencies)
        #[arg(short, long, default_value_t = 0)]
        center_freq: u64,
        /// FFT size for the power spectrum
        #[arg(long, default_value_t = 4096)]
        fft_size: usize,
    },
    /// Wrap an external decoder (second-class): normalize its JSON
    /// output onto the xng bus and outputs
    Extern {
        /// Input format: dumphfdl, dumpvdl2, acarsdec, odid (Open Drone ID
        /// frames as hex lines from an external Remote ID receiver), or mini
        /// (the serial output of an xng-mini board)
        #[arg(long)]
        format: String,
        #[command(flatten)]
        output: OutputOpts,
        /// External decoder command line (after --); stdin when omitted
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Decode drone Remote ID from Wi-Fi frames: a pcap/pcapng capture or a
    /// live monitor-mode interface (for an SDR use `listen --mode rid-wifi`)
    Wifi {
        /// Capture file to decode (pcap or pcapng, radiotap or bare
        /// 802.11); "-" reads a pcap stream from stdin, e.g. from
        /// `tcpdump -I -i en0 -w -`
        #[arg(long, conflicts_with = "iface")]
        pcap: Option<PathBuf>,
        /// Wi-Fi interface already in monitor mode (Linux), e.g. wlan1
        #[arg(long)]
        iface: Option<String>,
        /// Channels to hop across (default: 6 most of the time, plus 1, 11
        /// and the 5 GHz channels drones use)
        #[arg(long, value_delimiter = ',')]
        channels: Vec<u16>,
        /// Milliseconds to stay on each channel while hopping
        #[arg(long, default_value_t = 300)]
        dwell_ms: u64,
        /// Do not change channel; listen where the interface already is
        #[arg(long)]
        no_hop: bool,
        /// Report every beacon, including unchanged repeats (by default a
        /// repeat of the same content is reported at most once a second)
        #[arg(long)]
        all_frames: bool,
        /// Replay a capture file at its recorded pace instead of at once
        #[arg(long)]
        realtime: bool,
        #[command(flatten)]
        output: OutputOpts,
    },
    /// Decode Bluetooth LE advertising from a hardware sniffer's packet
    /// capture instead of an SDR: extended advertising and long range
    /// (including drone Remote ID) as `ble5`, Bluetooth 4 advertising as
    /// `ble`. Reads pcap or pcapng from the nRF Sniffer, Sniffle or
    /// Wireshark (link types 251, 256, 272)
    BleSniff {
        /// Capture to read: a file, a FIFO a sniffer is writing, or "-"
        /// for stdin (the default when no sniffer command is given)
        #[arg(long)]
        pcap: Option<PathBuf>,
        /// Report only Bluetooth 5 traffic (extended advertising, LE
        /// Coded); leave out Bluetooth 4 advertising
        #[arg(long)]
        bt5_only: bool,
        #[command(flatten)]
        output: OutputOpts,
        /// Sniffer command that writes pcap to its stdout (after --), e.g.
        /// `-- tshark -i COM5-4.4 -w -`
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Soak-test one mode: monitor all channels that fit the SDR bandwidth
    /// for a sustained period, then report per-channel statistics and
    /// reception advice
    Survey {
        /// SDR device args (as for listen)
        #[arg(long, default_value = "")]
        sdr: String,
        /// Tuner gain in dB (hardware AGC when omitted; see --tune-gain)
        #[arg(short, long)]
        gain: Option<f64>,
        /// Mode to survey: acars, vdl2, hfdl, aero, std-c, ais, adsb, iridium,
        /// uat, sarsat, dsc, navtex, sonde, ads-l, atcs, itc, ft8, ft4, wspr, aprs, pocsag, eot,
        /// flex, vdes, time, meshtastic, meshcore, fanet, ble, bt-classic
        #[arg(short, long, default_value = "acars")]
        mode: String,
        /// Capture sample rate in Hz (the mode's plan default when omitted)
        #[arg(short = 'r', long)]
        sample_rate: Option<f64>,
        /// Survey only these channels (MHz/k/M suffixes accepted);
        /// the full built-in plan when omitted
        #[arg(long, value_delimiter = ',')]
        channels: Vec<String>,
        /// Total survey duration in seconds
        #[arg(long, default_value_t = 900)]
        duration: u64,
        /// Print an interim statistics table every N seconds
        #[arg(long, default_value_t = 300)]
        interim: u64,
        /// Run a scan pre-pass and keep active channels (plus the mode's
        /// core worldwide channels, which short scans routinely undersell)
        #[arg(long)]
        scan: bool,
        /// Dwell per capture window during the scan pre-pass, seconds
        #[arg(long, default_value_t = 90)]
        scan_dwell: u64,
        /// Sweep gain settings empirically first and use the best
        #[arg(long)]
        tune_gain: bool,
        /// Dwell per gain step during --tune-gain, seconds
        #[arg(long, default_value_t = 20)]
        tune_dwell: u64,
        /// Dwell per visit when rotating between capture windows, seconds
        #[arg(long, default_value_t = 60)]
        rotate_dwell: u64,
        /// Print decoded messages live during the survey
        #[arg(long)]
        show_messages: bool,
        /// Also write decoded messages to this JSONL file
        #[arg(long)]
        jsonl: Option<PathBuf>,
        /// Write the full survey report as JSON
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Auto-scan known frequency plans and propose a configuration
    Scan {
        /// SoapySDR device args
        #[arg(long, default_value = "")]
        sdr: String,
        /// Tuner gain in dB (hardware AGC when omitted)
        #[arg(short, long)]
        gain: Option<f64>,
        /// Modes to scan, comma separated (default: acars,vdl2,ais)
        #[arg(long, value_delimiter = ',', default_values_t = ["acars".to_string(), "vdl2".to_string(), "ais".to_string()])]
        modes: Vec<String>,
        /// Seconds to dwell on each capture group
        #[arg(long, default_value_t = 20)]
        dwell: u64,
        /// Write the full scan report as JSON
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Interactive TUI: live decode with message browser, spectrum, stats
    Tui {
        /// SoapySDR device args (live mode)
        #[arg(long, default_value = "")]
        sdr: String,
        /// Tuner gain in dB (hardware AGC when omitted)
        #[arg(short, long)]
        gain: Option<f64>,
        /// Replay a recorded IQ file instead of live SDR input
        #[arg(long)]
        file: Option<PathBuf>,
        /// Sample format for --file (guessed from extension if omitted)
        #[arg(short, long)]
        format: Option<String>,
        #[command(flatten)]
        tune: TuneOpts,
    },
    /// Removed: the asf-2.0 reference ingest server is gone. Kept so the
    /// old command explains itself instead of failing as unknown.
    #[command(hide = true)]
    Ingest {
        #[arg(long)]
        grpc: Option<String>,
        #[arg(long)]
        quic: Option<String>,
        #[arg(long)]
        quic_cert_out: Option<PathBuf>,
    },
    /// Airframes ATC network: sign this feeder in or out (`xng atc login`), match frequencies to the ATC catalog (`xng atc match`), pick channels near you (`xng atc nearby`)
    Atc {
        #[command(subcommand)]
        cmd: commands::atc::AtcCommand,
    },
    /// Airframes feed gateway: see what it takes (`xng airframes ingests`)
    Airframes {
        #[command(subcommand)]
        cmd: commands::airframes::AirframesCommand,
    },
    /// Run the built-in pipeline self-test (bus + outputs + DSP sanity)
    Selftest {
        /// Also write messages to this JSONL file
        #[arg(long)]
        jsonl: Option<PathBuf>,
        /// Print messages as raw JSON instead of pretty one-liners
        #[arg(long)]
        json: bool,
    },
}

fn init_logging(verbose: u8) {
    let level = match verbose {
        0 => "info",
        1 => "debug",
        _ => "trace",
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(level));
    // Colour only for a terminal: a program that launches xng and reads its
    // stderr (HFDL Observer) gets plain lines to log and match on.
    let ansi = std::io::IsTerminal::is_terminal(&std::io::stderr()) && std::env::var_os("NO_COLOR").is_none();
    tracing_subscriber::fmt().with_env_filter(filter).with_ansi(ansi).with_writer(std::io::stderr).log_internal_errors(false).init();
}

/// Parse the command line, set up logging and the decode pool, and run the
/// chosen subcommand.
fn main() -> anyhow::Result<()> {
    outputs::display::relay_if_asked();
    let cli = Cli::parse();
    init_logging(cli.verbose);
    tracing::info!("xng v{}", env!("CARGO_PKG_VERSION"));

    // Size the decode worker pool (parallel channelization / burst demod).
    // Left unset, rayon lazily uses all logical cores ("auto"); an explicit
    // --decode-threads pins the count. build_global is one-shot, so only
    // call it when overriding.
    if let Some(n) = cli.decode_threads {
        if runtime::set_decode_threads(n) {
            tracing::info!("decode worker threads: {}", n.max(1));
        }
    } else {
        let auto = std::thread::available_parallelism().map(|p| p.get()).unwrap_or(1);
        tracing::info!("decode worker threads: auto ({auto} cores)");
    }

    match cli.command {
        Command::Devices { filter } => commands::devices::run(&filter),
        Command::Display { cmd } => commands::display::run(cmd),
        Command::Decode { file, format, tune, output, airband } => {
            // Remote ID over Bluetooth reads a packet capture. (An IQ
            // recording of a Bluetooth channel, named by --format or its
            // extension, takes the normal path below.)
            if tune.mode.parse() == Ok(xng_types::Mode::RidBt) && format.is_none() && IqFormat::from_extension(&file).is_none() {
                let (outputs, station_ident) = output.build_for(&[xng_types::Mode::RidBt])?;
                return commands::rid_bt::run(&file, station_ident, outputs);
            }
            // "-" reads IQ from stdin (ECO-15): KiwiSDR/GNU Radio/rx_sdr pipes.
            let is_stdin = file.as_os_str() == "-";
            // A mono WAV (or --format audio) is receiver audio, not IQ: it is
            // FM-modulated back into IQ for the narrowband FM modes.
            let audio = !is_stdin
                && match format.as_deref() {
                    Some(f) => f.eq_ignore_ascii_case("audio"),
                    None => xng_sdr::audio::is_audio_wav(&file),
                };
            // FT8, FT4 and WSPR recordings are single-sideband receiver
            // audio: passed through as it is, at its own rate unless told
            // otherwise, with the dial frequency as centre and channel.
            let sideband = audio && matches!(tune.mode.parse(), Ok(xng_types::Mode::Ft8 | xng_types::Mode::Ft4 | xng_types::Mode::Wspr));
            let mut tune = tune;
            if sideband {
                if tune.sample_rate.is_none() {
                    tune.sample_rate = xng_sdr::audio::wav_info(&file).map(|w| w.rate);
                }
                if tune.center_freq.is_none() {
                    tune.center_freq = tune.channels.first().cloned();
                }
                anyhow::ensure!(
                    tune.center_freq.is_some(),
                    "give the dial frequency the audio was recorded on, e.g. -c 14.074"
                );
                if tune.channels.is_empty() {
                    tune.channels = tune.center_freq.iter().cloned().collect();
                }
            }
            if !is_stdin && matches!(tune.mode.parse(), Ok(xng_types::Mode::Ft8 | xng_types::Mode::Ft4 | xng_types::Mode::Wspr)) {
                // Periods are counted in the recording's own time: from the
                // start time in a WSJT-X style file name when there is one.
                let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                xng_mode_ft8::slots::set_replay(xng_mode_ft8::slots::time_from_file_name(stem));
            }
            let fmt = match format.as_deref() {
                _ if audio => IqFormat::Cf32,
                Some(f) => f.parse().map_err(|e: String| anyhow::anyhow!(e))?,
                None if is_stdin => anyhow::bail!(
                    "reading IQ from stdin (-) requires an explicit --format (cf32|cs16|cs8|cu8)"
                ),
                None => IqFormat::from_extension(&file).ok_or_else(|| {
                    anyhow::anyhow!("cannot guess IQ format; pass --format (cf32|cs16|cs8|cu8)")
                })?,
            };
            // A recording's rate and center are fixed: decode must be told them.
            let (tune, airband) = auto_channels(&tune, &airband, true)?;
            let (mode, rate, center_hz, channels_hz) = parse_tune(&tune.tune())?;
            let (mut outputs, station_ident) = output.build()?;
            outputs.airframes = Some(output.airframes_router(&station_ident, &[mode])?);
            outputs.airband = airband.outputs()?;
            let airband_session = airband.session()?;
            let source: Box<dyn xng_sdr::IqSource> = if sideband {
                Box::new(xng_sdr::AudioWavSource::open_sideband(&file, rate, center_hz)?)
            } else if audio {
                Box::new(xng_sdr::AudioWavSource::open(&file, rate, center_hz)?)
            } else if is_stdin {
                Box::new(FileIqSource::open_stdin(fmt, rate, center_hz))
            } else {
                Box::new(FileIqSource::open(&file, fmt, rate, center_hz)?)
            };
            runtime::run_session(
                source,
                runtime::SessionConfig {
                    mode,
                    center_hz,
                    channels_hz,
                    station_ident,
                    sdr: Some(xng_types::SdrInfo {
                        id: "file".into(),
                        driver: "file".into(),
                        serial: None,
                    }),
                    outputs,
                    receiver_pos: parse_receiver_pos(&tune.receiver_pos)?,
                    label_filter: runtime::LabelFilter {
                        include: tune.filter_labels.clone(),
                        exclude: tune.exclude_labels.clone(),
                    },
                    ais_filter: Default::default(),
                    demod_effort: tune.demod_effort.unwrap_or(runtime::DemodEffort::Max),
                    max_ppm: tune.max_ppm,
                    sonde: tune.sonde(),
                    fpv: tune.fpv(),
                    airband: airband_session,
                },
            )
        }
        Command::Listen { sdr, gain, tune, output, airband } => {
            listen(&sdr, gain, &tune, &output, &airband)
        }
        Command::Station { config } => run_station_cmd(&config),
        Command::Status { http } => run_status_cmd(&http),
        Command::IqInfo { file, sample_rate, format, center_freq, fft_size } => {
            commands::iq_info::run(&file, sample_rate, format.as_deref(), center_freq, fft_size)
        }
        Command::Extern { format, output, command } => {
            let fmt: commands::extern_cmd::ExternFormat =
                format.parse().map_err(|e: String| anyhow::anyhow!(e))?;
            let (mut outputs, station_ident) = output.build()?;
            let mut modes = vec![
                xng_types::Mode::AcarsPoa,
                xng_types::Mode::Vdl2,
                xng_types::Mode::Hfdl,
                xng_types::Mode::Ais,
            ];
            if fmt == commands::extern_cmd::ExternFormat::Mini {
                modes.push(xng_types::Mode::Fanet);
            }
            let mut router = output.airframes_router(&station_ident, &modes)?;
            // Two extern runs (different decoders) under one station id
            // must not share a gateway session.
            if let Some(q) = &mut router.quic {
                q.instance_tag = format!("extern-{format}");
            }
            outputs.airframes = Some(router);
            commands::extern_cmd::run(fmt, &command, station_ident, outputs)
        }
        Command::Wifi { pcap, iface, channels, dwell_ms, no_hop, all_frames, realtime, output } => {
            let (outputs, station_ident) = output.build_for(&[xng_types::Mode::RidWifi, xng_types::Mode::DjiDroneid])?;
            commands::wifi::run(
                commands::wifi::WifiOpts {
                    pcap,
                    iface,
                    channels,
                    dwell: std::time::Duration::from_millis(dwell_ms.max(20)),
                    no_hop,
                    all_frames,
                    realtime,
                },
                station_ident,
                outputs,
            )
        }
        Command::BleSniff { pcap, bt5_only, output, command } => {
            let (outputs, station_ident) = output.build()?;
            commands::ble_sniff::run(
                commands::ble_sniff::BleSniffOpts { pcap, command, bt5_only },
                station_ident,
                outputs,
            )
        }
        Command::Survey {
            sdr,
            gain,
            mode,
            sample_rate,
            channels,
            duration,
            interim,
            scan,
            scan_dwell,
            tune_gain,
            tune_dwell,
            rotate_dwell,
            show_messages,
            jsonl,
            out,
        } => {
            let mode: xng_types::Mode = mode.parse().map_err(|e: String| anyhow::anyhow!(e))?;
            let channels = tuning::parse_channels(&channels)?;
            commands::survey::run(commands::survey::SurveyOpts {
                sdr,
                gain,
                mode,
                sample_rate,
                channels,
                duration_secs: duration,
                interim_secs: interim,
                scan_first: scan,
                scan_dwell_secs: scan_dwell,
                tune_gain,
                tune_dwell_secs: tune_dwell,
                rotate_dwell_secs: rotate_dwell,
                show_messages,
                jsonl,
                out_json: out,
            })
        }
        Command::Scan { sdr, gain, modes, dwell, out } => {
            let modes: Vec<xng_types::Mode> = modes
                .iter()
                .map(|m| m.parse().map_err(|e: String| anyhow::anyhow!(e)))
                .collect::<anyhow::Result<_>>()?;
            commands::scan::run(&sdr, gain, &modes, dwell, out.as_deref())
        }
        Command::Tui { sdr, gain, file, format, tune } => {
            let (mode, rate, center_hz, channels_hz) = resolve_tune_auto(&tune.tune(), &sdr)?;
            let source: Box<dyn xng_sdr::IqSource> = match file {
                Some(path) => {
                    let fmt = match format.as_deref() {
                        Some(f) => f.parse().map_err(|e: String| anyhow::anyhow!(e))?,
                        None => IqFormat::from_extension(&path).ok_or_else(|| {
                            anyhow::anyhow!("cannot guess IQ format; pass --format")
                        })?,
                    };
                    // A recording's rate can't be derived from a plan.
                    let rate = tune.sample_rate.ok_or_else(|| {
                        anyhow::anyhow!("--file needs an explicit -r/--sample-rate")
                    })?;
                    Box::new(FileIqSource::open(&path, fmt, rate, center_hz)?)
                }
                None => open_sdr_for(&sdr, rate, center_hz, gain, Some(mode))?.0,
            };
            tui::run(
                source,
                runtime::SessionConfig {
                    mode,
                    center_hz,
                    channels_hz,
                    station_ident: "XNG-TUI".into(),
                    sdr: None,
                    receiver_pos: parse_receiver_pos(&tune.receiver_pos)?,
                    label_filter: runtime::LabelFilter {
                        include: tune.filter_labels.clone(),
                        exclude: tune.exclude_labels.clone(),
                    },
                    ais_filter: Default::default(),
                    demod_effort: tune.demod_effort.unwrap_or(runtime::DemodEffort::Live),
                    max_ppm: tune.max_ppm,
                    sonde: tune.sonde(),
                    fpv: tune.fpv(),
                    airband: Default::default(),
                    outputs: runtime::OutputConfig {
                        console: ConsoleFormat::Pretty,
                        jsonl: None,
                        udp: vec![],
                        hfdl: vec![],
                        metrics: None,
                        sbs: None,
                        beast: None,
                        uat_raw: None,
                        uat_json: None,
                        mode_s_only: false,
                        nmea_tcp: None,
                        nmea_udp: Vec::new(),
                        nmea_tag_blocks: false,
                        gsmtap: None,
                        iridium_satmap: None,
                        http: None,
                        beast_in: None,
                        map: Default::default(),
                        mqtt: None,
                        mqtt_topic: "xng".into(),
                        zmq: Vec::new(),
                        display: Vec::new(),
                        airframes: None,
                        own_ship_mmsi: None,
                        sonde: Default::default(),
                        airband: Default::default(),
                    },
                },
            )
        }
        Command::Ingest { .. } => anyhow::bail!(
            "`xng ingest` was removed with asf-2.0. To collect several stations in one place, \
             point their --mqtt, --zmq or --udp output at it, or feed Airframes with --feed-airframes."
        ),
        Command::Atc { cmd } => commands::atc::run(cmd),
        Command::Airframes { cmd } => commands::airframes::run(cmd),
        Command::Selftest { jsonl, json } => commands::selftest::run(jsonl.as_deref(), json),
    }
}

/// `xng station`: load a station TOML and run every session it names.
fn run_station_cmd(config: &std::path::Path) -> anyhow::Result<()> {
    let st = commands::station::load(config)?;
    let console = if st.outputs.json { ConsoleFormat::Json } else { ConsoleFormat::Pretty };
    runtime::run_station(commands::station::build(&st, console)?)
}

/// `xng status`: query a running station's dashboard JSON and print a
/// per-session table with live decode status.
fn run_status_cmd(http: &str) -> anyhow::Result<()> {
    let body = http_get(http, "/api/state").map_err(|e| {
        anyhow::anyhow!(
            "could not reach a station at http://{http}/ ({e}). Is one running with `http = \"{http}\"` in its config (or --http {http})?"
        )
    })?;
    let s: serde_json::Value = serde_json::from_str(&body)?;

    let now = s["now"].as_u64().unwrap_or(0);
    let started = s["started"].as_u64().unwrap_or(now);
    let station = s["station"].as_str().unwrap_or("xng station");
    let totals = &s["totals"];
    let last_seen = &s["last_seen"];

    let up = now.saturating_sub(started);
    let (h, m, sec) = (up / 3600, (up % 3600) / 60, up % 60);
    let uptime = if h > 0 { format!("{h}h{m:02}m") } else if m > 0 { format!("{m}m{sec:02}s") } else { format!("{sec}s") };
    println!("\n  {station}   up {uptime}   {} aircraft · {} vessels",
        s["aircraft"].as_array().map_or(0, |a| a.len()),
        s["vessels"].as_array().map_or(0, |a| a.len()));

    // Build rows from the session list.
    let empty = vec![];
    let sessions = s["sessions"].as_array().unwrap_or(&empty);
    let mut rows: Vec<[String; 5]> = Vec::new();
    for sess in sessions {
        let sdr = sess["sdr"].as_str().unwrap_or("?");
        let serial = sess["serial"].as_str().unwrap_or("—");
        let mode = sess["mode"].as_str().unwrap_or("?");
        let chans = sess["channels"].as_array().map_or(0, |c| c.len());
        let center = sess["center_mhz"].as_f64().unwrap_or(0.0);
        let driver = sdr.split(',').next().unwrap_or(sdr)
            .strip_prefix("driver=").unwrap_or(sdr);
        let count = totals[mode].as_u64().unwrap_or(0);
        let seen = last_seen[mode].as_u64();
        let status = match (count, seen) {
            (0, _) => "awaiting traffic".to_string(),
            (n, Some(t)) => {
                let ago = now.saturating_sub(t);
                let when = if ago < 5 { "now".to_string() }
                    else if ago < 90 { format!("{ago}s ago") }
                    else { format!("{}m ago", ago / 60) };
                let live = if ago < 60 { "decoding" } else { "idle" };
                format!("{live} · {n} msgs · last {when}")
            }
            (n, None) => format!("{n} msgs"),
        };
        rows.push([
            driver.to_string(),
            serial.to_string(),
            mode.to_uppercase(),
            format!("{chans} ch @ {center:.3} MHz"),
            status,
        ]);
    }
    if rows.is_empty() {
        println!("\n  (station reports no sessions)\n");
        return Ok(());
    }
    print_table(&["SDR", "Serial", "Mode", "Tuning", "Status"], &rows);
    println!();
    Ok(())
}

/// Minimal blocking HTTP/1.0 GET for the local dashboard (small JSON;
/// avoids pulling in an HTTP client crate).
fn http_get(addr: &str, path: &str) -> std::io::Result<String> {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    // One write_all, not write!: the latter issues a syscall per format
    // fragment, and the server reads the request only once — a split
    // request leaves it parsing no path and serving the HTML page.
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes())?;
    stream.flush()?;
    // Accumulate until EOF. A minimal server may RST rather than send a
    // clean FIN; tolerate a reset once we already have the response.
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset && !raw.is_empty() => break,
            Err(e) => return Err(e),
        }
    }
    let raw = String::from_utf8_lossy(&raw);
    let body = raw
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "no HTTP body"))?;
    Ok(body.to_string())
}

/// Render a box-drawing table sized to its content.
fn print_table(headers: &[&str], rows: &[[String; 5]]) {
    let mut w: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for r in rows {
        for (i, cell) in r.iter().enumerate() {
            w[i] = w[i].max(cell.chars().count());
        }
    }
    let line = |l: &str, mid: &str, r: &str| {
        let segs: Vec<String> = w.iter().map(|&n| "─".repeat(n + 2)).collect();
        format!("{l}{}{r}", segs.join(mid))
    };
    let fmt_row = |cells: &[String]| {
        let parts: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(i, c)| format!(" {c:<width$} ", width = w[i]))
            .collect();
        format!("│{}│", parts.join("│"))
    };
    println!("  {}", line("┌", "┬", "┐"));
    let hdr: Vec<String> = headers.iter().map(|h| h.to_string()).collect();
    println!("  {}", fmt_row(&hdr));
    println!("  {}", line("├", "┼", "┤"));
    for r in rows {
        println!("  {}", fmt_row(r));
    }
    println!("  {}", line("└", "┴", "┘"));
}

/// `--channels auto` (airband): pick the channels, and the center unless
/// -c sets it, from the ATC catalog around --receiver-pos, labeled and
/// linked to their catalog entries. Anything else passes through. With
/// `fixed_capture` (a recording) -r and -c must be given and are kept.
fn auto_channels(
    tune: &TuneOpts,
    airband: &xng::airband::cli::AirbandOpts,
    fixed_capture: bool,
) -> anyhow::Result<(TuneOpts, xng::airband::cli::AirbandOpts)> {
    let (mut tune, mut airband) = (tune.clone(), airband.clone());
    if !(tune.channels.len() == 1 && tune.channels[0].trim().eq_ignore_ascii_case("auto")) {
        return Ok((tune, airband));
    }
    anyhow::ensure!(tune.mode == "airband", "--channels auto picks ATC channels: use it with --mode airband");
    let (lat, lon) = parse_receiver_pos(&tune.receiver_pos)?
        .ok_or_else(|| anyhow::anyhow!("--channels auto needs --receiver-pos LAT,LON to find channels near you"))?;
    anyhow::ensure!(
        !fixed_capture || (tune.sample_rate.is_some() && tune.center_freq.is_some()),
        "decode --channels auto needs the recording's -r and -c"
    );
    let rate = *tune.sample_rate.get_or_insert(2_400_000.0);
    let center = tune.center_freq.as_deref().map(xng::freq::parse_hz).transpose()?;
    let q = airband.nearby_query(lat, lon, rate, center);
    eprintln!("xng: finding ATC channels within {} nm of {lat:.3},{lon:.3} ({})", q.radius_nm, q.api);
    let plan = xng::airband::atc_nearby::resolve(&q)?;
    eprintln!("xng: tuning {:.3} MHz for {} channels:", plan.center_hz as f64 / 1e6, plan.channels.len());
    for p in &plan.channels {
        eprintln!("  {}", xng::airband::atc_nearby::describe(p));
    }
    tune.center_freq = Some(format!("{}", plan.center_hz));
    tune.channels = plan.channels.iter().map(|p| p.freq_hz.to_string()).collect();
    airband.add_picks(&plan.channels)?;
    Ok((tune, airband))
}

fn listen(
    sdr: &str,
    gain: Option<f64>,
    tune: &TuneOpts,
    output: &OutputOpts,
    airband: &xng::airband::cli::AirbandOpts,
) -> anyhow::Result<()> {
    let (tune, airband) = auto_channels(tune, airband, false)?;
    let (tune, airband) = (&tune, &airband);
    let (mode, rate, center_hz, channels_hz) = parse_tune(&tune.tune())?;
    let (mut outputs, station_ident) = output.build()?;
    outputs.airframes = Some(output.airframes_router(&station_ident, &[mode])?);
    outputs.airband = airband.outputs()?;
    let airband_session = airband.session()?;
    let serial = sdr_args::SdrArgs::parse(sdr).serial;
    let (source, driver) = open_sdr_for(sdr, rate, center_hz, gain, Some(mode))?;
    let (source, radio) = xng::radio_stats::tap(source, sdr, driver);
    let source = xng::radio_stats::meter(source, &radio, mode.as_str());
    runtime::run_session(
        source,
        runtime::SessionConfig {
            mode,
            center_hz,
            channels_hz,
            station_ident,
            sdr: Some(xng_types::SdrInfo {
                id: sdr.to_owned(),
                driver: driver.into(),
                serial,
            }),
            outputs,
            receiver_pos: parse_receiver_pos(&tune.receiver_pos)?,
                    label_filter: runtime::LabelFilter {
                        include: tune.filter_labels.clone(),
                        exclude: tune.exclude_labels.clone(),
                    },
                    ais_filter: Default::default(),
                    demod_effort: tune.demod_effort.unwrap_or(runtime::DemodEffort::Live),
                    max_ppm: tune.max_ppm,
                    sonde: tune.sonde(),
                    fpv: tune.fpv(),
                    airband: airband_session,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_capture_commands_feed_drones_to_airframes_on_opt_in() {
        use xng_types::Mode;
        // An explicit station UUID is used as it is; the router saves none in
        // the developer's own config (this test binary links the library
        // built without cfg(test), so its temp-file guard does not apply).
        std::env::set_var(outputs::station_uuid::ENV, "0f8fad5b-d9cb-469f-a165-70867728950e");
        let fed = |extra: &[&str], mode: Mode| {
            let args = ["xng", "wifi", "--pcap", "-", "--feed-airframes", "--station-id", "XX-TEST"];
            let cli = Cli::try_parse_from(args.iter().chain(extra)).unwrap();
            let Command::Wifi { output, .. } = cli.command else { panic!("not wifi") };
            let (outputs, _) = output.build_for(&[mode]).unwrap();
            outputs.airframes.is_some_and(|r| !r.resolve_all(mode, None).is_empty())
        };
        for mode in [Mode::RidWifi, Mode::DjiDroneid, Mode::RidBt] {
            assert!(fed(&["--airframes-drones"], mode), "{mode:?} not fed");
            assert!(!fed(&[], mode), "{mode:?} fed without --airframes-drones");
        }
    }

    #[test]
    fn beast_in_flag_needs_a_host_and_a_port() {
        let parse = |a: &str| Cli::try_parse_from(["xng", "extern", "--format", "acarsdec", "--beast-in", a]);
        assert!(parse("pi.local:30005").is_ok());
        assert!(parse("pi.local").is_err());
    }
}
