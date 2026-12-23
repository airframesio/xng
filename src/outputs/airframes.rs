//! Per-mode Airframes feeding.
//!
//! Routes each decoded message to the Airframes ingest for *its* mode, in
//! that ingest's native wire format, under a per-mode / per-session station
//! id. Each feed goes through the feed gateway uplink
//! (`outputs::airframes_quic`) when it is connected, and to its per-port
//! ingest otherwise.
//!
//! Airframes ingests (aggregation-server, `feed.airframes.io`):
//! - ACARS   UDP  `:5550`  acarsdec flat JSON
//! - VDL2    UDP  `:5552`  dumpvdl2 `decoded:json` (also TCP `:5553`)
//! - HFDL    TCP  `:5556`  dumphfdl `decoded:json`, one object per line
//! - AIS     HTTP `:5599`  AIS-catcher `jsonaiscatcher` batches
//! - Aero-L  UDP  `:5571`  JAERO JDUMP JSON
//! - Aero-C  UDP  `:5561`  JAERO JDUMP JSON
//! - Iridium TCP  `:5590`  iridium-toolkit ACARS JSON, one object per line
//! - Iridium channel telemetry: gateway only, on a separate xng stream
//! - Sonde   UDP  `:5573`  radiosonde_auto_rx payload summary JSON (the sonde
//!   intake next to the aggregator, ms-importer-sondehub)
//!
//! STD-C / SARSAT / DSC / … have no per-port ingest: those modes reach
//! Airframes through the gateway only, once it lists them. ADS-B and UAT
//! are never fed.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{broadcast, mpsc};
use xng_types::{Message, Mode};
use crate::outputs::airframes_quic::Sent;

/// Public Airframes ingest host.
pub const AIRFRAMES_HOST: &str = "feed.airframes.io";

/// Transport for an Airframes ingest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proto {
    Udp,
    /// Newline-delimited JSON over one long-lived TCP connection.
    Tcp,
    /// HTTP POST of batched JSON (the AIS intake).
    Http,
    /// Only through the feed gateway (`transport = "quic"`): a mode with no
    /// per-port ingest, sent while the gateway lists it and dropped
    /// otherwise.
    Gateway,
}

impl std::str::FromStr for Proto {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "udp" => Ok(Proto::Udp),
            "tcp" => Ok(Proto::Tcp),
            "http" => Ok(Proto::Http),
            "gateway" => Ok(Proto::Gateway),
            other => Err(format!("unknown transport `{other}` (use udp, tcp or http)")),
        }
    }
}

impl Proto {
    pub fn as_str(self) -> &'static str {
        match self {
            Proto::Udp => "udp",
            Proto::Tcp => "tcp",
            Proto::Http => "http",
            Proto::Gateway => "gateway",
        }
    }
}

/// A resolved Airframes ingest endpoint plus the station id to stamp.
#[derive(Clone, Debug)]
pub struct AirframesTarget {
    pub host: String,
    pub port: u16,
    pub proto: Proto,
    pub station_id: String,
    /// Sent as `station_uuid` so the station keeps its feed when renamed.
    pub station_uuid: Option<String>,
}

impl AirframesTarget {
    pub fn endpoint(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// One routing rule: messages of `mode` from `sdr_id` (None = any SDR) feed
/// to `target`.
#[derive(Clone, Debug)]
pub struct Route {
    pub sdr_id: Option<String>,
    pub mode: Mode,
    pub target: AirframesTarget,
}

/// The per-session Airframes feed routing table for a process.
#[derive(Clone, Debug, Default)]
pub struct AirframesRouter {
    pub routes: Vec<Route>,
    /// Send every feed as its own stream on one connection to the Airframes
    /// feed gateway, falling back to the per-port ingests while it is down
    /// (`transport = "quic"`). See [`crate::outputs::airframes_quic`].
    pub quic: Option<crate::outputs::airframes_quic::QuicSettings>,
    /// The stations fed, registered with the signed-in account
    /// ([`crate::outputs::station_link`]).
    pub links: Vec<crate::outputs::station_link::StationLink>,
}

impl AirframesRouter {
    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }

    /// Resolve the feed targets for a message: every exact `(sdr_id, mode)`
    /// route (per-session routes from a station config) when there are any,
    /// otherwise every wildcard (`sdr_id = None`) route for the mode
    /// (single-session CLI routes). A mode with several `targets` has one
    /// route per target, and each target gets its own copy of the message.
    pub fn resolve_all(&self, mode: Mode, sdr_id: Option<&str>) -> Vec<&AirframesTarget> {
        let matching = |want: Option<&str>| -> Vec<&AirframesTarget> {
            self.routes
                .iter()
                .filter(|r| r.mode == mode && r.sdr_id.as_deref() == want)
                .map(|r| &r.target)
                .collect()
        };
        if let Some(id) = sdr_id {
            let exact = matching(Some(id));
            if !exact.is_empty() {
                return exact;
            }
        }
        matching(None)
    }

    /// The first feed target for a message (see [`Self::resolve_all`]).
    pub fn resolve(&self, mode: Mode, sdr_id: Option<&str>) -> Option<&AirframesTarget> {
        self.resolve_all(mode, sdr_id).into_iter().next()
    }

    /// A station is named or numbered differently on Airframes now: feed it
    /// as such from here on.
    pub fn apply(&mut self, renamed: &[crate::outputs::station_link::Renamed]) {
        for r in renamed {
            for route in &mut self.routes {
                let t = &mut route.target;
                if t.station_id == r.from.0 && t.station_uuid.as_deref() == Some(r.from.1.as_str()) {
                    t.station_id = r.to.0.clone();
                    t.station_uuid = Some(r.to.1.clone());
                }
            }
            for l in &mut self.links {
                if l.ident == r.from.0 && l.uuid == r.from.1 {
                    l.ident = r.to.0.clone();
                    l.uuid = r.to.1.clone();
                }
            }
        }
    }
}

/// The default public Airframes ingest for a mode, or `None` if that mode has
/// no per-port ingest (gateway only, see `airframes_quic::gateway_eligible`).
pub fn default_endpoint(mode: Mode) -> Option<(&'static str, u16, Proto)> {
    match mode {
        Mode::AcarsPoa => Some((AIRFRAMES_HOST, 5550, Proto::Udp)),
        Mode::Vdl2 => Some((AIRFRAMES_HOST, 5552, Proto::Udp)),
        Mode::Hfdl => Some((AIRFRAMES_HOST, 5556, Proto::Tcp)),
        Mode::Ais => Some((AIRFRAMES_HOST, 5599, Proto::Http)),
        Mode::AeroL => Some((AIRFRAMES_HOST, 5571, Proto::Udp)),
        Mode::AeroC => Some((AIRFRAMES_HOST, 5561, Proto::Udp)),
        Mode::Iridium => Some((AIRFRAMES_HOST, 5590, Proto::Tcp)),
        Mode::Sonde => Some((AIRFRAMES_HOST, 5573, Proto::Udp)),
        _ => None,
    }
}

/// Whether xng can currently serialize this mode into its Airframes native
/// format. Modes without one go to the gateway in xng's own JSON, or nowhere.
pub fn has_serializer(mode: Mode) -> bool {
    default_endpoint(mode).is_some()
}

/// The station-id suffix Airframes expects per mode (for `auto-suffix`).
pub fn mode_suffix(mode: Mode) -> Option<&'static str> {
    match mode {
        Mode::AcarsPoa => Some("ACARS"),
        Mode::Vdl2 => Some("VDL2"),
        Mode::Hfdl => Some("HFDL"),
        Mode::Ais => Some("AIS"),
        Mode::AeroL | Mode::AeroC => Some("IMSL"),
        Mode::Iridium => Some("IRDM"),
        Mode::StdC => Some("STDC"),
        Mode::Adsb => Some("ADSB"),
        Mode::Uat => Some("UAT"),
        Mode::Sarsat => Some("SARSAT"),
        Mode::Dsc => Some("DSC"),
        Mode::Navtex => Some("NAVTEX"),
        Mode::Sonde => Some("SONDE"),
        Mode::AdsL => Some("ADSL"),
        Mode::Atcs => Some("ATCS"),
        // No public per-port Airframes ingest: gateway only, not the
        // per-mode router (so no station-id suffix).
        Mode::Aprs | Mode::Pocsag | Mode::Eot | Mode::Flex | Mode::Vdes | Mode::Time | Mode::Itc | Mode::Ft8 | Mode::Ft4 | Mode::Wspr => None,
        Mode::Meshtastic | Mode::MeshCore | Mode::Fanet => None,
        // Navaid reports: shown locally; no Airframes ingest yet.
        Mode::Dme => None,
        // Drone RF fingerprints: shown locally; gateway only, on opt-in.
        Mode::DroneRf => None,
        // Drone Remote ID: shown locally; no Airframes ingest yet.
        Mode::RidWifi => None,
        // Airband audio feeds the ATC aggregator (`--atc-feed`), not the
        // per-port message ingests.
        Mode::Airband => None,
        // Drone Remote ID: gateway only, on opt-in.
        Mode::RidBt => None,
        // Navaid monitoring stays local.
        Mode::Vor | Mode::Ils => None,
        // Drone identification: gateway only, on opt-in.
        Mode::DjiDroneid => None,
        // Drone link detections stay local: no Airframes ingest.
        Mode::DroneLink => None,
        // Drone detections: gateway only, on opt-in.
        Mode::Fpv => None,
        // Bluetooth sightings are shown locally; no per-port ingest.
        Mode::Ble | Mode::BtClassic | Mode::Ble5 => None,
        // Analog video reports have no per-port ingest; pictures stay local.
        Mode::AnalogVideo => None,
        Mode::Extern => None,
    }
}

