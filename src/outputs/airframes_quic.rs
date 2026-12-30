//! Airframes feed protocol uplink (ALPN `airframes-feed/1`): one QUIC
//! connection (TLS over TCP when UDP is blocked) to the Airframes feed
//! gateway, with one stream per feed.
//!
//! Every feed the per-mode router resolves (ACARS, VDL2, HFDL, Aero L/C,
//! Iridium, AIS; several of each) becomes its own stream on the one
//! connection, carrying the same native JSON the per-port ingests take. The
//! gateway measures each feed's health and the link's latency in both
//! directions, and can ask read-only diagnostics (`status`, `clock`, `net`).
//!
//! While the uplink is not connected (or a feed is refused) the router falls
//! back to the per-port UDP/TCP/HTTP feeds, so nothing is lost by turning it
//! on. Protocol: aggregation-server `gateway/docs/PROTOCOL.md`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::airband::atc_auth;
use crate::outputs::tls_trust::TrustMode;
use xng_types::Mode;

pub const ALPN: &[u8] = b"airframes-feed/1";
pub const DEFAULT_ENDPOINT: &str = "feed.airframes.io:5580";
const VERSION: u64 = 1;
const MAX_PAYLOAD: usize = 0xFFFF;
/// Largest message one DATA frame carries (fits in a TCP STREAM frame too).
pub const MAX_MESSAGE: usize = MAX_PAYLOAD - 8 - 6;

// Frame types.
const HELLO: u8 = 0x01;
const WELCOME: u8 = 0x02;
const OPEN: u8 = 0x03;
const OPENED: u8 = 0x04;
const CLOSE: u8 = 0x05;
const UPDATE: u8 = 0x06;
const STATS: u8 = 0x09;
const REAUTH: u8 = 0x0A;
const NOTICE: u8 = 0x0B;
const PING: u8 = 0x0E;
const PONG: u8 = 0x0F;
const DATA: u8 = 0x10;
const COMMAND: u8 = 0x11;
const RESULT: u8 = 0x12;
const LATENCY: u8 = 0x13;
const STREAM: u8 = 0x20;
const ERROR: u8 = 0x7F;

/// Commands this client answers (all read only).
const COMMANDS: &[&str] = &["status", "clock", "net"];

/// Messages queued per feed stream before new ones are dropped.
const FEED_QUEUE: usize = 2048;

/// Uplink settings.
#[derive(Clone, Debug)]
pub struct QuicSettings {
    /// `host:port` of the feed gateway.
    pub endpoint: String,
    /// `auto` (QUIC, then TLS over TCP after 2 QUIC failures), `quic` or `tcp`.
    pub transport: String,
    /// PEM file to trust instead of system roots (self-hosted/dev gateway).
    pub ca: Option<PathBuf>,
    /// Lab only: no certificate verification.
    pub insecure: bool,
    /// Sign-in file (`xng atc login`); its feeder id is the instance id.
    /// Without a saved sign-in the uplink connects anonymously.
    pub credentials: Option<PathBuf>,
    /// Added to the instance id so two xng processes on one host (each
    /// feeding different stations or modes) don't replace each other's
    /// session. Set from the routing table.
    pub instance_tag: String,
}

impl Default for QuicSettings {
    fn default() -> Self {
        Self {
            endpoint: DEFAULT_ENDPOINT.to_string(),
            transport: "auto".to_string(),
            ca: None,
            insecure: false,
            credentials: None,
            instance_tag: String::new(),
        }
    }
}

impl QuicSettings {
    /// Settings for an Airframes `transport` value, or `None` for the
    /// per-port feeds (`ports`). `quic` (the default): QUIC, then TLS over
    /// TCP when UDP is blocked, per port while the gateway is down;
    /// `quic-only`; `tls`: TLS over TCP only.
    pub fn for_transport(
        transport: Option<&str>,
        endpoint: Option<String>,
        ca: Option<PathBuf>,
        insecure: bool,
    ) -> anyhow::Result<Option<Self>> {
        let t = match transport.unwrap_or("quic") {
            "ports" => return Ok(None),
            "quic" | "" => "auto",
            "quic-only" => "quic",
            "tls" => "tcp",
            other => anyhow::bail!(
                "airframes transport must be ports, quic, quic-only or tls (got {other:?})"
            ),
        };
        anyhow::ensure!(
            !(insecure && ca.is_some()),
            "airframes: quic-ca and quic-insecure are mutually exclusive"
        );
        Ok(Some(Self {
            endpoint: endpoint.unwrap_or_else(|| DEFAULT_ENDPOINT.to_string()),
            transport: t.to_string(),
            ca,
            insecure,
            credentials: None,
            instance_tag: String::new(),
        }))
    }

    /// What would fail every connect, found now instead: an endpoint that
    /// is not `host:port` (a host name or a bracketed IPv6 address).
    pub fn validate(&self) -> anyhow::Result<()> {
        let shaped = self
            .endpoint
            .rsplit_once(':')
            .is_some_and(|(host, port)| {
                !host.is_empty()
                    && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '[' | ']' | ':'))
                    && port.parse::<u16>().is_ok_and(|p| p != 0)
            });
        anyhow::ensure!(shaped, "quic-endpoint must be host:port, got {:?}", self.endpoint);
        Ok(())
    }

    /// What would stop the uplink at start: a CA file it cannot read. The
    /// path is read as it stands, so relative paths must be resolved first.
    /// The insecure mode reads no file.
    pub fn validate_trust(&self) -> anyhow::Result<()> {
        if !self.insecure {
            Dialer::new(self)?;
        }
        Ok(())
    }
}

/// xng's own normalized message JSON, for modes without a native Airframes
/// ingest format: `{"v":1,"station_id":..,"message":<Message>}`.
pub const XNG_FORMAT: &str = "xng";

/// Set by `--airframes-drones` / `[outputs.airframes] drones = true`.
static FEED_DRONES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Let drone detections go to the gateway (see [`is_drone_mode`]). Off
/// unless the operator asks: a drone report says where a person nearby is
/// flying, and for Remote ID where the pilot stands.
pub fn set_feed_drones(on: bool) {
    FEED_DRONES.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether drone detections may go to the gateway.
pub fn feed_drones() -> bool {
    FEED_DRONES.load(std::sync::atomic::Ordering::Relaxed)
}

/// The modes whose whole output is drone detections. They are fed only
/// when the operator opts in. (`ble` and `ble5` are general Bluetooth and
/// are not counted here.)
pub fn is_drone_mode(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::RidWifi | Mode::RidBt | Mode::DjiDroneid | Mode::DroneLink | Mode::DroneRf | Mode::Fpv
    )
}

/// Whether a mode may go to the gateway at all. ADS-B and UAT never go to
/// Airframes (they belong on ADS-B networks) and airband audio goes to the
/// ATC ingest. Navaid monitoring (VOR, ILS) and time signals stay local
/// until Airframes has an ingest for them. Drone detections go only when
/// the operator has asked for it ([`set_feed_drones`]).
pub fn gateway_eligible(mode: Mode) -> bool {
    gateway_eligible_with(mode, feed_drones())
}

/// [`gateway_eligible`] for a given drone opt-in.
pub fn gateway_eligible_with(mode: Mode, drones: bool) -> bool {
    if is_drone_mode(mode) {
        return drones;
    }
    !matches!(
        mode,
        Mode::Adsb | Mode::Uat | Mode::Airband | Mode::Extern | Mode::Time | Mode::Vor | Mode::Ils
    )
}

/// The format to send a mode in given the gateway's list (see
/// [`Uplink::wire_format`]).
pub fn choose_format(mode: Mode, ingests: Option<&[(String, String)]>) -> Option<&'static str> {
    if !gateway_eligible(mode) {
        return None;
    }
    let native = format_for(mode);
    let Some(list) = ingests else { return native };
    let listed = |f: &str| list.iter().any(|(lf, lm)| lf == f && lm == mode.as_str());
    match native {
        Some(f) if listed(f) => Some(f),
        _ if listed(XNG_FORMAT) => Some(XNG_FORMAT),
        _ => None,
    }
}

/// The payload of an `xng` format DATA frame: the whole message, plus the
/// carrier link wrapper that the message JSON leaves out (`AcarsCore.link`:
/// VDL2 AVLC addresses and control, HFDL MPDU/LPDU addressing, Aero AES/GES
/// ids and channel, Iridium SBD header), so no link metadata is lost compared
/// with the native formats.
pub fn xng_payload(msg: &xng_types::Message, station_id: &str) -> Option<Vec<u8>> {
    let mut v = json!({ "v": 1, "station_id": station_id, "message": msg });
    if let xng_types::MessageBody::Acars(core) = &msg.body {
        if let Some(link) = &core.link {
            v["link"] = link.clone();
        }
    }
    serde_json::to_vec(&v).ok()
}

/// The native wire format name for a mode, or `None` when that mode has no
/// native Airframes ingest format (it can still go as [`XNG_FORMAT`] when
/// the gateway lists it).
pub fn format_for(mode: Mode) -> Option<&'static str> {
    match mode {
        Mode::AcarsPoa => Some("acarsdec"),
        Mode::Vdl2 => Some("dumpvdl2"),
        Mode::Hfdl => Some("dumphfdl"),
        Mode::AeroL => Some("jaero-l"),
        Mode::AeroC => Some("jaero-c"),
        Mode::Iridium => Some("iridium-toolkit"),
        Mode::Ais => Some("aiscatcher"),
        // radiosonde_auto_rx payload summary, as UDP 5573 takes it; relayed
        // to the sonde importer.
        Mode::Sonde => Some("payload-summary"),
        _ => None,
    }
}

// ---- framing ----

fn frame(t: u8, payload: &[u8]) -> Vec<u8> {
    let n = payload.len().min(MAX_PAYLOAD);
    let mut b = Vec::with_capacity(4 + n);
    b.extend_from_slice(&[t, (n >> 16) as u8, (n >> 8) as u8, n as u8]);
    b.extend_from_slice(&payload[..n]);
    b
}

fn stream_frame(id: u16, t: u8, payload: &[u8]) -> Vec<u8> {
    let mut inner = id.to_be_bytes().to_vec();
    inner.extend_from_slice(&frame(t, payload));
    frame(STREAM, &inner)
}

fn data_payload(capture_us: u64, msg: &[u8]) -> Vec<u8> {
    let mut p = capture_us.to_be_bytes().to_vec();
    p.extend_from_slice(msg);
    p
}

async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> std::io::Result<(u8, Vec<u8>)> {
    let mut h = [0u8; 4];
    r.read_exact(&mut h).await?;
    let n = (h[1] as usize) << 16 | (h[2] as usize) << 8 | h[3] as usize;
    if n > MAX_PAYLOAD {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut p = vec![0u8; n];
    r.read_exact(&mut p).await?;
    Ok((h[0], p))
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

/// PONG for a PING: t1 echoed, t2 when it arrived, t3 now.
fn pong(ping: &[u8], t2: u64) -> Vec<u8> {
    let mut p = Vec::with_capacity(24);
    p.extend_from_slice(ping.get(..8).unwrap_or(&[0; 8]));
    p.extend_from_slice(&t2.to_be_bytes());
    p.extend_from_slice(&now_us().to_be_bytes());
    p
}

/// Whether the system clock is synchronized, for one-way latency. Linux:
/// `timedatectl`; elsewhere unknown. Blocking: run off the async workers.
fn read_clock_state() -> Value {
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = std::process::Command::new("timedatectl")
            .args(["show", "-p", "NTPSynchronized", "--value"])
            .output()
        {
            if out.status.success() {
                let synced = String::from_utf8_lossy(&out.stdout).trim() == "yes";
                return json!({ "source": "ntp", "synced": synced });
            }
        }
    }
    unknown_clock()
}

fn unknown_clock() -> Value {
    json!({ "source": "unknown", "synced": false })
}

/// Refreshes the cached clock state now and every 5 minutes, each check
/// bounded, so neither HELLO nor STATS waits on a slow `timedatectl`.
fn spawn_clock_watch(shared: Arc<Shared>) {
    tokio::spawn(async move {
        loop {
            let check = tokio::task::spawn_blocking(read_clock_state);
            if let Ok(Ok(v)) = tokio::time::timeout(Duration::from_secs(5), check).await {
                *shared.clock.lock().unwrap() = v;
            }
            // Ends with the last Uplink handle.
            if Arc::strong_count(&shared) <= 1 {
                return;
            }
            tokio::time::sleep(Duration::from_secs(300)).await;
        }
    });
}

// ---- public handle ----

/// Feed state: waiting for OPENED, accepted, or refused (use the per-port
/// path for it).
const PENDING: u8 = 0;
const OPEN_OK: u8 = 1;
const REFUSED: u8 = 2;

/// Messages a gateway-only feed holds while the gateway decides on it.
const HOLD_MAX: usize = 256;
/// How long opening one feed may take before it is given up (and retried).
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

/// What one feed carries.
#[derive(Clone, Debug)]
pub struct FeedSpec {
    pub key: String,
    pub mode: Mode,
    /// From [`Uplink::wire_format`].
    pub format: &'static str,
    pub station_ident: String,
    pub station_uuid: Option<String>,
    pub sdr_id: Option<String>,
    /// The decoder that produced the feed's messages: xng, or the external
    /// decoder `xng extern` wraps. Airframes counts messages by it.
    pub decoder: (String, String),
}

/// A feed this process runs, before the gateway says which format it takes
/// (see [`Uplink::declare`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declared {
    pub key: String,
    pub mode: Mode,
    pub station_ident: String,
    pub station_uuid: Option<String>,
    pub sdr_id: Option<String>,
    pub decoder: (String, String),
}

fn offers_telemetry(ingests: Option<&[(String, String)]>) -> bool {
    ingests.is_some_and(|list| list.iter().any(|(f, m)| f == XNG_FORMAT && m == "iridium"))
}

impl Declared {
    // ACARS and telemetry share a receiver identity but have separate
    // formats and stream keys. Refresh both on UUID correction/reconnect.
    fn specs(&self, ingests: Option<&[(String, String)]>) -> Vec<FeedSpec> {
        let mut specs = Vec::new();
        if let Some(format) = choose_format(self.mode, ingests) {
            if self.mode != Mode::Iridium || format != XNG_FORMAT {
                specs.push(self.spec(format));
            }
        }
        if self.mode == Mode::Iridium && offers_telemetry(ingests) {
            let mut spec = self.spec(XNG_FORMAT);
            spec.key.push_str(":telemetry");
            specs.push(spec);
        }
        specs
    }

    fn spec(&self, format: &'static str) -> FeedSpec {
        FeedSpec {
            key: self.key.clone(),
            mode: self.mode,
            format,
            station_ident: self.station_ident.clone(),
            station_uuid: self.station_uuid.clone(),
            sdr_id: self.sdr_id.clone(),
            decoder: self.decoder.clone(),
        }
    }
}

/// A request to open a feed (the session opens it; messages go straight to
/// the feed's writer).
struct Item {
    spec: FeedSpec,
}

/// A feed's frame queue and, on TCP, its stream id.
type FeedWriter = (mpsc::Sender<Vec<u8>>, Option<u16>);

/// One feed, shared by `send` (which writes its messages) and the session
/// (which opens it and reads OPENED).
struct Feed {
    spec: FeedSpec,
    /// The station the feed is for (ident, UUID) as last given: station
    /// registration can correct the UUID after the feed opened.
    station: Mutex<(String, Option<String>)>,
    /// The station the gateway was last told (in OPEN or a queued UPDATE).
    /// Where it differs from `station`, an UPDATE is still owed.
    told: Mutex<(String, Option<String>)>,
    state: AtomicU8,
    /// What the gateway answered in OPENED.
    answer: Mutex<Answer>,
    /// The feed's frames: its own QUIC stream, or the TCP connection with
    /// the feed's stream id. Set once the OPEN is sent.
    writer: Mutex<Option<FeedWriter>>,
    /// DATA payloads of a gateway-only feed received before OPENED (there
    /// is no per-port path to hand them to meanwhile).
    held: Mutex<Vec<Vec<u8>>>,
    decoded: AtomicU64,
    sent: AtomicU64,
    dropped: AtomicU64,
    last_us: AtomicU64,
}

/// The gateway's OPENED for a feed.
#[derive(Clone, Debug, Default)]
struct Answer {
    /// The gateway's id for the feed (the same across reconnects).
    feed_id: Option<String>,
    /// Refusal code and message.
    refused: Option<(String, String)>,
    /// Whose station the gateway says this is, from a gateway that checks
    /// (`owned`, `claimed`, `unowned`, `other_account`, `anonymous`).
    ownership: Option<String>,
    opened_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl Feed {
    fn new(spec: FeedSpec) -> Self {
        Self {
            station: Mutex::new((spec.station_ident.clone(), spec.station_uuid.clone())),
            told: Mutex::new((spec.station_ident.clone(), spec.station_uuid.clone())),
            spec,
            answer: Mutex::new(Answer::default()),
            state: AtomicU8::new(PENDING),
            writer: Mutex::new(None),
            held: Mutex::new(Vec::new()),
            decoded: AtomicU64::new(0),
            sent: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            last_us: AtomicU64::new(0),
        }
    }

    /// Hands one DATA payload to the writer. Err(closed): the writer is gone.
    fn write(&self, payload: &[u8]) -> Result<bool, ()> {
        let w = self.writer.lock().unwrap();
        let Some((tx, tcp_id)) = w.as_ref() else { return Ok(false) };
        let fr = match tcp_id {
            Some(id) => stream_frame(*id, DATA, payload),
            None => frame(DATA, payload),
        };
        match tx.try_send(fr) {
            Ok(()) => {
                self.sent.fetch_add(1, Ordering::Relaxed);
                Ok(true)
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                Ok(false)
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(()),
        }
    }

    /// One frame for this feed's stream, or `None` before its OPEN is sent.
    fn framed(&self, t: u8, body: &Value) -> Option<(mpsc::Sender<Vec<u8>>, Vec<u8>)> {
        let w = self.writer.lock().unwrap();
        let (tx, tcp_id) = w.as_ref()?;
        let body = body.to_string();
        let fr = match tcp_id {
            Some(id) => stream_frame(*id, t, body.as_bytes()),
            None => frame(t, body.as_bytes()),
        };
        Some((tx.clone(), fr))
    }

    /// Tells the gateway why the feed ends (it records a bare end of
    /// stream as `finished`). Queued behind the feed's messages. A full
    /// queue is waited for in a task of its own, which holds the writer
    /// open until CLOSE is queued; `Uplink::finish` bounds the whole wait.
    fn close(&self, reason: &str) {
        if let Some((tx, fr)) = self.framed(CLOSE, &json!({ "reason": reason })) {
            if let Err(mpsc::error::TrySendError::Full(fr)) = tx.try_send(fr) {
                tokio::spawn(async move {
                    let _ = tx.send(fr).await;
                });
            }
        }
    }

    /// The feed is for this station now. An open feed tells the gateway
    /// (UPDATE); one whose OPEN is not sent yet opens with it.
    fn restation(&self, ident: &str, uuid: Option<&str>) {
        {
            let mut st = self.station.lock().unwrap();
            if st.0 != ident || st.1.as_deref() != uuid {
                *st = (ident.to_string(), uuid.map(str::to_string));
            }
        }
        self.sync_station();
    }

    /// Queues the UPDATE the gateway is owed, if any. A full queue (or no
    /// writer yet) leaves it owed, so the next declaration (every 30 s)
    /// and the end of OPEN try again.
    fn sync_station(&self) {
        let want = self.station.lock().unwrap().clone();
        let mut told = self.told.lock().unwrap();
        if *told == want {
            return;
        }
        let Some((tx, fr)) = self.framed(UPDATE, &json!({ "station_ident": want.0, "station_uuid": want.1 })) else {
            return;
        };
        if tx.try_send(fr).is_ok() {
            *told = want;
        }
    }

    /// The feed's STATS entry: its counts and how its receiver is doing.
    /// A feed with no radio behind it (a file, `xng extern`) says nothing
    /// about one.
    fn stats(&self, key: &str) -> Value {
        let mut v = self.json(key);
        let health = self.spec.sdr_id.as_deref().and_then(crate::radio_stats::health);
        if let Some(h) = health {
            for (k, val) in receiver_stats(&h).as_object().cloned().unwrap_or_default() {
                v[k] = val;
            }
        }
        v
    }

    fn json(&self, key: &str) -> Value {
        json!({
            "key": key,
            "decoded": self.decoded.load(Ordering::Relaxed),
            "sent": self.sent.load(Ordering::Relaxed),
            "dropped": self.dropped.load(Ordering::Relaxed),
            "last_decode_us": self.last_us.load(Ordering::Relaxed),
            "open": self.state.load(Ordering::Relaxed) == OPEN_OK,
        })
    }
}

/// Latest link measurement from the gateway.
#[derive(Clone, Debug, Default)]
pub struct LinkStatus {
    pub connected: bool,
    pub transport: &'static str,
    pub session_id: String,
    pub rtt_ms: Option<f64>,
    pub up_ms: Option<f64>,
    pub down_ms: Option<f64>,
    pub trusted: bool,
    pub reconnects: u64,
    /// The Airframes account the gateway linked this connection to (id,
    /// username), or `None` for an anonymous one.
    pub account: Option<(String, String)>,
    pub connected_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Why the previous connection ended (or the last attempt failed).
    pub last_disconnect: String,
}

/// What [`Uplink::send`] did with a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    /// The feed's writer took it, or the feed holds it until the gateway opens it.
    Taken,
    /// Not now; a later try may take it.
    Retry,
    /// Not through the gateway: send it the per-port way, or drop it.
    Refused,
}

/// Handle to the uplink task.
pub struct Uplink {
    tx: mpsc::Sender<Item>,
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

struct Shared {
    connected: AtomicBool,
    /// Feed key -> feed, so `send` writes to it or falls back.
    feeds: Mutex<HashMap<String, Arc<Feed>>>,
    link: Mutex<LinkStatus>,
    /// (format, mode) pairs the gateway listed in WELCOME; `None` before the
    /// first WELCOME or from a gateway that does not list them.
    ingests: Mutex<Option<Vec<(String, String)>>>,
    /// Latest clock check (see [`spawn_clock_watch`]).
    clock: Mutex<Value>,
    /// The feeds this process runs, opened as soon as the gateway is
    /// connected (see [`Uplink::declare`]).
    declared: Mutex<Vec<Declared>>,
    endpoint: String,
    started: Instant,
    /// QUIC feed stream writers, awaited at shutdown so what they queued is
    /// sent (and acknowledged) before the connection closes.
    writers: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// The input is over: do not spend time on QUIC attempts when TLS over
    /// TCP is the fallback (see [`Uplink::input_ended`]).
    input_ended: AtomicBool,
    /// Wakes a QUIC dial that is under way when the input ends.
    ended: tokio::sync::Notify,
}

impl Shared {
    /// Forgets `feed` if it is still the current one for `key` (a later
    /// replacement stays).
    fn forget(&self, key: &str, feed: &Arc<Feed>) {
        let mut feeds = self.feeds.lock().unwrap();
        if feeds.get(key).is_some_and(|f| Arc::ptr_eq(f, feed)) {
            feeds.remove(key);
        }
    }

    fn clock(&self) -> Value {
        self.clock.lock().unwrap().clone()
    }
}

impl Uplink {
    /// Start the uplink task.
    pub fn spawn(settings: QuicSettings) -> Self {
        let (tx, rx) = mpsc::channel(1024);
        let shared = Arc::new(Shared {
            connected: AtomicBool::new(false),
            feeds: Mutex::new(HashMap::new()),
            link: Mutex::new(LinkStatus::default()),
            ingests: Mutex::new(None),
            clock: Mutex::new(unknown_clock()),
            declared: Mutex::new(Vec::new()),
            endpoint: settings.endpoint.clone(),
            started: Instant::now(),
            writers: Mutex::new(Vec::new()),
            input_ended: AtomicBool::new(false),
            ended: tokio::sync::Notify::new(),
        });
        *current().lock().unwrap() = Arc::downgrade(&shared);
        spawn_clock_watch(shared.clone());
        let task = tokio::spawn(run(settings, rx, shared.clone()));
        Self { tx, shared, task }
    }

    /// Ends the uplink: the feed streams send what they queued, then the
    /// connection closes. Gives up (and drops the rest) at `deadline`.
    pub async fn finish(self, deadline: tokio::time::Instant) {
        let Self { tx, task, .. } = self;
        drop(tx);
        let mut task = task;
        if tokio::time::timeout_at(deadline, &mut task).await.is_err() {
            task.abort();
            tracing::warn!("airframes quic: feed gateway uplink not drained at shutdown");
        }
    }

    /// Whether the gateway is connected, so that [`Uplink::send`] can take a
    /// message.
    pub fn connected(&self) -> bool {
        self.shared.connected.load(Ordering::Relaxed)
    }

    /// The input has ended and messages still wait for the gateway. With the
    /// default transport (QUIC, then TLS over TCP after two failures) the
    /// next attempt goes straight to TLS, which a network that blocks UDP
    /// would otherwise reach only after two QUIC timeouts. A QUIC dial that
    /// is under way is given up for it.
    pub fn input_ended(&self) {
        self.shared.input_ended.store(true, Ordering::Relaxed);
        self.shared.ended.notify_one();
    }

    /// Whether the feed for `key` can take a message now: it does not exist
    /// yet (the first message creates it), or holds and queues less than it
    /// can. A caller with many messages sends while this is true.
    pub fn has_room(&self, key: &str) -> bool {
        let Some(feed) = self.shared.feeds.lock().unwrap().get(key).cloned() else { return true };
        match feed.state.load(Ordering::Relaxed) {
            OPEN_OK => feed.writer.lock().unwrap().as_ref().is_none_or(|(tx, _)| tx.capacity() > 0),
            PENDING => feed.held.lock().unwrap().len() < HOLD_MAX,
            _ => true,
        }
    }