const KNOWN_SUFFIXES: &[&str] = &[
    "ACARS", "VDL2", "HFDL", "AIS", "IMSL", "IRDM", "STDC", "ADSB", "UAT", "SARSAT", "DSC",
    "NAVTEX", "SONDE", "ADSL", "ATCS",
];

/// Derive a per-mode station id from a base by stripping a trailing known
/// mode suffix (if any) and appending this mode's suffix:
/// `KE-KSEA` + acars → `KE-KSEA-ACARS`; `KE-KSEA-ACARS` + vdl2 → `KE-KSEA-VDL2`.
/// Bases that don't end in a known suffix are left intact and appended to.
pub fn auto_suffix(base: &str, mode: Mode) -> String {
    let Some(suffix) = mode_suffix(mode) else {
        return base.to_string();
    };
    let stem = strip_known_suffix(base);
    format!("{stem}-{suffix}")
}

fn strip_known_suffix(s: &str) -> &str {
    if let Some((stem, last)) = s.rsplit_once('-') {
        // Tolerate a trailing instance number, e.g. `-ACARS1`.
        let alpha = last.trim_end_matches(|c: char| c.is_ascii_digit());
        if KNOWN_SUFFIXES.contains(&alpha) {
            return stem;
        }
    }
    s
}

/// Build a router for a single CLI session feeding `--feed-airframes`: the
/// station id is used verbatim (no auto-suffix), with one wildcard route per
/// mode that has a serializer.
pub fn cli_router(feed: bool, station_id: &str, modes: &[Mode]) -> AirframesRouter {
    if !feed {
        return AirframesRouter::default();
    }
    let explicit = crate::outputs::station_uuid::from_env();
    let station_uuid = crate::outputs::station_uuid::resolve("base", station_id, explicit.as_deref());
    let station_id = &crate::outputs::station_uuid::effective_ident("base", station_id);
    let routes: Vec<Route> = modes
        .iter()
        .filter_map(|&mode| {
            if !has_serializer(mode) {
                return None;
            }
            let (host, port, proto) = default_endpoint(mode)?;
            Some(Route {
                sdr_id: None,
                mode,
                target: AirframesTarget {
                    host: host.to_string(),
                    port,
                    proto,
                    station_id: station_id.to_string(),
                    station_uuid: Some(station_uuid.clone()),
                },
            })
        })
        .collect();
    let links = modes
        .iter()
        .find_map(|&m| crate::outputs::station_link::source_type(m))
        .map(|source_type| crate::outputs::station_link::StationLink {
            slot: "base".into(),
            ident: station_id.to_string(),
            uuid: station_uuid.clone(),
            source_type,
            explicit_uuid: explicit.is_some(),
        })
        .into_iter()
        .collect();
    AirframesRouter { routes, quic: None, links }
}

/// Serialize a message into its mode's native Airframes line/datagram
/// payload (no trailing newline), stamping `station_id`. Returns `None` when
/// the body doesn't match the mode or isn't something that ingest takes. AIS
/// is batched separately (see [`AisBatcher`]).
fn serialize(msg: &Message, mode: Mode, station_id: &str, station_uuid: Option<&str>) -> Option<Vec<u8>> {
    use crate::outputs::{
        acarsdec_json, dumphfdl_json, dumpvdl2_json, iridium_toolkit_json, jaero_json, sonde_summary,
    };
    let mut v = match mode {
        Mode::AcarsPoa => acarsdec_json::format_acarsdec_with_station(msg, Some(station_id)),
        Mode::Vdl2 => dumpvdl2_json::format_dumpvdl2(msg, Some(station_id)),
        Mode::Hfdl => dumphfdl_json::format_dumphfdl(msg, Some(station_id)),
        Mode::AeroL | Mode::AeroC => jaero_json::format_jaero(msg, Some(station_id)),
        Mode::Iridium => iridium_toolkit_json::format_iridium_toolkit(msg, station_id),
        Mode::Sonde => sonde_summary::format_payload_summary(msg, station_id),
        _ => None,
    }?;
    if mode == Mode::Hfdl {
        keep_lpdu_icao(&mut v);
    }
    if let Some(u) = station_uuid {
        stamp_station_uuid(&mut v, mode, u);
    }
    Some(v.to_string().into_bytes())
}

/// The Airframes HFDL feed has carried a known aircraft's ICAO address in
/// `lpdu.ac_info` since before the dumphfdl layout put it in the aircraft
/// entity (`src.ac_info` / `dst.ac_info`). Keep it in both places so nothing
/// the ingest read from this feed moves.
fn keep_lpdu_icao(v: &mut serde_json::Value) {
    let Some(l) = v.get_mut("hfdl").and_then(|h| h.get_mut("lpdu")) else { return };
    if l.get("ac_info").is_some() {
        return;
    }
    let ac = ["src", "dst"].into_iter().find_map(|k| l.get(k).and_then(|e| e.get("ac_info")).cloned());
    if let (Some(ac), Some(o)) = (ac, l.as_object_mut()) {
        o.insert("ac_info".into(), ac);
    }
}

/// Add `station_uuid` next to the field the ingest reads the station ident
/// from (the sonde payload summary: next to `station`).
fn stamp_station_uuid(v: &mut serde_json::Value, mode: Mode, uuid: &str) {
    let obj = match mode {
        Mode::Vdl2 => v.get_mut("vdl2"),
        Mode::Hfdl => v.get_mut("hfdl"),
        Mode::Iridium => v.get_mut("source"),
        _ => Some(v),
    };
    if let Some(serde_json::Value::Object(o)) = obj {
        o.insert("station_uuid".into(), serde_json::Value::String(uuid.to_string()));
    }
}

/// Lines queued per TCP ingest while it is unreachable; the oldest are kept
/// in flight and new ones dropped once full (counted in the log).
const TCP_QUEUE: usize = 4096;

/// Datagrams queued per UDP target while its address is being looked up;
/// new ones are dropped once full (counted in the log).
const UDP_QUEUE: usize = 4096;
/// How long a UDP target's looked-up address is reused before it's looked
/// up again. A failed send looks it up again at once.
const UDP_RESOLVE_EVERY: Duration = Duration::from_secs(300);
/// After a failed lookup, how long until the next try. Until then the last
/// good address (if any) is used, so a DNS outage doesn't stall each datagram.
const UDP_RETRY: Duration = Duration::from_secs(30);
/// At shutdown, how long the UDP targets get to send what they have queued.
const UDP_DRAIN: Duration = Duration::from_secs(2);

/// One UDP target. Its own task looks up the address and sends, so a slow or
/// failing DNS lookup for one target never holds up the others or the bus.
/// The socket matches the address family, so IPv6 targets work too.
struct UdpFeed {
    tx: mpsc::Sender<Vec<u8>>,
    task: tokio::task::JoinHandle<()>,
    dropped: u64,
}

impl UdpFeed {
    fn spawn(endpoint: String) -> Self {
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(UDP_QUEUE);
        let task = tokio::spawn(async move {
            use tokio::time::Instant;
            let mut dest: Option<(std::net::SocketAddr, UdpSocket)> = None;
            // When to look the address up next: UDP_RESOLVE_EVERY after a
            // good lookup, UDP_RETRY after a failed one, at once after a
            // failed send.
            let mut next_lookup = Instant::now();
            let mut unsent: u64 = 0;
            while let Some(datagram) = rx.recv().await {
                if Instant::now() >= next_lookup {
                    match udp_dest(&endpoint).await {
                        Ok(d) => {
                            dest = Some(d);
                            next_lookup = Instant::now() + UDP_RESOLVE_EVERY;
                        }
                        // Keep the last good address, if any, until the retry.
                        Err(e) => {
                            tracing::warn!("airframes udp: looking up {endpoint} failed: {e}; trying again in {UDP_RETRY:?}");
                            next_lookup = Instant::now() + UDP_RETRY;
                        }
                    }
                }
                let sent = match &dest {
                    Some((addr, socket)) => match socket.send_to(&datagram, addr).await {
                        Ok(_) => true,
                        Err(e) => {
                            tracing::debug!("airframes udp send to {endpoint} failed: {e}");
                            dest = None;
                            next_lookup = Instant::now();
                            false
                        }
                    },
                    None => false,
                };
                if !sent {
                    unsent += 1;
                    if unsent.is_power_of_two() {
                        tracing::warn!("airframes udp: {endpoint}: {unsent} message(s) not sent");
                    }
                }
            }
        });
        Self { tx, task, dropped: 0 }
    }

    fn send(&mut self, datagram: Vec<u8>, endpoint: &str) -> bool {
        match self.tx.try_send(datagram) {
            Ok(()) => true,
            Err(_) => {
                self.dropped += 1;
                if self.dropped.is_power_of_two() {
                    tracing::warn!("airframes udp: {endpoint} queue full, {} message(s) dropped", self.dropped);
                }
                false
            }
        }
    }
}