    /// Writes one message to its feed. [`Sent::Taken`] once the feed's writer
    /// took it (or, with `hold`, the feed holds it until the gateway opens
    /// it). Otherwise the caller decides: [`Sent::Refused`] is for the
    /// per-port way (feed not offered, refused, or the message too big);
    /// [`Sent::Retry`] is a message that may well be taken a moment later (not
    /// connected, the writer's queue full or its stream ended, the hold full).
    ///
    /// `hold` is for gateway-only modes, which have no per-port path: their
    /// first messages wait (up to [`HOLD_MAX`]) for the gateway to accept
    /// the feed instead of being dropped.
    pub fn send(&self, spec: &FeedSpec, capture_us: u64, msg: Vec<u8>, hold: bool) -> Sent {
        if msg.len() > MAX_MESSAGE {
            return Sent::Refused;
        }
        if !self.shared.connected.load(Ordering::Relaxed) {
            return Sent::Retry;
        }
        let feed = {
            let mut feeds = self.shared.feeds.lock().unwrap();
            match feeds.get(&spec.key) {
                Some(f) => f.clone(),
                None => {
                    let f = Arc::new(Feed::new(spec.clone()));
                    match self.tx.try_send(Item { spec: spec.clone() }) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => return Sent::Retry,
                        Err(mpsc::error::TrySendError::Closed(_)) => return Sent::Refused,
                    }
                    feeds.insert(spec.key.clone(), f.clone());
                    f
                }
            }
        };
        feed.decoded.fetch_add(1, Ordering::Relaxed);
        feed.last_us.store(capture_us, Ordering::Relaxed);
        let sent = self.offer(spec, &feed, &data_payload(capture_us, &msg), hold);
        if sent == Sent::Retry {
            // Offered again later: it is decoded once.
            feed.decoded.fetch_sub(1, Ordering::Relaxed);
        }
        sent
    }

    fn offer(&self, spec: &FeedSpec, feed: &Arc<Feed>, payload: &[u8], hold: bool) -> Sent {
        match feed.state.load(Ordering::Relaxed) {
            OPEN_OK => self.write_open(spec, feed, payload),
            PENDING if hold => {
                let mut held = feed.held.lock().unwrap();
                // OPENED may have arrived meanwhile (it flushes under this lock).
                if feed.state.load(Ordering::Relaxed) == OPEN_OK {
                    drop(held);
                    return self.write_open(spec, feed, payload);
                }
                if held.len() >= HOLD_MAX {
                    feed.dropped.fetch_add(1, Ordering::Relaxed);
                    return Sent::Retry;
                }
                held.push(payload.to_vec());
                Sent::Taken
            }
            _ => Sent::Refused,
        }
    }

    fn write_open(&self, spec: &FeedSpec, feed: &Arc<Feed>, payload: &[u8]) -> Sent {
        match feed.write(payload) {
            Ok(true) => Sent::Taken,
            // The queue is full (the link's own frames share it).
            Ok(false) => Sent::Retry,
            Err(()) => {
                // Its stream ended: forget it, so the next message reopens it.
                self.shared.forget(&spec.key, feed);
                Sent::Retry
            }
        }
    }

    /// Names the feeds this process runs, so each is opened as soon as the
    /// gateway is connected instead of with its first message. Airframes
    /// then sees a feed that is connected and quiet (or whose receiver has
    /// a problem) apart from one that is not running at all. Replaces the
    /// previous list; feeds no longer named stay open until they end.
    pub fn declare(&self, feeds: Vec<Declared>) {
        *self.shared.declared.lock().unwrap() = feeds.clone();
        if !self.shared.connected.load(Ordering::Relaxed) {
            return; // opened by the session once connected
        }
        let ingests = self.ingests();
        for spec in feeds.iter().flat_map(|d| d.specs(ingests.as_deref())) {
            let mut map = self.shared.feeds.lock().unwrap();
            if let Some(f) = map.get(&spec.key) {
                f.restation(&spec.station_ident, spec.station_uuid.as_deref());
                continue;
            }
            if self.tx.try_send(Item { spec: spec.clone() }).is_ok() {
                map.insert(spec.key.clone(), Arc::new(Feed::new(spec)));
            }
        }
    }

    /// The format to send a mode in, from what the gateway lists: its native
    /// format, else the xng format, else `None` (the gateway does not take
    /// it; use the other outputs). A gateway that lists nothing takes the
    /// native formats.
    pub fn wire_format(&self, mode: Mode) -> Option<&'static str> {
        choose_format(mode, self.shared.ingests.lock().unwrap().as_deref())
    }

    /// Iridium telemetry needs an explicit advertisement, even when the
    /// native toolkit feed for the same receiver is already open.
    pub fn takes_iridium_telemetry(&self) -> bool {
        offers_telemetry(self.shared.ingests.lock().unwrap().as_deref())
    }

    /// The (format, mode) pairs the gateway last listed.
    pub fn ingests(&self) -> Option<Vec<(String, String)>> {
        self.shared.ingests.lock().unwrap().clone()
    }

    /// The latest link status.
    pub fn status(&self) -> LinkStatus {
        self.shared.link.lock().unwrap().clone()
    }
}

// ---- local status ----

/// The running uplink, for the dashboard and metrics.
fn current() -> &'static Mutex<std::sync::Weak<Shared>> {
    static C: std::sync::OnceLock<Mutex<std::sync::Weak<Shared>>> = std::sync::OnceLock::new();
    C.get_or_init(|| Mutex::new(std::sync::Weak::new()))
}

fn feed_state(f: &Feed, connected: bool) -> &'static str {
    match f.state.load(Ordering::Relaxed) {
        _ if !connected => "disconnected",
        OPEN_OK => "open",
        REFUSED => "refused",
        _ => "opening",
    }
}

impl Shared {
    /// The connection and every feed, as `/api/airframes` serves it.
    fn status(&self) -> Value {
        let link = self.link.lock().unwrap().clone();
        let feeds = self.feeds.lock().unwrap().clone();
        let mut list: Vec<Value> = feeds
            .iter()
            .map(|(key, f)| {
                let a = f.answer.lock().unwrap().clone();
                let mut v = f.stats(key);
                v["state"] = json!(feed_state(f, link.connected));
                v["mode"] = json!(f.spec.mode.as_str());
                v["format"] = json!(f.spec.format);
                let station = f.station.lock().unwrap().clone();
                v["station_ident"] = json!(station.0);
                v["station_uuid"] = json!(station.1);
                v["feed_id"] = json!(a.feed_id);
                v["opened_at"] = json!(a.opened_at);
                v["ownership"] = json!(a.ownership);
                if let Some((code, message)) = a.refused {
                    v["refused"] = json!({ "code": code, "message": message });
                }
                v
            })
            .collect();
        // Feeds this process runs that are not on the connection (it is
        // down, or the gateway does not take their mode).
        let ingests = self.ingests.lock().unwrap().clone();
        for d in self.declared.lock().unwrap().iter() {
            let specs = d.specs(ingests.as_deref());
            if specs.is_empty() && !feeds.contains_key(&d.key) {
                list.push(json!({
                    "key": d.key,
                    "state": if link.connected { "not_taken" } else { "disconnected" },
                    "mode": d.mode.as_str(),
                    "station_ident": d.station_ident,
                    "station_uuid": d.station_uuid,
                }));
            }
            // A forgotten stream is retried on the next declaration. Keep
            // the missing format visible even if its sibling is still open.
            for spec in specs.iter().filter(|s| !feeds.contains_key(&s.key)) {
                list.push(json!({
                    "key": spec.key, "format": spec.format,
                    "state": if link.connected { "opening" } else { "disconnected" },
                    "mode": d.mode.as_str(),
                    "station_ident": d.station_ident,
                    "station_uuid": d.station_uuid,
                }));
            }
        }
        list.sort_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
        json!({
            "enabled": true,
            "endpoint": self.endpoint,
            "connected": link.connected,
            "transport": if link.connected { Some(link.transport) } else { None },
            "session_id": if link.connected { Some(link.session_id.clone()) } else { None },
            "connected_at": link.connected_at.filter(|_| link.connected),
            "account": link.account.as_ref().map(|(id, name)| json!({ "id": id, "username": name })),
            "reconnects": link.reconnects,
            "last_disconnect": link.last_disconnect,
            "rtt_ms": link.rtt_ms,
            "up_ms": link.up_ms,
            "down_ms": link.down_ms,
            "feeds": list,
        })
    }
}

/// The feed gateway connection and its feeds, for `/api/airframes`:
/// whether it is connected, as which account, and each feed's state
/// (`open`, `opening`, `refused`, `not_taken`, `disconnected`), counts and
/// receiver health. `{"enabled":false}` when this process has no uplink.
pub fn status_json() -> String {
    let shared = current().lock().unwrap().upgrade();
    match shared {
        Some(s) => s.status().to_string(),
        None => json!({ "enabled": false }).to_string(),
    }
}

/// `xng_airframes_gateway_*` Prometheus families.
pub fn render_metrics(out: &mut String) {
    let Some(s) = current().lock().unwrap().upgrade() else { return };
    let connected = s.connected.load(Ordering::Relaxed);
    out.push_str("# HELP xng_airframes_gateway_connected Whether the Airframes feed gateway connection is up.\n# TYPE xng_airframes_gateway_connected gauge\n");
    out.push_str(&format!("xng_airframes_gateway_connected {}\n", connected as u8));
    out.push_str("# HELP xng_airframes_gateway_reconnects_total Reconnections to the feed gateway.\n# TYPE xng_airframes_gateway_reconnects_total counter\n");
    out.push_str(&format!("xng_airframes_gateway_reconnects_total {}\n", s.link.lock().unwrap().reconnects));
    let mut by_state: std::collections::BTreeMap<&'static str, u64> = Default::default();
    for f in s.feeds.lock().unwrap().values() {
        *by_state.entry(feed_state(f, connected)).or_insert(0) += 1;
    }
    out.push_str("# HELP xng_airframes_gateway_feeds Feeds on the feed gateway connection, by state.\n# TYPE xng_airframes_gateway_feeds gauge\n");
    for (state, n) in by_state {
        out.push_str(&format!("xng_airframes_gateway_feeds{{state=\"{state}\"}} {n}\n"));
    }
}

// ---- connection ----

/// Where control and feed frames go on a connection.
enum Link {
    Quic {
        conn: quinn::Connection,
        ctrl: mpsc::Sender<Vec<u8>>,
    },
    Tcp {
        out: mpsc::Sender<Vec<u8>>,
        next_id: u16,
        /// The connection's reader, stopped on close (a peer that never
        /// closes would otherwise keep it, and the socket, forever).
        reader: tokio::task::AbortHandle,
        /// The connection's writer, which ends once every sender is dropped.
        writer: Option<tokio::task::JoinHandle<()>>,
    },
}

struct Dialer {
    host: String,
    addr: String,
    tls: Arc<rustls::ClientConfig>,
    quic: quinn::ClientConfig,
}

impl Dialer {
    fn new(s: &QuicSettings) -> anyhow::Result<Self> {
        let trust = if s.insecure {
            TrustMode::Insecure
        } else if let Some(ca) = &s.ca {
            TrustMode::CaFile(ca.clone())
        } else {
            TrustMode::SystemRoots
        };
        let crypto = crate::outputs::tls_trust::client_crypto(
            &trust,
            ALPN,
            "airframes quic (--airframes-quic-ca / --airframes-quic-insecure)",
        )?;
        let host = s
            .endpoint
            .rsplit_once(':')
            .map(|(h, _)| h)
            .unwrap_or(&s.endpoint);
        let host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        let mut qc = quinn::ClientConfig::new(Arc::new(
            quinn::crypto::rustls::QuicClientConfig::try_from(crypto.clone())?,
        ));
        let mut tc = quinn::TransportConfig::default();
        // Keepalives hold NAT bindings open on quiet feeds.
        tc.keep_alive_interval(Some(Duration::from_secs(10)));
        tc.max_idle_timeout(Some(Duration::from_secs(60).try_into()?));
        qc.transport_config(Arc::new(tc));
        Ok(Self {
            host,
            addr: s.endpoint.clone(),
            tls: Arc::new(crypto),
            quic: qc,
        })
    }
}

/// Frames read from the control stream (or the TCP connection).
type Incoming = mpsc::Receiver<(u8, Vec<u8>)>;

fn spawn_reader<R: AsyncRead + Unpin + Send + 'static>(
    mut r: R,
) -> (Incoming, tokio::task::AbortHandle) {
    let (tx, rx) = mpsc::channel(256);
    let task = tokio::spawn(async move {
        while let Ok(f) = read_frame(&mut r).await {
            if tx.send(f).await.is_err() {
                break;
            }
        }
    });
    (rx, task.abort_handle())
}

fn spawn_writer<W: AsyncWrite + Unpin + Send + 'static>(
    w: W,
    cap: usize,
) -> mpsc::Sender<Vec<u8>> {
    spawn_writer_task(w, cap).0
}

/// [`spawn_writer`] with the writer task, which ends once every sender is
/// dropped and the queue is written.
fn spawn_writer_task<W: AsyncWrite + Unpin + Send + 'static>(
    mut w: W,
    cap: usize,
) -> (mpsc::Sender<Vec<u8>>, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(cap);
    let task = tokio::spawn(async move {
        while let Some(b) = rx.recv().await {
            if w.write_all(&b).await.is_err() {
                break;
            }
        }
        let _ = w.shutdown().await;
    });
    (tx, task)
}

/// A feed's QUIC stream writer. Once every sender is dropped it finishes
/// the stream and waits (bounded) for the gateway to acknowledge it, so a
/// clean shutdown does not abandon queued messages.
fn spawn_feed_writer(
    mut send: quinn::SendStream,
    cap: usize,
    writers: &Mutex<Vec<tokio::task::JoinHandle<()>>>,
) -> mpsc::Sender<Vec<u8>> {
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(cap);
    let task = tokio::spawn(async move {
        while let Some(b) = rx.recv().await {
            if send.write_all(&b).await.is_err() {
                return;
            }
        }
        if send.finish().is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;
        }
    });
    let mut w = writers.lock().unwrap();
    w.retain(|t| !t.is_finished());
    w.push(task);
    tx
}

/// Connects to the gateway, trying each address the name resolves to (an
/// unreachable IPv6 address must not hide a working IPv4 one) within one
/// overall deadline. Certificates are checked against the host name.
async fn dial(d: &Dialer, quic: bool) -> anyhow::Result<(Link, Incoming)> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host(&d.addr).await?.collect();
    anyhow::ensure!(!addrs.is_empty(), "cannot resolve {}", d.addr);
    let mut last = None;
    for addr in addrs {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        match tokio::time::timeout(left, dial_addr(d, quic, addr)).await {
            Ok(Ok(l)) => return Ok(l),
            Ok(Err(e)) => last = Some(e.context(addr.to_string())),
            Err(_) => last = Some(anyhow::anyhow!("{addr}: timed out")),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("connect to {} timed out", d.addr)))
}

async fn dial_addr(
    d: &Dialer,
    quic: bool,
    addr: std::net::SocketAddr,
) -> anyhow::Result<(Link, Incoming)> {
    if quic {
        let bind: std::net::SocketAddr = if addr.is_ipv6() {
            "[::]:0".parse()?
        } else {
            "0.0.0.0:0".parse()?
        };
        let mut ep = quinn::Endpoint::client(bind)?;
        ep.set_default_client_config(d.quic.clone());
        let conn = tokio::time::timeout(Duration::from_secs(8), ep.connect(addr, &d.host)?)
            .await
            .map_err(|_| anyhow::anyhow!("QUIC handshake timed out (UDP blocked?)"))??;
        let (send, recv) = conn.open_bi().await?;
        let (rx, _) = spawn_reader(recv);
        let ctrl = spawn_writer(send, 256);
        Ok((Link::Quic { conn, ctrl }, rx))
    } else {
        let tcp = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::net::TcpStream::connect(addr),
        )
        .await
        .map_err(|_| anyhow::anyhow!("TCP connect timed out"))??;
        tcp.set_nodelay(true)?;
        let name = rustls::pki_types::ServerName::try_from(d.host.clone())?;
        let tls = tokio::time::timeout(
            Duration::from_secs(10),
            tokio_rustls::TlsConnector::from(d.tls.clone()).connect(name, tcp),
        )
        .await
        .map_err(|_| anyhow::anyhow!("TLS handshake timed out"))??;
        let (r, w) = tokio::io::split(tls);
        let (rx, reader) = spawn_reader(r);
        let (out, writer) = spawn_writer_task(w, FEED_QUEUE * 4);
        Ok((Link::Tcp { out, next_id: 0, reader, writer: Some(writer) }, rx))
    }
}

impl Link {
    fn ctrl(&self) -> &mpsc::Sender<Vec<u8>> {
        match self {
            Link::Quic { ctrl, .. } => ctrl,
            Link::Tcp { out, .. } => out,
        }
    }

    fn transport(&self) -> &'static str {
        match self {
            Link::Quic { .. } => "quic",
            Link::Tcp { .. } => "tcp",
        }
    }

    /// Ends the connection: QUIC closes (its streams end with it); TCP stops
    /// the reader, and the writer ends once the last sender (the session's
    /// and the forgotten feeds') is dropped.
    fn close(&self) {
        match self {
            Link::Quic { conn, .. } => conn.close(0u32.into(), b"bye"),
            Link::Tcp { reader, .. } => reader.abort(),
        }
    }
}

/// Token for HELLO/REAUTH from the saved sign-in, or `None` (anonymous).
/// Never over a connection whose certificate was not checked
/// (`--airframes-quic-insecure`): anyone on the path could take it.
async fn token(s: &QuicSettings) -> Option<atc_auth::AccessToken> {
    if s.insecure {
        return None;
    }
    let path = s.credentials.clone().unwrap_or_else(atc_auth::default_path);
    let c = atc_auth::load(&path).ok()?;
    c.refresh_token.as_ref()?;
    match tokio::task::spawn_blocking(move || atc_auth::refresh(&path)).await {
        Ok(Ok(t)) => Some(t),
        Ok(Err(e)) => {
            tracing::warn!("airframes quic: sign-in refresh failed ({e:#}); connecting without it");
            None
        }
        Err(_) => None,
    }
}

/// What came back for HELLO.
enum Reply {
    Welcome(Value),
    Refused(Value),
    /// Nothing (in time), the connection ended, or an unreadable WELCOME.
    Failed(&'static str),
}

async fn await_welcome(incoming: &mut Incoming) -> Reply {
    match tokio::time::timeout(Duration::from_secs(10), incoming.recv()).await {
        Ok(Some((WELCOME, p))) => match serde_json::from_slice::<Value>(&p) {
            Ok(v) if v.is_object() => Reply::Welcome(v),
            _ => Reply::Failed("unreadable WELCOME"),
        },
        Ok(Some((ERROR, p))) => Reply::Refused(serde_json::from_slice(&p).unwrap_or_default()),
        Ok(_) => Reply::Failed("no WELCOME"),
        Err(_) => Reply::Failed("no WELCOME (timed out)"),
    }
}

/// How long after QUIC last failed the default transport tries it again
/// before TLS over TCP.
const QUIC_RETRY: Duration = Duration::from_secs(30 * 60);

/// Whether the next connect uses QUIC. The default transport goes to TLS
/// over TCP after two QUIC failures in a row, but not for good: a short
/// outage fails QUIC just as a network that blocks UDP does, so a connect
/// [`QUIC_RETRY`] after the last failure tries QUIC once more.
fn dial_quic(transport: &str, failures: u32, since_failure: Duration, input_ended: bool) -> bool {
    match transport {
        "tcp" => false,
        "quic" => true,
        _ => !input_ended && (failures < 2 || since_failure >= QUIC_RETRY),
    }
}

/// Why a connection whose reader ended is gone, as precisely as QUIC knows
/// it (timed out, reset by a restarted gateway, closed with a reason).
fn lost_reason(link: &Link) -> String {
    match link {
        Link::Quic { conn, .. } => match conn.close_reason() {
            Some(e) => format!("connection lost: {e}"),
            None => "connection lost".into(),
        },
        Link::Tcp { .. } => "connection lost".into(),
    }
}

async fn run(s: QuicSettings, mut rx: mpsc::Receiver<Item>, shared: Arc<Shared>) {
    let dialer = match Dialer::new(&s) {
        Ok(d) => d,
        Err(e) => {
            tracing::error!("airframes quic: {e:#}; per-port feeding continues");
            return;
        }
    };
    if s.insecure {
        tracing::warn!("airframes quic: certificate checks are off; connecting anonymously");
    }
    let creds_path = s.credentials.clone().unwrap_or_else(atc_auth::default_path);
    let instance_id = match atc_auth::feeder_id(&creds_path) {
        Ok(id) if s.instance_tag.is_empty() => id,
        Ok(id) => format!("{id}/{}", s.instance_tag),
        Err(e) => {
            tracing::warn!(
                "airframes quic: cannot keep an instance id in {} ({e}); using a temporary one",
                creds_path.display()
            );
            uuid::Uuid::new_v4().to_string()
        }
    };
    let mut backoff = Duration::from_secs(1);
    let mut quic_failures = 0u32;
    let mut last_quic_failure = Instant::now();
    let mut reconnects = 0u64;
    let mut last_disconnect = String::new();
    loop {
        shared.link.lock().unwrap().last_disconnect = last_disconnect.clone();
        let use_quic = dial_quic(
            &s.transport,
            quic_failures,
            last_quic_failure.elapsed(),
            shared.input_ended.load(Ordering::Relaxed),
        );
        let dialed = if use_quic && s.transport == "auto" {
            tokio::select! {
                r = dial(&dialer, true) => r,
                // Not a failure of QUIC: the next pass goes to TLS.
                _ = shared.ended.notified() => continue,
            }
        } else {
            dial(&dialer, use_quic).await
        };
        let (mut link, mut incoming) = match dialed {
            Ok(l) => l,
            Err(e) => {
                if use_quic {
                    quic_failures += 1;
                    last_quic_failure = Instant::now();
                }
                tracing::warn!(
                    "airframes quic: connect to {} ({}) failed: {e:#}; retrying in {backoff:?}",
                    s.endpoint,
                    if use_quic { "quic" } else { "tcp" }
                );
                last_disconnect = format!("{e:#}");
                if !sleep_draining(&mut rx, backoff).await {
                    return;
                }
                backoff = (backoff * 2).min(Duration::from_secs(60));
                continue;
            }
        };
        let tok = token(&s).await;
        let hello = json!({
            "v": VERSION,
            "token": tok.as_ref().map(|t| t.token.clone()),
            "client": { "name": "xng", "version": env!("CARGO_PKG_VERSION"), "platform": format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH) },
            "instance_id": instance_id,
            "clock": shared.clock(),
            "capabilities": { "commands": COMMANDS },
            "reconnects": reconnects,
            "last_disconnect": last_disconnect,
        });
        let _ = link
            .ctrl()
            .send(frame(HELLO, hello.to_string().as_bytes()))
            .await;
        let welcome = match await_welcome(&mut incoming).await {
            Reply::Welcome(w) => w,
            Reply::Refused(e) => {
                tracing::warn!(
                    "airframes quic: gateway refused the connection: {}",
                    e["message"].as_str().unwrap_or("?")
                );
                link.close();
                last_disconnect = e["code"].as_str().unwrap_or("refused").to_string();
                if !sleep_draining(&mut rx, backoff.max(Duration::from_secs(30))).await {
                    return;
                }
                backoff = (backoff * 2).min(Duration::from_secs(60));
                continue;
            }
            Reply::Failed(why) => {
                if use_quic {
                    quic_failures += 1;
                    last_quic_failure = Instant::now();
                }
                link.close();
                last_disconnect = why.into();
                if !sleep_draining(&mut rx, backoff).await {
                    return;
                }
                backoff = (backoff * 2).min(Duration::from_secs(60));
                continue;
            }
        };
        if use_quic {
            quic_failures = 0;
        }
        shared.feeds.lock().unwrap().clear();
        backoff = Duration::from_secs(1);
        let session_id = welcome["session_id"].as_str().unwrap_or("").to_string();
        let ingests = parse_ingests(&welcome);
        if let Some(list) = &ingests {
            tracing::info!(
                "airframes quic: gateway takes {}",
                list.iter().map(|(f, m)| format!("{m} ({f})")).collect::<Vec<_>>().join(", ")
            );
        }
        *shared.ingests.lock().unwrap() = ingests;
        let stats_every =
            Duration::from_secs(welcome["stats_s"].as_u64().unwrap_or(30).clamp(5, 600));
        let account = welcome["user"]["id"].as_str().filter(|id| !id.is_empty()).map(|id| {
            (id.to_string(), welcome["user"]["username"].as_str().unwrap_or("").to_string())
        });
        match &account {
            Some((id, name)) => tracing::info!(
                "airframes quic: connected to {} over {} (session {session_id}), linked to account {}",
                s.endpoint,
                link.transport(),
                if name.is_empty() { id } else { name }
            ),
            None => tracing::info!(
                "airframes quic: connected to {} over {} (session {session_id}), not linked to an account (`xng atc login` links this feeder to yours)",
                s.endpoint,
                link.transport()
            ),
        }
        {
            let mut l = shared.link.lock().unwrap();
            *l = LinkStatus {
                connected: true,
                transport: link.transport(),
                session_id: session_id.clone(),
                reconnects,
                account,
                connected_at: Some(chrono::Utc::now()),
                last_disconnect: last_disconnect.clone(),
                ..Default::default()
            };
        }
        shared.connected.store(true, Ordering::Relaxed);

        let reason = session(&mut link, &mut incoming, &mut rx, &shared, stats_every, &s).await;

        shared.connected.store(false, Ordering::Relaxed);
        let feeds: Vec<Arc<Feed>> = shared.feeds.lock().unwrap().drain().map(|(_, f)| f).collect();
        shared.link.lock().unwrap().connected = false;
        if reason == SHUTDOWN {
            // Let each feed send what it queued before the connection
            // closes (Uplink::finish bounds the wait).
            for f in &feeds {
                f.close("shutdown");
                f.writer.lock().unwrap().take();
            }
            drop(feeds);
            let mut tasks = std::mem::take(&mut *shared.writers.lock().unwrap());
            if let Link::Tcp { writer, .. } = &mut link {
                tasks.extend(writer.take());
            }
            if matches!(link, Link::Tcp { .. }) {
                // The TCP writer ends once the link (its last sender) is gone.
                link.close();
                drop(link);
                for t in tasks {
                    let _ = t.await;
                }
            } else {
                // QUIC: closing the connection abandons unsent stream data.
                for t in tasks {
                    let _ = t.await;
                }
                link.close();
            }
            return;
        }
        drop(feeds);
        link.close();
        tracing::warn!(
            "airframes quic: disconnected ({reason}); per-port feeding until reconnected"
        );
        shared.link.lock().unwrap().last_disconnect = reason.clone();
        last_disconnect = reason;
        reconnects += 1;
        if !sleep_draining(&mut rx, Duration::from_secs(1)).await {
            return;
        }
    }
}