/// Look up a UDP target and bind a socket of the same address family.
async fn udp_dest(endpoint: &str) -> std::io::Result<(std::net::SocketAddr, UdpSocket)> {
    let addr = tokio::net::lookup_host(endpoint)
        .await?
        .next()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no address found"))?;
    let any = if addr.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    Ok((addr, UdpSocket::bind(any).await?))
}

/// One long-lived TCP connection to a line-JSON ingest (HFDL, Iridium):
/// connects lazily, reconnects with backoff, and never blocks the bus.
struct TcpFeed {
    tx: mpsc::Sender<Vec<u8>>,
    dropped: u64,
    task: tokio::task::JoinHandle<()>,
}

impl TcpFeed {
    fn spawn(endpoint: String) -> Self {
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(TCP_QUEUE);
        let task = tokio::spawn(async move {
            let mut backoff = Duration::from_secs(1);
            // A line that failed to write is retried on the next connection.
            let mut pending: Option<Vec<u8>> = None;
            loop {
                let mut stream = match TcpStream::connect(&endpoint).await {
                    Ok(s) => {
                        tracing::info!("airframes tcp: connected to {endpoint}");
                        let _ = s.set_nodelay(true);
                        backoff = Duration::from_secs(1);
                        s
                    }
                    Err(e) => {
                        tracing::warn!("airframes tcp: connect to {endpoint} failed: {e}; retrying in {backoff:?}");
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(Duration::from_secs(60));
                        continue;
                    }
                };
                loop {
                    let line = match pending.take() {
                        Some(l) => l,
                        None => match rx.recv().await {
                            Some(l) => l,
                            None => return, // bus closed: shutting down
                        },
                    };
                    if let Err(e) = stream.write_all(&line).await {
                        tracing::warn!("airframes tcp: write to {endpoint} failed: {e}; reconnecting");
                        pending = Some(line);
                        break;
                    }
                }
            }
        });
        Self { tx, dropped: 0, task }
    }

    fn send(&mut self, mut line: Vec<u8>, endpoint: &str) -> bool {
        line.push(b'\n');
        match self.tx.try_send(line) {
            Ok(()) => true,
            Err(_) => {
                self.dropped += 1;
                if self.dropped.is_power_of_two() {
                    tracing::warn!("airframes tcp: {endpoint} queue full, {} message(s) dropped", self.dropped);
                }
                false
            }
        }
    }
}

/// AIS messages queued per intake while it is unreachable (newest kept).
const AIS_QUEUE: usize = 20_000;
/// Messages per AIS intake POST.
const AIS_BATCH: usize = 500;
/// How often queued AIS messages are posted.
const AIS_INTERVAL: Duration = Duration::from_secs(5);

/// Batches AIS messages and POSTs them, gzip-compressed, to the AIS intake
/// in AIS-catcher's `jsonaiscatcher` envelope under the feed's station id.
struct AisBatcher {
    tx: mpsc::Sender<serde_json::Value>,
    task: tokio::task::JoinHandle<()>,
}

impl AisBatcher {
    fn spawn(url: String, station: String, station_uuid: Option<String>) -> Self {
        let (tx, mut rx) = mpsc::channel::<serde_json::Value>(AIS_BATCH * 4);
        let task = tokio::spawn(async move {
            let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).build();
            let mut queue: VecDeque<serde_json::Value> = VecDeque::new();
            let mut dropped: u64 = 0;
            let mut tick = tokio::time::interval(AIS_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // The bus closed: post what is queued once more, then end.
            let mut closed = false;
            loop {
                if closed && queue.is_empty() {
                    break;
                }
                tokio::select! {
                    m = rx.recv(), if !closed => match m {
                        Some(m) => {
                            queue.push_back(m);
                            while queue.len() > AIS_QUEUE {
                                queue.pop_front();
                                dropped += 1;
                                if dropped.is_power_of_two() {
                                    tracing::warn!("airframes ais: intake unreachable, {dropped} message(s) dropped");
                                }
                            }
                        }
                        None => closed = true,
                    },
                    _ = tick.tick() => {
                        while !queue.is_empty() {
                            let n = queue.len().min(AIS_BATCH);
                            let batch: Vec<_> = queue.iter().take(n).cloned().collect();
                            let body = crate::outputs::aiscatcher_json::envelope(&station, station_uuid.as_deref(), batch);
                            let (agent2, url2) = (agent.clone(), url.clone());
                            let res = tokio::task::spawn_blocking(move || post_gzip_json(&agent2, &url2, &body)).await;
                            match res {
                                Ok(Ok(())) => {
                                    queue.drain(..n);
                                }
                                Ok(Err(e)) => {
                                    tracing::warn!("airframes ais: post to {url} failed ({} queued): {e}", queue.len());
                                    break;
                                }
                                Err(e) => {
                                    tracing::warn!("airframes ais: post task failed: {e}");
                                    break;
                                }
                            }
                        }
                        if closed && !queue.is_empty() {
                            tracing::warn!("airframes ais: {} message(s) not posted at shutdown", queue.len());
                            break;
                        }
                    }
                }
            }
        });
        Self { tx, task }
    }
}