/// At shutdown, how long a gateway-only feed that holds messages may wait
/// for its OPENED before they are dropped.
const SHUTDOWN_OPEN_WAIT: Duration = Duration::from_secs(5);

/// Session end reason when the last [`Uplink`] handle is gone.
const SHUTDOWN: &str = "shutting down";

/// Connects once, says HELLO and returns the gateway's WELCOME (what it
/// takes, limits, the account it sees), then closes. For `xng airframes
/// ingests`. With `quic` (auto), a QUIC connection that gives no WELCOME
/// is retried over TLS, as the uplink would.
pub async fn probe(s: &QuicSettings) -> anyhow::Result<(Value, &'static str)> {
    let dialer = Dialer::new(s)?;
    let mut last = None;
    let tries: &[bool] = match s.transport.as_str() {
        "tcp" => &[false],
        "quic" => &[true],
        _ => &[true, false],
    };
    for &quic in tries {
        match dial(&dialer, quic).await {
            Ok((link, mut incoming)) => {
                let tok = token(s).await;
                let hello = json!({
                    "v": VERSION,
                    "token": tok.as_ref().map(|t| t.token.clone()),
                    "client": { "name": "xng", "version": env!("CARGO_PKG_VERSION"), "platform": format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH) },
                    "instance_id": format!("probe-{}", uuid::Uuid::new_v4()),
                });
                link.ctrl().send(frame(HELLO, hello.to_string().as_bytes())).await?;
                let r = await_welcome(&mut incoming).await;
                let transport = link.transport();
                link.close();
                match r {
                    Reply::Welcome(w) => return Ok((w, transport)),
                    Reply::Refused(e) => {
                        anyhow::bail!("gateway refused: {}", e["message"].as_str().unwrap_or("?"))
                    }
                    Reply::Failed(why) => {
                        last = Some(anyhow::anyhow!("{why} from {} over {transport}", s.endpoint))
                    }
                }
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no transport")))
}

/// WELCOME `ingests` as (format, mode) pairs, or `None` when absent.
pub fn parse_ingests(welcome: &Value) -> Option<Vec<(String, String)>> {
    let list = welcome.get("ingests")?.as_array()?;
    Some(
        list.iter()
            .filter_map(|i| Some((i["format"].as_str()?.to_string(), i["mode"].as_str()?.to_string())))
            .collect(),
    )
}

/// Waits, discarding open requests (they are made again by the next
/// message). False when the last [`Uplink`] handle is gone: stop.
async fn sleep_draining(rx: &mut mpsc::Receiver<Item>, d: Duration) -> bool {
    let until = tokio::time::Instant::now() + d;
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(until) => return true,
            m = rx.recv() => if m.is_none() { return false },
        }
    }
}

async fn session(
    link: &mut Link,
    incoming: &mut Incoming,
    rx: &mut mpsc::Receiver<Item>,
    shared: &Arc<Shared>,
    stats_every: Duration,
    s: &QuicSettings,
) -> String {
    // The feeds this session opened (TCP: by stream id for OPENED).
    let mut feeds: HashMap<String, Arc<Feed>> = HashMap::new();
    let mut by_tcp_id: HashMap<u16, (String, Arc<Feed>)> = HashMap::new();
    // QUIC feed streams that ended, from their reader tasks.
    let (ended_tx, mut ended) = mpsc::unbounded_channel::<(String, Arc<Feed>)>();
    // The feeds this process runs open now, so the gateway has each one
    // (connected, nothing heard yet) before its first message.
    let declared = shared.declared.lock().unwrap().clone();
    let ingests = shared.ingests.lock().unwrap().clone();
    for spec in declared.iter().flat_map(|d| d.specs(ingests.as_deref())) {
        let feed = {
            let mut map = shared.feeds.lock().unwrap();
            if map.contains_key(&spec.key) {
                continue; // a message got there first; its request opens it
            }
            let f = Arc::new(Feed::new(spec.clone()));
            map.insert(spec.key.clone(), f.clone());
            f
        };
        if let Err(reason) = open_now(link, &spec, &feed, &mut feeds, &mut by_tcp_id, &ended_tx, shared).await {
            return reason;
        }
    }
    let mut stats = tokio::time::interval(stats_every);
    stats.tick().await;
    let mut last_rx = Instant::now();
    let mut watchdog = tokio::time::interval(Duration::from_secs(15));
    // Set once the last Uplink handle is gone: gateway-only feeds may still
    // hold messages until their OPENED, so wait for it (bounded).
    let mut closing: Option<tokio::time::Instant> = None;
    let mut recheck = tokio::time::interval(Duration::from_millis(50));
    // Only polled while closing: never burst the ticks missed until then.
    recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if let Some(until) = closing {
            let waiting = feeds.values().any(|f| {
                f.state.load(Ordering::Relaxed) == PENDING && !f.held.lock().unwrap().is_empty()
            });
            if !waiting || tokio::time::Instant::now() >= until {
                return SHUTDOWN.into();
            }
        }
        tokio::select! {
            item = rx.recv(), if closing.is_none() => {
                let Some(item) = item else {
                    closing = Some(tokio::time::Instant::now() + SHUTDOWN_OPEN_WAIT);
                    recheck.reset();
                    continue;
                };
                let Some(feed) = shared.feeds.lock().unwrap().get(&item.spec.key).cloned() else { continue };
                if let Err(reason) = open_now(link, &item.spec, &feed, &mut feeds, &mut by_tcp_id, &ended_tx, shared).await {
                    return reason;
                }
            }
            Some((key, feed)) = ended.recv() => {
                if stays_refused(&feed) {
                    // The gateway refused it and closed the stream: it stays
                    // refused for this connection (per port meanwhile), not
                    // opened again by the next message or declaration.
                    continue;
                }
                // Its stream ended with the connection still up: the next
                // message opens it again (or goes per port meanwhile).
                if feeds.get(&key).is_some_and(|f| Arc::ptr_eq(f, &feed)) {
                    feeds.remove(&key);
                }
                shared.forget(&key, &feed);
            }
            fr = incoming.recv() => {
                let Some((t, p)) = fr else { return lost_reason(link) };
                last_rx = Instant::now();
                match t {
                    PING => { let _ = link.ctrl().try_send(frame(PONG, &pong(&p, now_us()))); }
                    LATENCY => {
                        if let Ok(v) = serde_json::from_slice::<Value>(&p) {
                            let mut l = shared.link.lock().unwrap();
                            l.rtt_ms = v["rtt_ms"].as_f64();
                            l.trusted = v["trusted"].as_bool().unwrap_or(false);
                            l.up_ms = v["up_ms"].as_f64().filter(|_| l.trusted);
                            l.down_ms = v["down_ms"].as_f64().filter(|_| l.trusted);
                            tracing::debug!("airframes quic: rtt {:?} ms, up {:?} ms, down {:?} ms", l.rtt_ms, l.up_ms, l.down_ms);
                        }
                    }
                    NOTICE => {
                        let v: Value = serde_json::from_slice(&p).unwrap_or_default();
                        if v["code"] == "token_expiring" {
                            // In its own task: a refresh waiting on a slow or
                            // failing API must not hold up feeding.
                            let (ctrl, settings) = (link.ctrl().clone(), s.clone());
                            tokio::spawn(async move {
                                if let Some(t) = token(&settings).await {
                                    let _ = ctrl.send(frame(REAUTH, json!({"token": t.token}).to_string().as_bytes())).await;
                                }
                            });
                        } else {
                            tracing::info!("airframes quic: gateway notice {}: {}", v["code"], v["message"].as_str().unwrap_or(""));
                        }
                    }
                    COMMAND => {
                        let cmd: Value = serde_json::from_slice(&p).unwrap_or_default();
                        let res = command(&cmd, link, &feeds, shared);
                        let _ = link.ctrl().try_send(frame(RESULT, res.to_string().as_bytes()));
                    }
                    STREAM => {
                        // TCP: OPENED for a feed.
                        if p.len() >= 6 && p[2] == OPENED {
                            let id = u16::from_be_bytes([p[0], p[1]]);
                            if let Some((key, f)) = by_tcp_id.get(&id) {
                                opened(f, &p[6..], key);
                            }
                        }
                    }
                    ERROR => {
                        let e: Value = serde_json::from_slice(&p).unwrap_or_default();
                        if e["fatal"].as_bool().unwrap_or(false) {
                            return format!("gateway error {}: {}", e["code"].as_str().unwrap_or("?"), e["message"].as_str().unwrap_or(""));
                        }
                    }
                    _ => {}
                }
            }
            _ = stats.tick() => {
                let list: Vec<Value> = feeds.iter().map(|(k, f)| f.stats(k)).collect();
                let st = json!({ "feeds": list, "uptime_s": shared.started.elapsed().as_secs(), "clock": shared.clock() });
                let _ = link.ctrl().try_send(frame(STATS, st.to_string().as_bytes()));
            }
            _ = recheck.tick(), if closing.is_some() => {}
            _ = watchdog.tick() => {
                // The gateway pings every 15 s: silence for 3 heartbeats is a dead link.
                if last_rx.elapsed() > Duration::from_secs(50) {
                    return "heartbeat timeout".into();
                }
                if let Link::Quic { conn, .. } = link {
                    if let Some(e) = conn.close_reason() {
                        return format!("{e}");
                    }
                }
            }
        }
    }
}

/// Opens one feed on the connection. `Err` is the reason the session ends
/// (the connection is gone); a feed that merely fails to open is forgotten
/// and retried with its next message.
async fn open_now(
    link: &mut Link,
    spec: &FeedSpec,
    feed: &Arc<Feed>,
    feeds: &mut HashMap<String, Arc<Feed>>,
    by_tcp_id: &mut HashMap<u16, (String, Arc<Feed>)>,
    ended_tx: &mpsc::UnboundedSender<(String, Arc<Feed>)>,
    shared: &Arc<Shared>,
) -> Result<(), String> {
    let key = spec.key.clone();
    if feeds.get(&key).is_some_and(|f| Arc::ptr_eq(f, feed)) {
        return Ok(());
    }
    match tokio::time::timeout(OPEN_TIMEOUT, open_feed(link, spec, feed, ended_tx, &shared.writers)).await {
        Ok(Ok(tcp_id)) => {
            // The station changed while OPEN was on its way: say so. If
            // the queue has no room, the next declaration tries again.
            feed.sync_station();
            if let Some(id) = tcp_id {
                by_tcp_id.insert(id, (key.clone(), feed.clone()));
            }
            feeds.insert(key, feed.clone());
        }
        Ok(Err(e)) => {
            if let Link::Quic { conn, .. } = link {
                if conn.close_reason().is_some() {
                    return Err(format!("open feed: {e:#}"));
                }
            }
            tracing::warn!("airframes quic: feed {key} not opened ({e:#}); retried with its next message");
            shared.forget(&key, feed);
        }
        Err(_) => {
            tracing::warn!("airframes quic: feed {key} not opened in {OPEN_TIMEOUT:?}; retried with its next message");
            shared.forget(&key, feed);
        }
    }
    Ok(())
}

/// A feed's receiver in STATS terms: `sdr` (state, overflows, and why when
/// reads fail), the radio's noise floor and strongest signal, and the
/// figures that tell a deaf receiver (no antenna, wrong gain) from a quiet
/// frequency.
fn receiver_stats(h: &crate::radio_stats::Health) -> Value {
    let mut v = json!({
        "sdr": {
            "state": h.state,
            "overflows": h.overflows,
            "reason": h.reason,
            "dropped_samples_recent": h.dropped_samples_recent,
            "sample_rate": h.sample_rate,
            "achieved_rate": h.achieved_rate,
        },
    });
    if let Some(sig) = &h.signal {
        v["noise_db"] = json!(sig.noise_floor_dbfs);
        v["signal_db"] = json!(sig.peak_dbfs);
        v["signal"] = json!({
            "margin_db": sig.signal_margin_db,
            "bursts_per_s": sig.bursts_per_s,
            "wide_signals": sig.wide_signals,
            "clipped_percent": sig.clipped_percent,
            "at": sig.updated_at,
        });
    }
    v
}

/// Whether a feed whose stream ended is kept as refused: the gateway ends
/// the stream of a feed it refuses, and forgetting it would have every
/// later message or declaration ask again.
fn stays_refused(feed: &Feed) -> bool {
    feed.state.load(Ordering::Relaxed) == REFUSED
}

/// OPENED for a feed: accepted (send what it held, then take messages) or
/// refused (drop what it held; per port from now on).
fn opened(feed: &Feed, payload: &[u8], key: &str) {
    let v: Value = serde_json::from_slice(payload).unwrap_or_default();
    let mut held = feed.held.lock().unwrap();
    {
        let ok = v["ok"].as_bool() == Some(true);
        let text = |k: &str| v[k].as_str().map(str::to_string);
        *feed.answer.lock().unwrap() = Answer {
            feed_id: text("feed_id"),
            refused: (!ok).then(|| (text("code").unwrap_or_default(), text("message").unwrap_or_default())),
            ownership: text("ownership"),
            opened_at: ok.then(chrono::Utc::now),
        };
    }
    if v["ok"].as_bool() == Some(true) {
        for p in held.drain(..) {
            let _ = feed.write(&p);
        }
        feed.state.store(OPEN_OK, Ordering::Relaxed);
    } else {
        feed.dropped.fetch_add(held.len() as u64, Ordering::Relaxed);
        held.clear();
        feed.state.store(REFUSED, Ordering::Relaxed);
        tracing::warn!(
            "airframes quic: feed {key} refused ({}: {}); it stays on the per-port feed",
            v["code"].as_str().unwrap_or("?"),
            v["message"].as_str().unwrap_or("")
        );
    }
}

/// Sends OPEN for a feed and sets its writer. Returns its TCP stream id.
async fn open_feed(
    link: &mut Link,
    spec: &FeedSpec,
    feed: &Arc<Feed>,
    ended: &mpsc::UnboundedSender<(String, Arc<Feed>)>,
    writers: &Mutex<Vec<tokio::task::JoinHandle<()>>>,
) -> anyhow::Result<Option<u16>> {
    let told = feed.station.lock().unwrap().clone();
    *feed.told.lock().unwrap() = told.clone();
    let open = json!({
        "key": spec.key,
        "mode": spec.mode.as_str(),
        "format": spec.format,
        "station_ident": told.0,
        "station_uuid": told.1,
        "sdr": spec.sdr_id.as_ref().map(|id| {
            let h = crate::radio_stats::health(id);
            json!({ "id": id, "driver": h.as_ref().map(|h| h.driver.clone()), "serial": h.and_then(|h| h.serial) })
        }),
        "decoder": { "name": spec.decoder.0, "version": spec.decoder.1 },
    });
    match link {
        Link::Quic { conn, .. } => {
            let (mut send, mut recv) = conn.open_bi().await?;
            send.write_all(&frame(OPEN, open.to_string().as_bytes()))
                .await?;
            *feed.writer.lock().unwrap() = Some((spawn_feed_writer(send, FEED_QUEUE, writers), None));
            let (f, key, ended) = (feed.clone(), spec.key.clone(), ended.clone());
            tokio::spawn(async move {
                while let Ok((t, p)) = read_frame(&mut recv).await {
                    if t == OPENED {
                        opened(&f, &p, &key);
                    }
                }
                let _ = ended.send((key, f));
            });
            Ok(None)
        }
        Link::Tcp { out, next_id, .. } => {
            *next_id = next_id.wrapping_add(1).max(1);
            let id = *next_id;
            out.send(stream_frame(id, OPEN, open.to_string().as_bytes()))
                .await?;
            *feed.writer.lock().unwrap() = Some((out.clone(), Some(id)));
            Ok(Some(id))
        }
    }
}