fn post_gzip_json(agent: &ureq::Agent, url: &str, body: &serde_json::Value) -> Result<(), String> {
    use std::io::Write;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(body.to_string().as_bytes()).map_err(|e| e.to_string())?;
    let bytes = gz.finish().map_err(|e| e.to_string())?;
    agent
        .post(url)
        .set("Content-Type", "application/json")
        .set("Content-Encoding", "gzip")
        .send_bytes(&bytes)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Consume the bus and feed each message to every target for its mode.
pub async fn run(mut rx: broadcast::Receiver<Arc<Message>>, mut router: AirframesRouter) -> std::io::Result<()> {
    let mut sent: u64 = 0;
    // Deliveries per target, for the shutdown log when there's more than one.
    let mut per_target: std::collections::BTreeMap<String, u64> = Default::default();
    let mut udp: HashMap<String, UdpFeed> = HashMap::new();
    let mut tcp: HashMap<String, TcpFeed> = HashMap::new();
    let mut ais: HashMap<(String, String, Option<String>), AisBatcher> = HashMap::new();
    let uplink = router.quic.clone().map(|mut q| {
        // A caller's tag (xng extern: the decoder format) plus the routes.
        q.instance_tag = match q.instance_tag.as_str() {
            "" => instance_tag(&router),
            t => format!("{t}-{}", instance_tag(&router)),
        };
        crate::outputs::airframes_quic::Uplink::spawn(q)
    });
    // The feeds are named once their sessions are reading (a few seconds
    // in), then again every 30 s: that also retries one that did not open.
    let mut declare = tokio::time::interval_at(tokio::time::Instant::now() + DECLARE_AFTER, DECLARE_EVERY);
    let mut via_quic: u64 = 0;
    let mut gateway_dropped: u64 = 0;
    // Messages for a mode only the gateway takes that came before it was
    // connected: nothing else can carry them, and a short capture replay is
    // over before the handshake is, so they wait for it.
    let mut waiting: std::collections::VecDeque<Waiting> = Default::default();
    let mut recheck = tokio::time::interval(Duration::from_millis(100));
    recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Register the stations with the signed-in account; renames on the
    // website (and the station UUID Airframes answers) apply at once.
    let (renames_tx, mut renames) = tokio::sync::mpsc::unbounded_channel();
    crate::outputs::station_link::spawn(
        router.links.clone(),
        router.quic.as_ref().and_then(|q| q.credentials.clone()),
        Some(renames_tx),
    );
    loop {
        let next = tokio::select! {
            m = rx.recv() => m,
            _ = declare.tick(), if uplink.is_some() => {
                if let Some(up) = &uplink {
                    up.declare(declared_feeds(&router));
                }
                continue;
            }
            Some(r) = renames.recv() => {
                router.apply(&r);
                if let Some(up) = &uplink {
                    up.declare(declared_feeds(&router));
                }
                continue;
            }
            _ = recheck.tick(), if !waiting.is_empty() => {
                if let Some(up) = &uplink {
                    send_waiting(up, &mut waiting, &mut via_quic, &mut gateway_dropped);
                }
                continue;
            }
        };
        match next {
            // Whole MPDUs and failed PDUs (asked for with --hfdl-mpdus and
            // --hfdl-corrupted-pdus) are for local outputs, never the feed.
            Ok(msg) if matches!(&msg.body, xng_types::MessageBody::Hfdl { kind, .. } if xng_mode_hfdl::is_diagnostic_kind(kind)) => {}
            Ok(msg) => {
                let sdr_id = msg.source.sdr.as_ref().map(|s| s.id.as_str());
                // Targets under one station id share one serialization.
                let mut line: Option<(String, Option<String>, Option<Vec<u8>>)> = None;
                let targets: Vec<AirframesTarget> =
                    router.resolve_all(msg.mode, sdr_id).into_iter().cloned().collect();
                for target in &targets {
                    if let (Some(up), true) = (&uplink, via_gateway(target)) {
                        // A gateway-only mode has no other way to go: behind
                        // what waits (to keep the order), before the gateway
                        // is connected, or while its feed has no room, it
                        // waits too.
                        if target.proto == Proto::Gateway {
                            let room = || up.has_room(&message_feed_key(&msg, sdr_id, target));
                            match gate(waiting.len(), up.connected(), room) {
                                Gate::Queue => {
                                    waiting.push_back((msg.clone(), sdr_id.map(str::to_string), target.clone(), std::time::Instant::now()));
                                    continue;
                                }
                                Gate::Drop => {
                                    gateway_dropped += 1;
                                    continue;
                                }
                                Gate::Send => {}
                            }
                        }
                        match quic_send(up, &msg, sdr_id, target, target.proto == Proto::Gateway) {
                            Sent::Taken => {
                                via_quic += 1;
                                continue;
                            }
                            // Nothing waited (the gate said send): it waits now.
                            Sent::Retry if target.proto == Proto::Gateway => {
                                waiting.push_back((msg.clone(), sdr_id.map(str::to_string), target.clone(), std::time::Instant::now()));
                                continue;
                            }
                            _ => {}
                        }
                    }
                    let endpoint = target.endpoint();
                    let delivered = match target.proto {
                        Proto::Gateway => {
                            // Gateway-only mode the gateway does not take (now).
                            gateway_dropped += 1;
                            continue;
                        }
                        Proto::Udp | Proto::Tcp => {
                            let same = line
                                .as_ref()
                                .is_some_and(|(id, uuid, _)| *id == target.station_id && *uuid == target.station_uuid);
                            if !same {
                                let bytes =
                                    serialize(&msg, msg.mode, &target.station_id, target.station_uuid.as_deref());
                                line = Some((target.station_id.clone(), target.station_uuid.clone(), bytes));
                            }
                            let Some(bytes) = line.as_ref().and_then(|(_, _, b)| b.clone()) else {
                                continue;
                            };
                            if target.proto == Proto::Udp {
                                let feed =
                                    udp.entry(endpoint.clone()).or_insert_with(|| UdpFeed::spawn(endpoint.clone()));
                                feed.send(bytes, &endpoint)
                            } else {
                                let feed =
                                    tcp.entry(endpoint.clone()).or_insert_with(|| TcpFeed::spawn(endpoint.clone()));
                                feed.send(bytes, &endpoint)
                            }
                        }
                        Proto::Http => match crate::outputs::aiscatcher_json::format_aiscatcher(&msg) {
                            Some(v) => {
                                let key = (endpoint.clone(), target.station_id.clone(), target.station_uuid.clone());
                                let batcher = ais.entry(key).or_insert_with(|| {
                                    AisBatcher::spawn(
                                        format!("http://{endpoint}/"),
                                        target.station_id.clone(),
                                        target.station_uuid.clone(),
                                    )
                                });
                                batcher.tx.try_send(v).is_ok()
                            }
                            None => continue,
                        },
                    };
                    if delivered {
                        sent += 1;
                        *per_target.entry(format!("{}://{endpoint}", target.proto.as_str())).or_insert(0) += 1;
                    }
                }
            }
            Err(broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!("airframes output lagged, dropped {n} messages")
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
    // The input ended: give a gateway that is still connecting a moment, for
    // what waits on it.
    if let Some(up) = uplink.as_ref().filter(|_| !waiting.is_empty()) {
        up.input_ended();
        let until = tokio::time::Instant::now() + GATEWAY_WAIT;
        loop {
            send_waiting(up, &mut waiting, &mut via_quic, &mut gateway_dropped);
            if waiting.is_empty() || tokio::time::Instant::now() >= until {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if !waiting.is_empty() {
            tracing::warn!(
                "airframes output: {} message(s) for the feed gateway not sent: it did not connect within {}s",
                waiting.len(),
                GATEWAY_WAIT.as_secs()
            );
            gateway_dropped += waiting.len() as u64;
        }
    }
    // Let each UDP target send what it still has queued; bounded so a stuck
    // lookup can't hold up shutdown.
    let udp_deadline = tokio::time::Instant::now() + UDP_DRAIN;
    for UdpFeed { tx, task, .. } in udp.into_values() {
        drop(tx);
        let _ = tokio::time::timeout_at(udp_deadline, task).await;
    }
    // Counts are messages handed to each target's sender (UDP and TCP send
    // from their own tasks).
    tracing::info!("airframes output: {sent} message(s) sent per port, {via_quic} over the feed gateway, {gateway_dropped} not taken");
    if per_target.len() > 1 {
        for (target, n) in &per_target {
            tracing::info!("airframes output: {n} to {target}");
        }
    }
    let deadline = tokio::time::Instant::now() + DRAIN_TIMEOUT;
    let uplink_done = async {
        if let Some(up) = uplink {
            up.finish(deadline).await;
        }
    };
    tokio::join!(drain_writers(tcp, ais), uplink_done);
    Ok(())
}

/// How long finishing (a decoded file, `xng extern` input that ended) waits
/// for the per-port writers to send what they queued.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(15);

/// Lets the TCP and AIS writers finish their queues (they end once their
/// sender is dropped), up to [`DRAIN_TIMEOUT`] in all; says what did not.
async fn drain_writers(tcp: HashMap<String, TcpFeed>, ais: HashMap<(String, String, Option<String>), AisBatcher>) {
    let mut tasks: Vec<(String, tokio::task::JoinHandle<()>)> = Vec::new();
    for (endpoint, f) in tcp {
        drop(f.tx);
        tasks.push((endpoint, f.task));
    }
    for ((endpoint, _, _), b) in ais {
        drop(b.tx);
        tasks.push((endpoint, b.task));
    }
    let deadline = tokio::time::Instant::now() + DRAIN_TIMEOUT;
    for (endpoint, mut task) in tasks {
        if tokio::time::timeout_at(deadline, &mut task).await.is_err() {
            task.abort();
            tracing::warn!("airframes output: {endpoint} did not take all queued messages before exit");
        }
    }
}

/// A short stable tag for what this process feeds (its routes), so the
/// gateway tells two xng processes on one host apart.
fn instance_tag(router: &AirframesRouter) -> String {
    let mut keys: Vec<String> = router
        .routes
        .iter()
        .map(|r| format!("{}:{}:{}", r.sdr_id.as_deref().unwrap_or("any"), r.mode.as_str(), r.target.station_id))
        .collect();
    keys.sort();
    // FNV-1a: stable across builds (std's hasher is not guaranteed to be).
    let mut h: u64 = 0xcbf29ce484222325;
    for b in keys.join(",").bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    format!("{:08x}", h as u32)
}

/// Whether a route's messages may go through the feed gateway. A mode
/// pointed at another host (a private ingest) keeps its per-port feed: the
/// gateway relays only to Airframes.
fn via_gateway(target: &AirframesTarget) -> bool {
    target.proto == Proto::Gateway || target.host == AIRFRAMES_HOST
}

/// A message that waits for the gateway: with its session's SDR id and the
/// target it is for.
pub(crate) type Waiting = (Arc<Message>, Option<String>, AirframesTarget, std::time::Instant);

/// A message that has waited longer than this is stale (a live session whose
/// gateway was down for a long while): it is dropped, not sent late.
const WAITING_STALE: Duration = Duration::from_secs(60);

/// How many messages may wait for the gateway to connect: a replay of a
/// capture file has its whole length waiting while the gateway dials.
const WAITING_MAX: usize = 16384;

/// How long the end of the input waits for a gateway that is still
/// connecting, and for the feed to take what waits, so that an exit with no
/// network is held up by that much and no more. Longer than the path from a
/// UDP-blocked network to TLS over TCP (about 10 s), and bounded.
const GATEWAY_WAIT: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 15 });

/// What a message for a gateway-only mode does on arrival.
#[derive(Debug, PartialEq)]
enum Gate {
    Send,
    Queue,
    Drop,
}

/// Behind what waits (to keep the order), before the gateway is connected, or
/// while its feed has no room, a message waits. With the queue full it is
/// dropped: sent now, it would pass those that wait for the same feed.
fn gate(waiting: usize, connected: bool, room: impl FnOnce() -> bool) -> Gate {
    if waiting > 0 || !connected || !room() {
        if waiting < WAITING_MAX { Gate::Queue } else { Gate::Drop }
    } else {
        Gate::Send
    }
}

/// Send what waited, once the gateway is connected.
pub(crate) fn send_waiting(
    up: &crate::outputs::airframes_quic::Uplink,
    waiting: &mut std::collections::VecDeque<Waiting>,
    via_quic: &mut u64,
    dropped: &mut u64,
) {
    // Stale ones go whether or not the gateway is up, so a gateway that does
    // not come back does not keep them.
    let before = waiting.len();
    waiting.retain(|(.., queued)| queued.elapsed() <= WAITING_STALE);
    *dropped += (before - waiting.len()) as u64;
    if waiting.is_empty() || !up.connected() {
        return;
    }
    // The feed holds only so many before the gateway opens it. A message for a
    // feed with no room stays, in order, for the next call, and does not hold
    // back those for other feeds.
    let mut full = std::collections::HashSet::new();
    let mut kept = std::collections::VecDeque::with_capacity(waiting.len());
    for (msg, sdr_id, target, queued) in waiting.drain(..) {
        let key = message_feed_key(&msg, sdr_id.as_deref(), &target);
        if full.contains(&key) || !up.has_room(&key) {
            full.insert(key);
            kept.push_back((msg, sdr_id, target, queued));
        } else {
            match quic_send(up, &msg, sdr_id.as_deref(), &target, true) {
                Sent::Taken => *via_quic += 1,
                // The feed took no more after all (its writer's queue filled,
                // or its stream ended): it stays, in order, for the next call.
                Sent::Retry => {
                    full.insert(key);
                    kept.push_back((msg, sdr_id, target, queued));
                }
                Sent::Refused => *dropped += 1,
            }
        }
    }
    *waiting = kept;
}

/// The key of the feed a message goes to (see [`quic_send`]).
pub(crate) fn message_feed_key(msg: &Message, sdr_id: Option<&str>, target: &AirframesTarget) -> String {
    // xng extern feeds are named for the decoder they wrap, so one instance
    // running xng and acarsdec on the same mode keeps two feeds.
    let mut decoder_tag = if msg.source.app.name == "xng" { String::new() } else { format!(":{}", msg.source.app.name) };
    // Iridium telemetry is a separate xng stream next to the ACARS one.
    if matches!(&msg.body, xng_types::MessageBody::Iridium { .. }) {
        decoder_tag.push_str(":telemetry");
    }
    feed_key(sdr_id, msg.mode, &target.station_id, &decoder_tag)
}

/// How long after start the feeds are first named to the uplink, and how
/// often after that.
const DECLARE_AFTER: Duration = Duration::from_secs(3);
const DECLARE_EVERY: Duration = Duration::from_secs(30);

/// A feed's key on the gateway connection: stable across reconnects and
/// restarts, one per receiver, mode, station and (for `xng extern`) decoder.
fn feed_key(sdr_id: Option<&str>, mode: Mode, station_id: &str, decoder_tag: &str) -> String {
    format!("{}:{}:{}{}", sdr_id.unwrap_or("any"), mode.as_str(), station_id, decoder_tag)
}

/// The feeds this process's own decoders send through the gateway, named
/// ahead of their first message so the uplink opens each as soon as it is
/// connected (`Uplink::declare`). A station config names each session's
/// receiver; a single-session command's is the one radio that is open.
/// Without a known receiver (file input, `xng extern`) a feed still opens
/// with its first message.
fn declared_feeds(router: &AirframesRouter) -> Vec<crate::outputs::airframes_quic::Declared> {
    let radios = crate::radio_stats::radios();
    let only_radio = match radios.as_slice() {
        [r] => Some(r.sdr.clone()),
        _ => None,
    };
    let mut out: Vec<crate::outputs::airframes_quic::Declared> = Vec::new();
    for r in &router.routes {
        if !via_gateway(&r.target) || !crate::outputs::airframes_quic::gateway_eligible(r.mode) {
            continue;
        }
        let Some(sdr_id) = r.sdr_id.clone().or_else(|| only_radio.clone()) else { continue };
        // Only a session that is reading its radio: not a file, and not one
        // left out at start because no channel fits the capture.
        if !crate::radio_stats::reading(&sdr_id, r.mode.as_str()) {
            continue;
        }
        let key = feed_key(Some(&sdr_id), r.mode, &r.target.station_id, "");
        if out.iter().any(|d| d.key == key) {
            continue;
        }
        let app = xng_types::AppInfo::xng();
        out.push(crate::outputs::airframes_quic::Declared {
            key,
            mode: r.mode,
            station_ident: r.target.station_id.clone(),
            station_uuid: r.target.station_uuid.clone(),
            sdr_id: Some(sdr_id),
            decoder: (app.name, app.version),
        });
    }
    out
}

/// Offer a message to the feed gateway uplink. [`Sent::Refused`]: send it per port.
/// `hold`: a gateway-only mode, kept until the gateway decides on its feed.
fn quic_send(up: &crate::outputs::airframes_quic::Uplink, msg: &Message, sdr_id: Option<&str>, target: &AirframesTarget, hold: bool) -> Sent {
    use crate::outputs::airframes_quic::{xng_payload, FeedSpec, XNG_FORMAT};
    // A receiver may have simultaneous ACARS and telemetry streams. Never
    // pass a full Iridium body to the unrestricted xng serializer.
    let telemetry = matches!(&msg.body, xng_types::MessageBody::Iridium { .. });
    let format = if telemetry {
        if !up.takes_iridium_telemetry() { return Sent::Refused; }
        XNG_FORMAT
    } else {
        let Some(format) = up.wire_format(msg.mode) else { return Sent::Refused };
        if msg.mode == Mode::Iridium && format == XNG_FORMAT { return Sent::Refused; }
        format
    };
    let bytes = if telemetry {
        let Some(b) = super::iridium_telemetry::payload(msg, &target.station_id, target.station_uuid.as_deref()) else { return Sent::Refused };
        b
    } else if format == XNG_FORMAT {
        let Some(b) = xng_payload(msg, &target.station_id) else { return Sent::Refused };
        b
    } else if msg.mode == Mode::Ais {
        // One single-message batch body per DATA frame (the AIS intake's shape).
        let Some(v) = crate::outputs::aiscatcher_json::format_aiscatcher(msg) else { return Sent::Refused };
        crate::outputs::aiscatcher_json::envelope(&target.station_id, target.station_uuid.as_deref(), vec![v]).to_string().into_bytes()
    } else {
        let Some(b) = serialize(msg, msg.mode, &target.station_id, target.station_uuid.as_deref()) else { return Sent::Refused };
        b
    };
    let app = &msg.source.app;
    let spec = FeedSpec {
        key: message_feed_key(msg, sdr_id, target),
        mode: msg.mode,
        format,
        station_ident: target.station_id.clone(),
        station_uuid: target.station_uuid.clone(),
        sdr_id: sdr_id.map(str::to_string),
        decoder: (app.name.clone(), app.version.clone()),
    };
    let capture_us = msg.timestamp.timestamp_micros().max(0) as u64;
    up.send(&spec, capture_us, bytes, hold || telemetry)
}

/// Routes for modes that have no per-port ingest but can go through the
/// feed gateway (sent while it lists them). `station_id` gives each mode's id.
pub fn add_gateway_routes(router: &mut AirframesRouter, modes: &[(Option<String>, Mode, String, Option<String>)]) {
    for (sdr_id, mode, station_id, station_uuid) in modes {
        if !crate::outputs::airframes_quic::gateway_eligible(*mode)
            || router.routes.iter().any(|r| r.mode == *mode && r.sdr_id == *sdr_id)
        {
            continue;
        }
        router.routes.push(Route {
            sdr_id: sdr_id.clone(),
            mode: *mode,
            target: AirframesTarget { host: String::new(), port: 0, proto: Proto::Gateway, station_id: station_id.clone(), station_uuid: station_uuid.clone() },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_hosts_stay_per_port() {
        let t = |host: &str, proto| AirframesTarget { host: host.into(), port: 5550, proto, station_id: "X".into(), station_uuid: None };
        assert!(via_gateway(&t(AIRFRAMES_HOST, Proto::Udp)));
        assert!(via_gateway(&t("", Proto::Gateway)));
        assert!(!via_gateway(&t("acars.example.net", Proto::Udp)));
        assert!(!via_gateway(&t("10.0.0.5", Proto::Tcp)));
    }

    // An Iridium message goes to the telemetry stream, a feed of its own next
    // to the receiver's ACARS one; the queue and the room check name it so.
    #[test]
    fn an_iridium_message_has_the_telemetry_feed_key() {
        let mut telemetry: Message = serde_json::from_value(serde_json::json!({
            "mode": "iridium", "timestamp": "2026-12-02T07:50:00Z", "frequency_hz": 1626270000,
            "signal": {"rssi_db": -41.0}, "decode": {"crc_ok": true},
            "body": {"type": "iridium", "kind": "ring-alert", "details": {}},
            "source": {"app": {"name": "xng", "version": "test"}, "station": {"ident": "LOCAL", "id": "00000000-0000-0000-0000-000000000000"}}
        }))
        .unwrap();
        let target = AirframesTarget { host: String::new(), port: 0, proto: Proto::Gateway, station_id: "XX-TEST".into(), station_uuid: None };
        assert_eq!(message_feed_key(&telemetry, Some("sdr0"), &target), "sdr0:iridium:XX-TEST:telemetry");
        // Any other body of the same mode keeps the plain key.
        telemetry.body = xng_types::MessageBody::Hfdl { kind: "test".into(), details: serde_json::json!({}) };
        assert_eq!(message_feed_key(&telemetry, Some("sdr0"), &target), "sdr0:iridium:XX-TEST");
    }

    #[test]
    fn a_message_waits_behind_the_queue_and_is_dropped_when_it_is_full() {
        assert_eq!(gate(0, true, || true), Gate::Send);
        assert_eq!(gate(0, false, || true), Gate::Queue);
        assert_eq!(gate(0, true, || false), Gate::Queue);
        assert_eq!(gate(5, true, || true), Gate::Queue);
        assert_eq!(gate(WAITING_MAX - 1, true, || true), Gate::Queue);
        // Full: not sent past what waits, whether or not its feed has room.
        assert_eq!(gate(WAITING_MAX, true, || true), Gate::Drop);
        assert_eq!(gate(WAITING_MAX, false, || false), Gate::Drop);
    }

    #[test]
    fn auto_suffix_appends_and_swaps() {
        assert_eq!(auto_suffix("KE-KSEA", Mode::AcarsPoa), "KE-KSEA-ACARS");
        assert_eq!(auto_suffix("KE-KSEA-ACARS", Mode::Vdl2), "KE-KSEA-VDL2");
        assert_eq!(auto_suffix("KE-KSEA-ACARS1", Mode::Hfdl), "KE-KSEA-HFDL");
        // unknown trailing segment is preserved (operator's base kept intact)
        assert_eq!(auto_suffix("KE-KSEA-TEST", Mode::AcarsPoa), "KE-KSEA-TEST-ACARS");
    }

    #[test]
    fn resolve_prefers_exact_session_then_wildcard() {
        let r = AirframesRouter {
            links: Vec::new(),
            routes: vec![
                Route {
                    sdr_id: Some("rtl0".into()),
                    mode: Mode::AcarsPoa,
                    target: AirframesTarget {
                        host: "h".into(),
                        port: 5550,
                        proto: Proto::Udp,
                        station_id: "EXACT".into(),
                        station_uuid: None,
                    },
                },
                Route {
                    sdr_id: None,
                    mode: Mode::AcarsPoa,
                    target: AirframesTarget {
                        host: "h".into(),
                        port: 5550,
                        proto: Proto::Udp,
                        station_id: "WILD".into(),
                        station_uuid: None,
                    },
                },
            ],
            quic: None,
        };
        assert_eq!(r.resolve(Mode::AcarsPoa, Some("rtl0")).unwrap().station_id, "EXACT");
        assert_eq!(r.resolve(Mode::AcarsPoa, Some("other")).unwrap().station_id, "WILD");
        assert_eq!(r.resolve(Mode::AcarsPoa, None).unwrap().station_id, "WILD");
        assert!(r.resolve(Mode::Vdl2, Some("rtl0")).is_none());
    }

    fn target(host: &str, port: u16, proto: Proto, id: &str) -> AirframesTarget {
        AirframesTarget { host: host.into(), port, proto, station_id: id.into(), station_uuid: None }
    }

    #[test]
    fn resolve_all_returns_every_target_for_the_session() {
        let route = |sdr: Option<&str>, port, id: &str| Route {
            sdr_id: sdr.map(Into::into),
            mode: Mode::Vdl2,
            target: target("h", port, Proto::Udp, id),
        };
        let r = AirframesRouter {
            routes: vec![
                route(Some("rtl0"), 5552, "A"),
                route(Some("rtl0"), 15555, "A"),
                route(None, 5552, "WILD"),
            ],
            quic: None,
            links: Vec::new(),
        };
        let ports = |v: Vec<&AirframesTarget>| v.iter().map(|t| t.port).collect::<Vec<_>>();
        assert_eq!(ports(r.resolve_all(Mode::Vdl2, Some("rtl0"))), [5552, 15555]);
        // No exact route: every wildcard route.
        assert_eq!(ports(r.resolve_all(Mode::Vdl2, Some("other"))), [5552]);
        assert!(r.resolve_all(Mode::AcarsPoa, Some("rtl0")).is_empty());
    }

    #[tokio::test]
    async fn every_target_gets_a_copy() {
        use tokio::io::AsyncBufReadExt;

        let udp1 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let udp2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = |a: std::net::SocketAddr| a.port();
        let route = |port, proto| Route {
            sdr_id: Some("rtl0".into()),
            mode: Mode::AcarsPoa,
            target: target("127.0.0.1", port, proto, "XX-TEST-ACARS"),
        };
        // IPv6 loopback, when the host has it.
        let udp6 = UdpSocket::bind("[::1]:0").await.ok();
        let mut routes = vec![
            // A target whose lookup fails comes first; it mustn't hold up the rest.
            Route {
                sdr_id: Some("rtl0".into()),
                mode: Mode::AcarsPoa,
                target: target("no-such-host.invalid", 5550, Proto::Udp, "XX-TEST-ACARS"),
            },
            route(port(udp1.local_addr().unwrap()), Proto::Udp),
            route(port(udp2.local_addr().unwrap()), Proto::Udp),
            route(port(tcp.local_addr().unwrap()), Proto::Tcp),
        ];
        if let Some(s) = &udp6 {
            routes.push(Route {
                sdr_id: Some("rtl0".into()),
                mode: Mode::AcarsPoa,
                target: target("[::1]", port(s.local_addr().unwrap()), Proto::Udp, "XX-TEST-ACARS"),
            });
        }
        let router = AirframesRouter { routes, quic: None, links: Vec::new() };
        let (tx, rx) = broadcast::channel(4);
        let task = tokio::spawn(run(rx, router));
        tx.send(Arc::new(acars_hello())).unwrap();

        let mut buf = [0u8; 2048];
        for sock in [Some(&udp1), Some(&udp2), udp6.as_ref()].into_iter().flatten() {
            let n = within(sock.recv(&mut buf)).await.unwrap();
            let v: serde_json::Value = serde_json::from_slice(&buf[..n]).unwrap();
            assert_eq!(v["text"], "HELLO");
            assert_eq!(v["station_id"], "XX-TEST-ACARS");
        }
        let (conn, _) = within(tcp.accept()).await.unwrap();
        let mut lines = tokio::io::BufReader::new(conn).lines();
        let line = within(lines.next_line()).await.unwrap().expect("a line over tcp");
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["text"], "HELLO");

        // The output stops when the bus closes.
        drop(tx);
        within(task).await.unwrap().unwrap();
    }

    #[test]
    fn queued_udp_is_sent_before_the_output_returns() {
        // Run the output on a runtime that's dropped as soon as `run`
        // returns, as the station's is at shutdown. Anything still queued in
        // a target's task at that point would be lost.
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let router = AirframesRouter {
            routes: vec![Route {
                sdr_id: Some("rtl0".into()),
                mode: Mode::AcarsPoa,
                target: target("127.0.0.1", sock.local_addr().unwrap().port(), Proto::Udp, "XX-TEST-ACARS"),
            }],
            quic: None,
            links: Vec::new(),
        };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (tx, rx) = broadcast::channel(4);
            tx.send(Arc::new(acars_hello())).unwrap();
            drop(tx);
            run(rx, router).await.unwrap();
        });
        drop(rt);
        let mut buf = [0u8; 2048];
        let n = sock.recv(&mut buf).expect("the queued datagram was sent before run returned");
        let v: serde_json::Value = serde_json::from_slice(&buf[..n]).unwrap();
        assert_eq!(v["text"], "HELLO");
    }

    fn acars_hello() -> Message {
        use chrono::TimeZone;
        use xng_types::*;
        Message {
            mode: Mode::AcarsPoa,
            timestamp: chrono::Utc.with_ymd_and_hms(2026, 6, 9, 12, 0, 0).unwrap(),
            frequency_hz: 131_550_000,
            signal: SignalQuality::default(),
            decode: DecodeQuality { crc_ok: true, ..Default::default() },
            body: MessageBody::Acars(AcarsCore { mode: '2', label: "H1".into(), text: "HELLO".into(), ..Default::default() }),
            raw: None,
            source: Provenance {
                station: StationIdentity::new("XX-TEST"),
                app: AppInfo::xng(),
                sdr: Some(SdrInfo { id: "rtl0".into(), driver: "rtlsdr".into(), serial: None }),
                channel: None,
            },
        }
    }

    async fn within<F: std::future::Future>(f: F) -> F::Output {
        tokio::time::timeout(Duration::from_secs(5), f).await.expect("timed out")
    }

    #[test]
    fn cli_router_only_routes_serializable_modes() {
        let r = cli_router(true, "XX-TEST", &[Mode::AcarsPoa, Mode::Vdl2, Mode::Hfdl, Mode::StdC]);
        // STD-C has no per-port ingest, so it is not routed.
        assert_eq!(r.routes.len(), 3);
        assert_eq!(r.routes[0].mode, Mode::AcarsPoa);
        assert_eq!(r.routes[0].target.port, 5550);
        assert_eq!(r.routes[1].mode, Mode::Vdl2);
        assert_eq!(r.routes[1].target.port, 5552);
        assert_eq!(r.routes[2].mode, Mode::Hfdl);
        assert_eq!(r.routes[2].target.proto, Proto::Tcp);
        assert!(cli_router(false, "XX-TEST", &[Mode::AcarsPoa]).is_empty());
    }

    #[test]
    fn endpoints_match_verified_ports() {
        assert_eq!(default_endpoint(Mode::AcarsPoa), Some((AIRFRAMES_HOST, 5550, Proto::Udp)));
        assert_eq!(default_endpoint(Mode::Vdl2), Some((AIRFRAMES_HOST, 5552, Proto::Udp)));
        // The aggregator's dumphfdl ingest is TCP only.
        assert_eq!(default_endpoint(Mode::Hfdl), Some((AIRFRAMES_HOST, 5556, Proto::Tcp)));
        assert_eq!(default_endpoint(Mode::Ais), Some((AIRFRAMES_HOST, 5599, Proto::Http)));
        assert_eq!(default_endpoint(Mode::AeroL), Some((AIRFRAMES_HOST, 5571, Proto::Udp)));
        assert_eq!(default_endpoint(Mode::AeroC), Some((AIRFRAMES_HOST, 5561, Proto::Udp)));
        assert_eq!(default_endpoint(Mode::Iridium), Some((AIRFRAMES_HOST, 5590, Proto::Tcp)));
        assert_eq!(default_endpoint(Mode::Sonde), Some((AIRFRAMES_HOST, 5573, Proto::Udp)));
        // No public per-port ingest.
        assert_eq!(default_endpoint(Mode::StdC), None);
        assert_eq!(default_endpoint(Mode::Adsb), None);
    }

    // ---- Wire samples: real decoder output through each feed serializer ----

    fn prov() -> xng_types::Provenance {
        xng_types::Provenance {
            station: xng_types::StationIdentity::new("XX-TEST"),
            app: xng_types::AppInfo::xng(),
            sdr: None,
            channel: None,
        }
    }

    fn iq_i16(path: &str, stereo: bool) -> Vec<num_complex::Complex<f32>> {
        let raw = std::fs::read(path).expect("fixture present");
        let s = |b: &[u8]| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0;
        if stereo {
            raw.chunks_exact(4).map(|b| num_complex::Complex::new(s(&b[..2]), s(&b[2..]))).collect()
        } else {
            raw.chunks_exact(2).map(|b| num_complex::Complex::new(s(b), 0.0)).collect()
        }
    }

    /// One line per feed, from real decoder output: the VDL2 and Aero
    /// off-air fixtures, HFDL and Iridium ACARS built at the PDU layer and
    /// AIS from real AIVDM payloads. With `XNG_WIRE_SAMPLES_DIR` set, the
    /// lines are written there (`<feed>.jsonl`) so they can be checked
    /// against the aggregation-server's own parsers.
    fn wire_samples() -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        let root = env!("CARGO_MANIFEST_DIR");

        // VDL2: off-air HB-IJW downlink.
        let mut dec = xng_mode_vdl2::Vdl2ChannelDecoder::new(50_000.0, 0.0).unwrap();
        let iq = iq_i16(&format!("{root}/crates/xng-mode-vdl2/tests/data/vdl2_offair_6s.i16"), true);
        'vdl2: for chunk in iq.chunks(65_536) {
            for f in dec.process(chunk) {
                if f.acars.is_some() {
                    let m = xng_mode_vdl2::to_message(&f, 136_975_000, -10.77, prov());
                    if let Some(b) = serialize(&m, Mode::Vdl2, "XX-TEST-VDL2", None) {
                        out.push(("dumpvdl2", String::from_utf8(b).unwrap()));
                        break 'vdl2;
                    }
                }
            }
        }

        // Aero-L: off-air JAERO 600 bps sample.
        let mut dec = xng_mode_aero::AeroChannelDecoder::new(48_000.0, 1_066.0).unwrap();
        let iq = iq_i16(&format!("{root}/crates/xng-mode-aero/tests/data/600bps_offair_12s.i16"), false);
        'aero: for chunk in iq.chunks(65_536) {
            for e in dec.process(chunk) {
                if e.acars.as_ref().is_some_and(|b| b.crc_ok) {
                    let m = xng_mode_aero::to_message(&e, 1_545_000_000, -20.0, prov());
                    if let Some(b) = serialize(&m, Mode::AeroL, "XX-TEST-IMSL", None) {
                        out.push(("jaero", String::from_utf8(b).unwrap()));
                        break 'aero;
                    }
                }
            }
        }

        // HFDL: logon confirm (fills the ICAO cache), then a downlink ACARS
        // and a performance-data report from that aircraft.
        use xng_mode_hfdl::pdu;
        let mut parser = pdu::PduParser::new();
        let logon = pdu::build_mpdu_uplink(7, 0xC7, &[pdu::build_lpdu_logon_confirm(0xA1B2C3, 0xC7)]);
        let block = xng_acars::block::build(
            '2', "N471XG", None, "H1", '4', Some("D11A"), Some("UA0042"), "#M1BPOSN37.5W122.1", false,
        );
        let acars = pdu::build_mpdu_downlink(7, 0xC7, &[pdu::build_lpdu_acars(&block)]);
        let mut perf = vec![0xFF, 0xD1];
        perf.extend_from_slice(b"UA0042");
        perf.resize(47, 0);
        perf[15] = 1; // version
        perf[16] = 2; // flight leg
        perf[17] = 7; // ground station
        let perf = pdu::build_mpdu_downlink(7, 0xC7, &[pdu::build_lpdu_hfnpdu(&perf)]);
        // A squitter from Shannon, and frequency data inside a logon resume.
        let squitter = pdu::build_spdu(7, 1069, 52);
        let rev = |x: u8| x.reverse_bits();
        let mut resume = vec![0x4F, rev(0x89), rev(0x64), rev(0x06), 0xFF, 0xD5];
        resume.extend_from_slice(b"ETD75F");
        resume.extend_from_slice(&[0x00, 0x00, 0x02, 0x00, 0x00]); // a position
        resume.extend_from_slice(&((9u16 * 3600 + 34 * 60 + 42) / 2).to_le_bytes());
        resume.extend_from_slice(&[3, 0b100, 0, 0b0101 << 4, 0, 0]);
        let fcs = xng_dsp::checksum::HDLC_FCS.checksum(&resume);
        resume.extend(fcs.to_le_bytes());
        let resume = pdu::build_mpdu_downlink(3, 0xFF, &[resume]);
        let mut events = parser.parse(&logon, 1800);
        events.extend(parser.parse(&acars, 1800));
        events.extend(parser.parse(&perf, 1800));
        events.extend(parser.parse(&squitter, 300));
        events.extend(parser.parse(&resume, 300));
        for e in &events {
            let m = xng_mode_hfdl::to_message(e, 8_927_000, -23.0, prov());
            if let Some(b) = serialize(&m, Mode::Hfdl, "XX-TEST-HFDL", None) {
                out.push(("dumphfdl", String::from_utf8(b).unwrap()));
            }
        }

        // Iridium: SBD-carried ACARS (mobile originated).
        let block = xng_acars::block::build(
            '2', "N767AX", None, "H1", '7', Some("D23A"), Some("AA0100"), "POSN12345", false,
        );
        let b = xng_acars::block::parse(&block).unwrap();
        let f = xng_mode_iridium::ira::IridiumFrame {
            kind: "sbd",
            details: serde_json::json!({ "momsn": 12, "type": "0076" }),
            acars: Some(b),
            raw_bits: Vec::new(),
        };
        let m = xng_mode_iridium::to_message(&f, 1_626_270_000, -41.0, prov());
        out.push(("iridium-toolkit", String::from_utf8(serialize(&m, Mode::Iridium, "XX-TEST-IRDM", None).unwrap()).unwrap()));

        // AIS: a class A position report and a static/voyage report.
        let mut msgs = Vec::new();
        for (sentence, payload, fill) in [
            ("!AIVDM,1,1,,B,15M67FC000G?ufbE`FepT@3n00Sa,0*5C", "15M67FC000G?ufbE`FepT@3n00Sa", 0),
            (
                "!AIVDM,1,1,,A,55P5TL01VIaAL@7WKO@mBplU@<PDhh000000001S;AJ::4A80?4i@E531@0000000000000,2*00",
                "55P5TL01VIaAL@7WKO@mBplU@<PDhh000000001S;AJ::4A80?4i@E531@0000000000000",
                2,
            ),
        ] {
            let mut bits = xng_mode_ais::nmea::payload_to_bits(payload);
            bits.truncate(bits.len() - fill);
            let t = bits[..6].iter().fold(0u8, |v, &b| (v << 1) | b);
            let mmsi = bits[8..38].iter().fold(0u32, |v, &b| (v << 1) | b as u32);
            let m = Message {
                mode: Mode::Ais,
                timestamp: chrono::Utc::now(),
                frequency_hz: 161_975_000,
                signal: xng_types::SignalQuality { rssi_db: Some(-12.0), ..Default::default() },
                decode: xng_types::DecodeQuality { crc_ok: true, ..Default::default() },
                body: xng_types::MessageBody::Ais {
                    nmea: vec![sentence.into()],
                    msg_type: Some(t),
                    mmsi: Some(mmsi),
                    details: xng_mode_ais::fields::decode(t, &bits),
                },
                raw: None,
                source: prov(),
            };
            msgs.push(crate::outputs::aiscatcher_json::format_aiscatcher(&m).unwrap());
        }
        let env = crate::outputs::aiscatcher_json::envelope("XX-TEST-AIS", None, msgs);
        out.push(("aiscatcher", env.to_string()));

        // Sonde: the rs1729/RS rs41.txt example frame (sonde K1930293, near Zagreb).
        const RS41_FRAME: &str = "8635f44093df1a602c87e0fa0521e8943d9cef4c7a67393f6d39fb546461f2111b6447ab79a746c80350cda5344157f8c0c12234f46902220f792816174b313933303239331a00000300000a00002f0007322ce53e31991abf12dada3eb68468c16755d51c7a2a15310216060245f302000d08a31607821e08bb210219060243f302000000000000000000000000000000220d7c1e0807d03cdc071fd81ddb19d70a8d0eb602b60cb518d40692ff00ff00ff001c277d59b8d83301ff0f881f0f38f4fe18b283038735ff000000003eb8ff4947201e6e3aff55415f13fc6e005440440cf100009e9f7406f85800832b631719d70010bebc172a8b00000000000000000000000000000000000000000000a48b7b15366181193ef05d07e1245b1be0f721f801f60804107b0b76110000000000000000000000000000000000ecc7";
        let bytes: Vec<u8> =
            (0..RS41_FRAME.len()).step_by(2).map(|i| u8::from_str_radix(&RS41_FRAME[i..i + 2], 16).unwrap()).collect();
        let d = xng_mode_sonde::decode_dewhitened(&bytes).unwrap();
        let m = xng_mode_sonde::to_message(&d, 403_000_000, -30.0, prov());
        out.push(("sonde", String::from_utf8(serialize(&m, Mode::Sonde, "XX-TEST-SONDE", None).unwrap()).unwrap()));

        if let Ok(dir) = std::env::var("XNG_WIRE_SAMPLES_DIR") {
            let mut files: HashMap<&str, String> = HashMap::new();
            for (feed, line) in &out {
                let f = files.entry(feed).or_default();
                f.push_str(line);
                f.push('\n');
            }
            for (feed, body) in files {
                std::fs::write(format!("{dir}/{feed}.jsonl"), body).unwrap();
            }
        }
        out
    }

    #[test]
    fn every_feed_serializes_real_decodes() {
        let samples = wire_samples();
        let count = |feed: &str| samples.iter().filter(|(f, _)| *f == feed).count();
        assert_eq!(count("dumpvdl2"), 1, "{samples:#?}");
        assert_eq!(count("jaero"), 1, "{samples:#?}");
        assert_eq!(
            count("dumphfdl"),
            5,
            "logon confirm, ACARS, performance data, squitter, frequency data: {samples:#?}"
        );
        assert_eq!(count("iridium-toolkit"), 1);
        assert_eq!(count("aiscatcher"), 1);
        assert_eq!(count("sonde"), 1);
        for (feed, line) in &samples {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            match *feed {
                "dumpvdl2" => assert_eq!(v["vdl2"]["station"], "XX-TEST-VDL2"),
                "dumphfdl" => {
                    assert_eq!(v["hfdl"]["station"], "XX-TEST-HFDL");
                    if v["hfdl"].get("spdu").is_some() {
                        assert_eq!(v["hfdl"]["spdu"]["src"]["id"], 7, "{v}");
                    } else if v["hfdl"]["lpdu"]["hfnpdu"]["type"]["id"] == 213 {
                        assert_eq!(v["hfdl"]["lpdu"]["ac_info"]["icao"], "896406", "{v}");
                    } else {
                        // A logon names the aircraft in the LPDU; for data
                        // the ICAO address a logon confirm gave is inside the
                        // aircraft entity, as in dumphfdl.
                        let l = &v["hfdl"]["lpdu"];
                        if l["type"]["id"] == 13 {
                            let icao = [&l["src"]["ac_info"], &l["dst"]["ac_info"]]
                                .into_iter()
                                .find_map(|a| a["icao"].as_str());
                            assert_eq!(icao, Some("A1B2C3"), "{v}");
                        }
                        // The feed keeps it at the LPDU level as before too.
                        assert_eq!(l["ac_info"]["icao"], "A1B2C3", "{v}");
                    }
                }
                "jaero" => {
                    assert_eq!(v["station"], "XX-TEST-IMSL");
                    let isu = &v["isu"];
                    let aes = if isu["src"]["type"] == "Aircraft Earth Station" { &isu["src"] } else { &isu["dst"] };
                    assert_eq!(aes["addr"].as_str().map(str::len), Some(6), "{v}");
                    assert!(v["isu"]["acars"]["reg"].is_string(), "{v}");
                    assert!(v["t"]["sec"].is_i64(), "{v}");
                }
                "iridium-toolkit" => assert_eq!(v["source"]["station_id"], "XX-TEST-IRDM"),
                "aiscatcher" => assert_eq!(v["msgs"].as_array().unwrap().len(), 2),
                "sonde" => {
                    // The radiosonde_auto_rx payload summary the sonde intake reads.
                    assert_eq!(v["type"], "PAYLOAD_SUMMARY");
                    assert_eq!(v["station"], "XX-TEST-SONDE");
                    assert_eq!(v["callsign"], "K1930293");
                    assert_eq!(v["model"], "RS41");
                    assert_eq!(v["frame"], 5910);
                    assert_eq!(v["sats"], 8);
                    assert_eq!(v["freq"], "403.000 MHz");
                    assert!((v["latitude"].as_f64().unwrap() - 46.050_263).abs() < 1e-5, "{v}");
                    assert!((v["altitude"].as_f64().unwrap() - 28_410.02).abs() < 0.1, "{v}");
                    // GPS week 1800, TOW 131874 s = 2014-07-07 12:37:54 GPS, 16 leap seconds then
                    // (xng uses today's 18, a 2 s offset only for frames before 2017).
                    assert_eq!(v["datetime"], "2014-07-07T12:37:36.000Z", "{v}");
                    assert_eq!(v["software_name"], "xng");
                }
                _ => unreachable!(),
            }
        }
    }

    // ---- Transports ----

    #[tokio::test]
    async fn tcp_feed_writes_lines_and_reconnects() {
        use tokio::io::AsyncBufReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let mut feed = TcpFeed::spawn(addr.clone());
        assert!(feed.send(b"{\"a\":1}".to_vec(), &addr));
        let (sock, _) = listener.accept().await.unwrap();
        let mut lines = tokio::io::BufReader::new(sock).lines();
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("{\"a\":1}"));
        // The ingest drops the connection; later lines arrive on a new one.
        drop(lines);
        let mut got = None;
        for i in 0..50 {
            feed.send(format!("{{\"b\":{i}}}").into_bytes(), &addr);
            if let Ok(Ok((sock, _))) =
                tokio::time::timeout(Duration::from_millis(200), listener.accept()).await
            {
                let mut lines = tokio::io::BufReader::new(sock).lines();
                got = tokio::time::timeout(Duration::from_secs(5), lines.next_line()).await.ok();
                break;
            }
        }
        let line = got.expect("reconnected").unwrap().unwrap();
        assert!(line.starts_with("{\"b\":"), "{line}");
    }

    #[tokio::test]
    async fn ais_batcher_posts_gzip_envelope() {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(sock.try_clone().unwrap());
            let (mut len, mut gzip, mut line) = (0usize, false, String::new());
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                let l = line.trim().to_ascii_lowercase();
                if l.is_empty() {
                    break;
                }
                if let Some(v) = l.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                gzip |= l == "content-encoding: gzip";
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK").unwrap();
            assert!(gzip);
            let mut json = String::new();
            flate2::read::GzDecoder::new(&body[..]).read_to_string(&mut json).unwrap();
            json
        });
        let b = AisBatcher::spawn(
            format!("http://{addr}/"),
            "XX-TEST-AIS".into(),
            Some("3f2b8c1e-7d4a-4c9e-9b1f-2a6e5d4c3b2a".into()),
        );
        b.tx.send(serde_json::json!({ "type": 1, "mmsi": 366053209 })).await.unwrap();
        let json = tokio::task::spawn_blocking(move || server.join().unwrap()).await.unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["stationid"], "XX-TEST-AIS");
        assert_eq!(v["station_uuid"], "3f2b8c1e-7d4a-4c9e-9b1f-2a6e5d4c3b2a");
        assert_eq!(v["msgs"][0]["mmsi"], 366053209);
    }

    #[test]
    fn station_uuid_goes_next_to_the_station_ident() {
        use serde_json::json;
        let u = "3f2b8c1e-7d4a-4c9e-9b1f-2a6e5d4c3b2a";
        let mut acars = json!({ "station_id": "XX" });
        stamp_station_uuid(&mut acars, Mode::AcarsPoa, u);
        assert_eq!(acars["station_uuid"], u);
        let mut vdl2 = json!({ "vdl2": { "station": "XX" } });
        stamp_station_uuid(&mut vdl2, Mode::Vdl2, u);
        assert_eq!(vdl2["vdl2"]["station_uuid"], u);
        let mut hfdl = json!({ "hfdl": { "station": "XX" } });
        stamp_station_uuid(&mut hfdl, Mode::Hfdl, u);
        assert_eq!(hfdl["hfdl"]["station_uuid"], u);
        let mut jaero = json!({ "station": "XX" });
        stamp_station_uuid(&mut jaero, Mode::AeroC, u);
        assert_eq!(jaero["station_uuid"], u);
        let mut iridium = json!({ "source": { "station_id": "XX" } });
        stamp_station_uuid(&mut iridium, Mode::Iridium, u);
        assert_eq!(iridium["source"]["station_uuid"], u);
        let mut sonde = json!({ "station": "XX" });
        stamp_station_uuid(&mut sonde, Mode::Sonde, u);
        assert_eq!(sonde["station_uuid"], u, "the sonde payload summary carries it next to `station`");
    }
}