fn command(
    cmd: &Value,
    link: &Link,
    feeds: &HashMap<String, Arc<Feed>>,
    shared: &Arc<Shared>,
) -> Value {
    let id = cmd["id"].clone();
    let name = cmd["name"].as_str().unwrap_or("");
    let data = match name {
        "status" => json!({
            "version": env!("CARGO_PKG_VERSION"),
            "uptime_s": shared.started.elapsed().as_secs(),
            "feeds": feeds.iter().map(|(k, f)| f.json(k)).collect::<Vec<_>>(),
        }),
        "clock" => shared.clock(),
        "net" => {
            let l = shared.link.lock().unwrap().clone();
            let mut v = json!({ "transport": link.transport(), "rtt_ms": l.rtt_ms, "reconnects": l.reconnects });
            if let Link::Quic { conn, .. } = link {
                let st = conn.stats();
                v["quic"] = json!({
                    "rtt_ms": conn.rtt().as_secs_f64() * 1000.0,
                    "lost_packets": st.path.lost_packets,
                    "sent_packets": st.path.sent_packets,
                    "congestion_events": st.path.congestion_events,
                });
            }
            v
        }
        _ => return json!({ "id": id, "ok": false, "error": "unsupported" }),
    };
    json!({ "id": id, "ok": true, "data": data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drone_modes_are_fed_only_on_request() {
        for m in [Mode::RidWifi, Mode::RidBt, Mode::DjiDroneid, Mode::DroneLink, Mode::DroneRf, Mode::Fpv] {
            assert!(is_drone_mode(m));
            assert!(!gateway_eligible_with(m, false), "{}", m.as_str());
            assert!(gateway_eligible_with(m, true), "{}", m.as_str());
        }
        // The opt-in changes nothing else.
        for on in [false, true] {
            assert!(!gateway_eligible_with(Mode::Adsb, on));
            assert!(!gateway_eligible_with(Mode::Vor, on));
            assert!(gateway_eligible_with(Mode::Hfdl, on));
            assert!(gateway_eligible_with(Mode::Ble, on));
        }
    }

    #[test]
    fn tcp_fallback_is_not_for_good() {
        let (soon, later) = (Duration::from_secs(60), QUIC_RETRY);
        assert!(dial_quic("auto", 0, soon, false));
        assert!(dial_quic("auto", 1, soon, false));
        assert!(!dial_quic("auto", 2, soon, false), "two failures: TLS over TCP");
        assert!(dial_quic("auto", 2, later, false), "QUIC gets another try");
        assert!(!dial_quic("auto", 3, soon, false), "which failed: TCP again for a while");
        assert!(!dial_quic("auto", 0, later, true), "the input ended: straight to TCP");
        assert!(dial_quic("quic", 9, soon, true));
        assert!(!dial_quic("tcp", 0, later, false));
    }

    fn test_spec() -> FeedSpec {
        test_declared().spec("dumphfdl")
    }

    fn test_declared() -> Declared {
        Declared {
            key: "sdr0:hfdl:XX-TEST-HFDL".into(),
            mode: Mode::Hfdl,
            station_ident: "XX-TEST-HFDL".into(),
            station_uuid: Some("11111111-2222-3333-4444-555555555555".into()),
            sdr_id: Some("sdr0".into()),
            decoder: ("xng".into(), "0".into()),
        }
    }

    /// A gateway over TLS that welcomes a signed-in feeder, records every
    /// frame it gets and answers each OPEN.
    async fn mock_gateway() -> (String, mpsc::UnboundedReceiver<(u8, Vec<u8>)>) {
        mock_gateway_with(Duration::ZERO, json!([{ "format": "dumphfdl", "mode": "hfdl" }])).await
    }

    /// [`mock_gateway`] that only starts the handshake after `delay`, and
    /// lists `ingests`.
    async fn mock_gateway_with(delay: Duration, ingests: Value) -> (String, mpsc::UnboundedReceiver<(u8, Vec<u8>)>) {
        mock_gateway_opening(delay, ingests, None, Duration::ZERO).await
    }

    /// [`mock_gateway_with`] that never answers the OPEN of a feed whose
    /// key contains `never_open`, and that takes `open_after` to answer the others (the whole connection waits, not only that feed).
    async fn mock_gateway_opening(
        delay: Duration,
        ingests: Value,
        never_open: Option<&'static str>,
        open_after: Duration,
    ) -> (String, mpsc::UnboundedReceiver<(u8, Vec<u8>)>) {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(cert.key_pair.serialize_der().into());
        let mut cfg = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert.cert.der().clone()], key)
            .unwrap();
        cfg.alpn_protocols = vec![ALPN.to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("localhost:{}", listener.local_addr().unwrap().port());
        let (seen_tx, seen) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let (tcp, _) = listener.accept().await.unwrap();
            let tls = acceptor.accept(tcp).await.unwrap();
            let (mut r, mut w) = tokio::io::split(tls);
            while let Ok((t, p)) = read_frame(&mut r).await {
                let _ = seen_tx.send((t, p.clone()));
                if t == HELLO {
                    let welcome = json!({
                        "session_id": "fs_test", "stats_s": 30,
                        "user": { "id": "42", "username": "kevin" },
                        "ingests": ingests,
                    });
                    w.write_all(&frame(WELCOME, welcome.to_string().as_bytes())).await.unwrap();
                } else if t == STREAM && p[2] == OPEN {
                    if never_open.is_some_and(|k| String::from_utf8_lossy(&p[6..]).contains(k)) {
                        continue;
                    }
                    tokio::time::sleep(open_after).await;
                    let id = u16::from_be_bytes([p[0], p[1]]);
                    let opened = json!({ "ok": true, "feed_id": "fd_abc", "ownership": "owned" });
                    w.write_all(&stream_frame(id, OPENED, opened.to_string().as_bytes())).await.unwrap();
                }
            }
        });
        (addr, seen)
    }

    async fn next_frame(seen: &mut mpsc::UnboundedReceiver<(u8, Vec<u8>)>) -> (u8, Vec<u8>) {
        tokio::time::timeout(Duration::from_secs(20), seen.recv()).await.expect("a frame in time").expect("gateway running")
    }

    /// A message of `mode`, for a gateway that takes it in the xng format.
    fn test_message(mode: Mode) -> Arc<xng_types::Message> {
        test_message_n(mode, 0)
    }

    /// [`test_message`] numbered `n` (its frequency).
    fn test_message_n(mode: Mode, n: u64) -> Arc<xng_types::Message> {
        Arc::new(xng_types::Message {
            mode,
            timestamp: chrono::Utc::now(),
            frequency_hz: n,
            signal: Default::default(),
            decode: xng_types::DecodeQuality { crc_ok: true, fec_corrected: None, errors: None },
            body: xng_types::MessageBody::Hfdl { kind: "test".into(), details: json!({}) },
            raw: None,
            source: xng_types::Provenance {
                station: xng_types::StationIdentity::new("XX-TEST"),
                app: xng_types::AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        })
    }

    /// Every DATA frame the gateway got once `output` has ended.
    async fn data_frames(output: tokio::task::JoinHandle<std::io::Result<()>>, seen: &mut mpsc::UnboundedReceiver<(u8, Vec<u8>)>) -> Vec<Vec<u8>> {
        tokio::time::timeout(Duration::from_secs(30), output).await.expect("the output did not end").unwrap().unwrap();
        let mut data = Vec::new();
        while let Ok(Some((t, p))) = tokio::time::timeout(Duration::from_millis(500), seen.recv()).await {
            if t == STREAM && p[2] == DATA {
                data.push(p);
            }
        }
        data
    }

    // A capture can end before the gateway has even connected, and a mode only
    // the gateway takes has nowhere else to go: its messages must wait.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_short_replay_is_sent_once_a_late_gateway_connects() {
        let ingests = json!([{ "format": XNG_FORMAT, "mode": Mode::Ble.as_str() }]);
        let (endpoint, mut seen) = mock_gateway_with(Duration::from_secs(1), ingests).await;
        let (tx, rx) = tokio::sync::broadcast::channel(16);
        let output = tokio::spawn(crate::outputs::airframes::run(rx, gateway_only_router(endpoint, "tcp")));
        tx.send(test_message(Mode::Ble)).unwrap();
        drop(tx); // the capture ended before the handshake did
        let data = data_frames(output, &mut seen).await;
        assert_eq!(data.len(), 1, "the first detection never reached the gateway");
        assert!(String::from_utf8_lossy(&data[0]).contains("XX-TEST"));
    }

    // More than a feed holds while the gateway decides on it, and all of it
    // there before the gateway is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_long_replay_keeps_its_tail() {
        let ingests = json!([{ "format": XNG_FORMAT, "mode": Mode::Ble.as_str() }]);
        let (endpoint, mut seen) = mock_gateway_with(Duration::from_secs(1), ingests).await;
        let (tx, rx) = tokio::sync::broadcast::channel(2048);
        let output = tokio::spawn(crate::outputs::airframes::run(rx, gateway_only_router(endpoint, "tcp")));
        for n in 0..600 {
            tx.send(test_message_n(Mode::Ble, n)).unwrap();
        }
        drop(tx);
        let sent: Vec<u64> = data_frames(output, &mut seen).await.iter().map(|p| numbered(p)).collect();
        assert_eq!(sent, (0..600).collect::<Vec<u64>>(), "every message, in order");
    }

    /// The number a [`test_message_n`] carries, from a DATA frame (stream id,
    /// kind and length, then the capture time and the message).
    fn numbered(frame: &[u8]) -> u64 {
        let v: Value = serde_json::from_slice(&frame[6 + 8..]).unwrap();
        v["message"]["frequency_hz"].as_u64().unwrap()
    }

    // One feed the gateway never opens holds 256 and then has no room; the
    // messages of the feeds behind it in the queue must still go.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_feed_with_no_room_does_not_hold_back_the_others() {
        let ingests = json!([{ "format": XNG_FORMAT, "mode": Mode::Ble.as_str() }]);
        let (endpoint, mut seen) = mock_gateway_opening(Duration::from_millis(500), ingests, Some("XX-STUCK"), Duration::ZERO).await;
        let router = gateway_only_router_for(endpoint, "tcp", &["XX-STUCK", "XX-FREE"]);
        let (tx, rx) = tokio::sync::broadcast::channel(2048);
        let output = tokio::spawn(crate::outputs::airframes::run(rx, router));
        for n in 0..300 {
            tx.send(test_message_n(Mode::Ble, n)).unwrap();
        }
        drop(tx);
        let data = data_frames(output, &mut seen).await;
        let free = data.iter().filter(|p| String::from_utf8_lossy(p).contains("XX-FREE")).count();
        assert_eq!(free, 300, "the free feed got {free} of 300");
    }

    // A gateway that is connected but has not yet opened a feed takes 256
    // messages for it; the rest wait for it, in order, and are not dropped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_feed_still_opening_keeps_what_does_not_fit_its_hold() {
        let ingests = json!([{ "format": XNG_FORMAT, "mode": Mode::Ble.as_str() }]);
        let (endpoint, mut seen) = mock_gateway_opening(Duration::ZERO, ingests, None, Duration::from_millis(500)).await;
        let (tx, rx) = tokio::sync::broadcast::channel(2048);
        let output = tokio::spawn(crate::outputs::airframes::run(rx, gateway_only_router(endpoint, "tcp")));
        // Connected, with nothing waiting: the gateway has the hello, and the
        // welcome is on its way back.
        while next_frame(&mut seen).await.0 != HELLO {}
        tokio::time::sleep(Duration::from_millis(500)).await;
        for n in 0..300 {
            tx.send(test_message_n(Mode::Ble, n)).unwrap();
        }
        drop(tx);
        let sent: Vec<u64> = data_frames(output, &mut seen).await.iter().map(|p| numbered(p)).collect();
        assert_eq!(sent, (0..300).collect::<Vec<u64>>(), "every message, in order");
    }

    // The default transport tries QUIC first, twice, before TLS over TCP. A
    // replay that has ended does not wait for that.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_replay_that_ended_skips_quic_for_a_gateway_reached_over_tls() {
        let ingests = json!([{ "format": XNG_FORMAT, "mode": Mode::Ble.as_str() }]);
        let (endpoint, mut seen) = mock_gateway_with(Duration::ZERO, ingests).await;
        let (tx, rx) = tokio::sync::broadcast::channel(16);
        let output = tokio::spawn(crate::outputs::airframes::run(rx, gateway_only_router(endpoint, "auto")));
        // The first dial, over QUIC, is under way when the input ends.
        tokio::time::sleep(Duration::from_millis(300)).await;
        tx.send(test_message(Mode::Ble)).unwrap();
        drop(tx);
        assert_eq!(data_frames(output, &mut seen).await.len(), 1);
    }

    /// A router with one gateway-only route for `Mode::Ble`, uplinked to `endpoint`.
    fn gateway_only_router(endpoint: String, transport: &str) -> crate::outputs::airframes::AirframesRouter {
        gateway_only_router_for(endpoint, transport, &["XX-TEST"])
    }

    /// [`gateway_only_router`] with one target (so one feed) per station id.
    fn gateway_only_router_for(endpoint: String, transport: &str, stations: &[&str]) -> crate::outputs::airframes::AirframesRouter {
        use crate::outputs::airframes::{AirframesRouter, AirframesTarget, Proto, Route};
        let dir = std::env::temp_dir().join(format!("xng-feed-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        AirframesRouter {
            routes: stations
                .iter()
                .map(|station| Route {
                    sdr_id: None,
                    mode: Mode::Ble,
                    target: AirframesTarget {
                        host: String::new(),
                        port: 0,
                        proto: Proto::Gateway,
                        station_id: (*station).into(),
                        station_uuid: None,
                    },
                })
                .collect(),
            quic: Some(QuicSettings {
                endpoint,
                transport: transport.into(),
                insecure: true,
                credentials: Some(dir.join("credentials.json")),
                ..Default::default()
            }),
            links: Vec::new(),
        }
    }

    // Nothing waits for the end of the input: a live capture sends as soon
    // as the gateway is up.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_waiting_message_is_sent_when_the_gateway_connects_not_at_the_end() {
        let ingests = json!([{ "format": XNG_FORMAT, "mode": Mode::Ble.as_str() }]);
        let (endpoint, mut seen) = mock_gateway_with(Duration::from_millis(500), ingests).await;
        let (tx, rx) = tokio::sync::broadcast::channel(16);
        let output = tokio::spawn(crate::outputs::airframes::run(rx, gateway_only_router(endpoint, "tcp")));
        tx.send(test_message(Mode::Ble)).unwrap();
        // The bus stays open: the data must arrive anyway.
        let data = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let (t, p) = seen.recv().await.expect("gateway running");
                if t == STREAM && p[2] == DATA {
                    break p;
                }
            }
        })
        .await
        .expect("the message was held until the input ended");
        assert!(String::from_utf8_lossy(&data).contains("XX-TEST"));
        drop(tx);
        tokio::time::timeout(Duration::from_secs(30), output).await.expect("the output did not end").unwrap().unwrap();
    }

    // With no gateway to be had, the end of the input waits a set time for it
    // and no longer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unreachable_gateway_holds_up_the_end_for_a_bounded_time() {
        let (tx, rx) = tokio::sync::broadcast::channel(16);
        // Port 1 refuses.
        let output = tokio::spawn(crate::outputs::airframes::run(rx, gateway_only_router("localhost:1".into(), "tcp")));
        tx.send(test_message(Mode::Ble)).unwrap();
        drop(tx);
        let started = Instant::now();
        tokio::time::timeout(Duration::from_secs(30), output).await.expect("the output did not end").unwrap().unwrap();
        // It waited, and not for ever.
        let took = started.elapsed();
        assert!(took >= Duration::from_secs(2) && took < Duration::from_secs(15), "{took:?}");
    }

    /// The point of declaring feeds: the gateway has a station's feed, and
    /// whose connection it is on, before the receiver has decoded anything;
    /// and a clean exit says so instead of just ending the stream.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_declared_feed_opens_at_connect_and_closes_with_a_reason() {
        let (endpoint, mut seen) = mock_gateway().await;
        let dir = std::env::temp_dir().join(format!("xng-feed-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let up = Uplink::spawn(QuicSettings {
            endpoint,
            transport: "tcp".into(),
            insecure: true,
            credentials: Some(dir.join("credentials.json")),
            ..Default::default()
        });
        up.declare(vec![test_declared()]);

        let (t, hello) = next_frame(&mut seen).await;
        assert_eq!(t, HELLO);
        let hello: Value = serde_json::from_slice(&hello).unwrap();
        assert!(hello["instance_id"].as_str().is_some_and(|s| !s.is_empty()));

        // OPEN arrives with no message sent.
        let (t, p) = next_frame(&mut seen).await;
        assert_eq!((t, p[2]), (STREAM, OPEN));
        let open: Value = serde_json::from_slice(&p[6..]).unwrap();
        assert_eq!(open["key"], "sdr0:hfdl:XX-TEST-HFDL");
        assert_eq!(open["format"], "dumphfdl");
        assert_eq!(open["station_uuid"], "11111111-2222-3333-4444-555555555555");

        // The local status names the account and the open feed.
        let mut st = Value::Null;
        for _ in 0..200 {
            st = up.shared.status();
            if st["feeds"][0]["state"] == "open" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(st["connected"], true, "{st}");
        assert_eq!(st["account"]["username"], "kevin");
        assert_eq!(st["session_id"], "fs_test");
        let feed = &st["feeds"][0];
        assert_eq!(feed["state"], "open", "{st}");
        assert_eq!(feed["feed_id"], "fd_abc");
        assert_eq!(feed["ownership"], "owned");
        assert_eq!(feed["decoded"], 0);
        assert!(feed.get("sdr").is_none(), "no radio registered: nothing claimed about one");

        // Station registration corrects the UUID: the open feed says so.
        let mut corrected = test_declared();
        corrected.station_uuid = Some("99999999-2222-3333-4444-555555555555".into());
        up.declare(vec![corrected]);
        let (t, p) = next_frame(&mut seen).await;
        assert_eq!((t, p[2]), (STREAM, UPDATE));
        let update: Value = serde_json::from_slice(&p[6..]).unwrap();
        assert_eq!(update["station_uuid"], "99999999-2222-3333-4444-555555555555");
        assert_eq!(up.shared.status()["feeds"][0]["station_uuid"], "99999999-2222-3333-4444-555555555555");

        // Its messages go on the same feed (no second OPEN).
        assert_eq!(up.send(&test_spec(), 7, b"{}".to_vec(), false), Sent::Taken);
        let (t, p) = next_frame(&mut seen).await;
        assert_eq!((t, p[2]), (STREAM, DATA));

        up.finish(tokio::time::Instant::now() + Duration::from_secs(10)).await;
        let (t, p) = next_frame(&mut seen).await;
        assert_eq!((t, p[2]), (STREAM, CLOSE));
        let close: Value = serde_json::from_slice(&p[6..]).unwrap();
        assert_eq!(close["reason"], "shutdown");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn receiver_problems_reach_stats() {
        let signal = crate::radio_stats::Signal {
            noise_floor_dbfs: -71.5,
            peak_dbfs: -70.0,
            signal_margin_db: 1.5,
            wide_signals: 0,
            bursts_per_s: 0.0,
            clipped_percent: 0.0,
            seconds: 10,
            updated_at: chrono::Utc::now(),
        };
        let v = receiver_stats(&crate::radio_stats::Health {
            state: "error",
            reason: Some("readStream timeout".into()),
            driver: "rtlsdr".into(),
            serial: None,
            overflows: 3,
            dropped_samples_recent: 1200,
            achieved_rate: Some(0.0),
            sample_rate: 2_400_000.0,
            signal: Some(signal),
        });
        assert_eq!(v["sdr"]["state"], "error");
        assert_eq!(v["sdr"]["reason"], "readStream timeout");
        assert_eq!(v["sdr"]["overflows"], 3);
        // What tells "no antenna" from a quiet frequency: floor and margin.
        assert_eq!(v["noise_db"], -71.5);
        assert_eq!(v["signal"]["margin_db"], 1.5);
        assert_eq!(v["signal"]["bursts_per_s"], 0.0);
    }

    #[test]
    fn frames_round_trip() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut b = frame(DATA, &data_payload(7, b"{\"a\":1}"));
            b.extend(stream_frame(3, OPEN, b"{}"));
            let mut r = &b[..];
            let (t, p) = read_frame(&mut r).await.unwrap();
            assert_eq!(t, DATA);
            assert_eq!(u64::from_be_bytes(p[..8].try_into().unwrap()), 7);
            assert_eq!(&p[8..], b"{\"a\":1}");
            let (t, p) = read_frame(&mut r).await.unwrap();
            assert_eq!(t, STREAM);
            assert_eq!(u16::from_be_bytes([p[0], p[1]]), 3);
            assert_eq!(p[2], OPEN);
        });
    }

    #[test]
    fn held_messages_go_out_on_opened_and_are_dropped_on_refusal() {
        let (tx, mut rx) = mpsc::channel(8);
        let f = Feed::new(test_spec());
        *f.writer.lock().unwrap() = Some((tx, Some(4)));
        f.held.lock().unwrap().push(data_payload(1, b"a"));
        f.held.lock().unwrap().push(data_payload(2, b"b"));
        opened(&f, br#"{"ok":true}"#, "k");
        assert_eq!(f.state.load(Ordering::Relaxed), OPEN_OK);
        assert_eq!(f.sent.load(Ordering::Relaxed), 2);
        assert!(rx.try_recv().is_ok() && rx.try_recv().is_ok());

        assert!(!stays_refused(&f), "an accepted feed whose stream ends is opened again");

        let g = Feed::new(test_spec());
        g.held.lock().unwrap().push(data_payload(1, b"a"));
        opened(&g, br#"{"ok":false,"code":"format"}"#, "k");
        assert!(stays_refused(&g), "a refused feed is not asked for again when its stream ends");
        assert_eq!(g.state.load(Ordering::Relaxed), REFUSED);
        assert_eq!(g.dropped.load(Ordering::Relaxed), 1);
        assert!(g.held.lock().unwrap().is_empty());
    }

    #[test]
    fn a_station_update_that_finds_the_queue_full_is_tried_again() {
        let (tx, mut rx) = mpsc::channel(1);
        let f = Feed::new(test_spec());
        *f.writer.lock().unwrap() = Some((tx, None));
        assert_eq!(f.write(b"x"), Ok(true)); // fills the queue
        f.restation("XX-TEST-HFDL", Some("new-uuid"));
        assert_ne!(f.told.lock().unwrap().1.as_deref(), Some("new-uuid"), "not told yet");
        rx.try_recv().unwrap();
        f.restation("XX-TEST-HFDL", Some("new-uuid"));
        assert_eq!(f.told.lock().unwrap().1.as_deref(), Some("new-uuid"));
        let fr = rx.try_recv().unwrap();
        assert_eq!(fr[0], UPDATE);
        // Told once: the same station again sends nothing.
        f.restation("XX-TEST-HFDL", Some("new-uuid"));
        assert!(rx.try_recv().is_err());
    }

    /// The station changes after OPEN took the old one and before the
    /// writer exists; the catch-up UPDATE then finds the queue full.
    #[test]
    fn a_station_change_during_open_with_a_full_queue_is_tried_again() {
        let f = Feed::new(test_spec());
        let before = f.station.lock().unwrap().clone();
        *f.told.lock().unwrap() = before.clone(); // what open_feed put in OPEN
        f.restation("XX-TEST-HFDL", Some("new-uuid")); // no writer yet: nothing sent
        assert_eq!(*f.told.lock().unwrap(), before);
        let (tx, mut rx) = mpsc::channel(1);
        *f.writer.lock().unwrap() = Some((tx, None));
        assert_eq!(f.write(b"x"), Ok(true)); // fills the queue
        f.sync_station(); // open_now's catch-up
        assert_eq!(*f.told.lock().unwrap(), before, "still owed");
        rx.try_recv().unwrap();
        // The next declaration gives the same station and the UPDATE goes.
        f.restation("XX-TEST-HFDL", Some("new-uuid"));
        let fr = rx.try_recv().unwrap();
        assert_eq!(fr[0], UPDATE);
        assert!(String::from_utf8_lossy(&fr).contains("new-uuid"));
        assert_eq!(f.told.lock().unwrap().1.as_deref(), Some("new-uuid"));
    }

    #[tokio::test]
    async fn close_waits_for_room_in_a_full_queue() {
        let (tx, mut rx) = mpsc::channel(1);
        let f = Feed::new(test_spec());
        *f.writer.lock().unwrap() = Some((tx, None));
        assert_eq!(f.write(b"x"), Ok(true)); // fills the queue
        f.close("shutdown");
        f.writer.lock().unwrap().take(); // as shutdown does
        assert_eq!(rx.recv().await.unwrap()[0], DATA);
        let fr = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().expect("CLOSE behind the data");
        assert_eq!(fr[0], CLOSE);
        assert!(rx.recv().await.is_none(), "the writer ends once CLOSE is queued");
    }

    #[test]
    fn a_full_writer_is_not_taken_and_a_closed_one_is_reported() {
        let (tx, rx) = mpsc::channel(1);
        let f = Feed::new(test_spec());
        *f.writer.lock().unwrap() = Some((tx, None));
        assert_eq!(f.write(b"x"), Ok(true));
        assert_eq!(f.write(b"y"), Ok(false), "full: per port instead");
        drop(rx);
        assert_eq!(f.write(b"z"), Err(()));
    }

    #[test]
    fn pong_echoes_and_stamps() {
        let p = pong(&42u64.to_be_bytes(), 100);
        assert_eq!(p.len(), 24);
        assert_eq!(u64::from_be_bytes(p[..8].try_into().unwrap()), 42);
        assert_eq!(u64::from_be_bytes(p[8..16].try_into().unwrap()), 100);
        assert!(u64::from_be_bytes(p[16..24].try_into().unwrap()) >= 100);
    }

    #[test]
    fn iridium_declarations_follow_both_formats_and_station_updates() {
        let mut d = test_declared();
        d.mode = Mode::Iridium;
        let telemetry = ("xng".to_string(), "iridium".to_string());
        let native = ("iridium-toolkit".to_string(), "iridium".to_string());
        let only = d.specs(Some(std::slice::from_ref(&telemetry)));
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].key, format!("{}:telemetry", d.key));
        let feeds = HashMap::from([(only[0].key.clone(), Arc::new(Feed::new(only[0].clone())))]);
        assert!(only.iter().all(|s| feeds.contains_key(&s.key)));
        assert_eq!(d.specs(None)[0].format, "iridium-toolkit");
        d.station_uuid = Some("corrected".into());
        let both = d.specs(Some(&[native, telemetry]));
        assert_eq!(both.len(), 2);
        let missing: Vec<_> = both.iter().filter(|s| !feeds.contains_key(&s.key)).collect();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].format, "iridium-toolkit");
        assert_eq!(both[0].key, d.key);
        assert_eq!(both[1].key, only[0].key);
        assert!(both.iter().all(|s| s.station_uuid == d.station_uuid));
    }

    #[test]
    fn formats_follow_the_gateway_list() {
        let w = json!({ "ingests": [
            { "format": "acarsdec", "mode": "acars" },
            { "format": "xng", "mode": "std-c" },
            { "format": "xng", "mode": "adsb" },
        ]});
        let list = parse_ingests(&w).unwrap();
        assert_eq!(choose_format(Mode::AcarsPoa, Some(&list)), Some("acarsdec"));
        assert_eq!(choose_format(Mode::StdC, Some(&list)), Some(XNG_FORMAT));
        assert_eq!(choose_format(Mode::Vdl2, Some(&list)), None, "not listed: per port");
        assert_eq!(choose_format(Mode::Adsb, Some(&list)), None, "ADS-B never");
        // A gateway that lists nothing takes the native formats only.
        assert_eq!(choose_format(Mode::Vdl2, None), Some("dumpvdl2"));
        assert_eq!(choose_format(Mode::StdC, None), None);
        // Sondes go as payload summaries once the gateway lists them.
        let with_sonde = vec![("payload-summary".to_string(), "sonde".to_string())];
        assert_eq!(choose_format(Mode::Sonde, Some(&with_sonde)), Some("payload-summary"));
        assert_eq!(choose_format(Mode::Sonde, Some(&list)), None, "older gateway: per port");
        assert!(parse_ingests(&json!({})).is_none());
    }

    #[test]
    fn transport_values() {
        // Default: the feed gateway (QUIC, then TLS), per port while it is down.
        let d = QuicSettings::for_transport(None, None, None, false)
            .unwrap()
            .expect("quic by default");
        assert_eq!(
            (d.transport.as_str(), d.endpoint.as_str()),
            ("auto", DEFAULT_ENDPOINT)
        );
        assert!(
            QuicSettings::for_transport(Some("ports"), None, None, false)
                .unwrap()
                .is_none()
        );
        let q = QuicSettings::for_transport(Some("quic"), None, None, false)
            .unwrap()
            .unwrap();
        assert_eq!(
            (q.transport.as_str(), q.endpoint.as_str()),
            ("auto", DEFAULT_ENDPOINT)
        );
        assert_eq!(
            QuicSettings::for_transport(Some("tls"), None, None, false)
                .unwrap()
                .unwrap()
                .transport,
            "tcp"
        );
        assert!(QuicSettings::for_transport(Some("udp"), None, None, false).is_err());
        assert!(
            QuicSettings::for_transport(Some("quic"), None, Some("ca.pem".into()), true).is_err()
        );
    }

    #[test]
    fn formats_cover_gateway_modes_only() {
        assert_eq!(format_for(Mode::Vdl2), Some("dumpvdl2"));
        assert_eq!(format_for(Mode::AeroC), Some("jaero-c"));
        assert_eq!(format_for(Mode::Ais), Some("aiscatcher"));
        assert_eq!(format_for(Mode::Sonde), Some("payload-summary"));
        assert_eq!(format_for(Mode::Adsb), None);
    }

    /// An uplink that is connected, with no network: a test puts feeds in it.
    fn bare_uplink() -> (Uplink, mpsc::Receiver<Item>) {
        let (tx, rx) = mpsc::channel(8);
        let shared = Arc::new(Shared {
            connected: AtomicBool::new(true),
            feeds: Mutex::new(HashMap::new()),
            link: Mutex::new(LinkStatus::default()),
            ingests: Mutex::new(None),
            clock: Mutex::new(unknown_clock()),
            declared: Mutex::new(Vec::new()),
            endpoint: String::new(),
            started: Instant::now(),
            writers: Mutex::new(Vec::new()),
            input_ended: AtomicBool::new(false),
            ended: tokio::sync::Notify::new(),
        });
        (Uplink { tx, shared, task: tokio::spawn(async {}) }, rx)
    }

    /// Puts a feed for `spec` in `up`, in `state`, with `writer` as its queue.
    fn put_feed(up: &Uplink, spec: &FeedSpec, state: u8, writer: Option<mpsc::Sender<Vec<u8>>>) -> Arc<Feed> {
        let feed = Arc::new(Feed::new(spec.clone()));
        feed.state.store(state, Ordering::Relaxed);
        *feed.writer.lock().unwrap() = writer.map(|tx| (tx, None));
        up.shared.feeds.lock().unwrap().insert(spec.key.clone(), feed.clone());
        feed
    }

    // The link's own frames (STATS) share the feed writer's queue, so a feed
    // that had room a moment ago can be full when the message is written.
    #[tokio::test]
    async fn a_writer_with_no_room_is_a_retry_and_the_message_is_not_counted() {
        let (up, _items) = bare_uplink();
        let spec = test_spec();
        let (tx, _frames) = mpsc::channel(1);
        tx.try_send(vec![]).unwrap();
        let feed = put_feed(&up, &spec, OPEN_OK, Some(tx));
        assert_eq!(up.send(&spec, 1, b"{}".to_vec(), true), Sent::Retry);
        assert_eq!(feed.decoded.load(Ordering::Relaxed), 0, "counted when it is taken, not each try");
    }

    #[tokio::test]
    async fn an_ended_writer_is_a_retry_and_the_next_message_reopens_the_feed() {
        let (up, mut items) = bare_uplink();
        let spec = test_spec();
        let (tx, frames) = mpsc::channel(4);
        drop(frames);
        put_feed(&up, &spec, OPEN_OK, Some(tx));
        assert_eq!(up.send(&spec, 1, b"{}".to_vec(), true), Sent::Retry);
        assert!(up.shared.feeds.lock().unwrap().get(&spec.key).is_none(), "the ended feed is forgotten");
        assert_eq!(up.send(&spec, 2, b"{}".to_vec(), true), Sent::Taken);
        assert_eq!(items.try_recv().unwrap().spec.key, spec.key, "a new OPEN is asked for");
    }

    #[tokio::test]
    async fn what_the_gateway_cannot_take_is_refused_and_what_may_fit_later_is_a_retry() {
        let (up, _items) = bare_uplink();
        let spec = test_spec();
        assert_eq!(up.send(&spec, 1, vec![0; MAX_MESSAGE + 1], true), Sent::Refused, "too big for a frame");
        let feed = put_feed(&up, &spec, PENDING, None);
        assert_eq!(up.send(&spec, 1, b"{}".to_vec(), false), Sent::Refused, "no hold: per port");
        *feed.held.lock().unwrap() = vec![Vec::new(); HOLD_MAX];
        assert_eq!(up.send(&spec, 1, b"{}".to_vec(), true), Sent::Retry, "the hold is full");
        up.shared.connected.store(false, Ordering::Relaxed);
        assert_eq!(up.send(&spec, 1, b"{}".to_vec(), true), Sent::Retry, "not connected");
    }

    // A message that waits for its feed is not lost because the feed's stream
    // ended after the room check: it stays, in order, and the reopened feed
    // takes it.
    #[tokio::test]
    async fn a_waiting_message_whose_feed_ended_stays_for_the_reopened_feed() {
        use crate::outputs::airframes::{message_feed_key, send_waiting, AirframesTarget, Proto, Waiting};
        let (up, _items) = bare_uplink();
        *up.shared.ingests.lock().unwrap() = Some(vec![(XNG_FORMAT.into(), Mode::Ble.as_str().into())]);
        let target = AirframesTarget { host: String::new(), port: 0, proto: Proto::Gateway, station_id: "XX-TEST".into(), station_uuid: None };
        let msgs: Vec<_> = (0..3).map(|n| test_message_n(Mode::Ble, n)).collect();
        let key = message_feed_key(&msgs[0], None, &target);
        // The stream ended, but nothing has noticed: the feed still shows room.
        let (tx, frames) = mpsc::channel(4);
        drop(frames);
        put_feed(&up, &FeedSpec { key: key.clone(), ..test_spec() }, OPEN_OK, Some(tx));
        let mut waiting: std::collections::VecDeque<Waiting> =
            msgs.iter().map(|m| (m.clone(), None, target.clone(), std::time::Instant::now())).collect();
        let (mut via, mut dropped) = (0, 0);
        send_waiting(&up, &mut waiting, &mut via, &mut dropped);
        assert_eq!((waiting.len(), via, dropped), (3, 0, 0), "none lost, none sent past the one that failed");
        send_waiting(&up, &mut waiting, &mut via, &mut dropped);
        assert_eq!((waiting.len(), via, dropped), (0, 3, 0));
        let feed = up.shared.feeds.lock().unwrap().get(&key).unwrap().clone();
        let order: Vec<u64> = feed
            .held
            .lock()
            .unwrap()
            .iter()
            .map(|p| serde_json::from_slice::<Value>(&p[8..]).unwrap()["message"]["frequency_hz"].as_u64().unwrap())
            .collect();
        assert_eq!(order, vec![0, 1, 2], "in order");
    }
}
