//! dumphfdl-compatible HFDL feeder output (`--hfdl-output`): every HFDL
//! message as dumphfdl's `decoded:json` object followed by a newline, sent
//! the way dumphfdl's own `--output` sends it, so software built around
//! dumphfdl (HFDL Observer, acars_router, acarshub) can take xng instead.
//!
//! - UDP: one datagram per message, ending in `\n`. HFDL Observer's listener
//!   splits what it receives on newlines, so the newline is part of the
//!   format, not decoration.
//! - TCP: the same lines on one connection, reconnecting when it drops.
//! - file / stdout: the same lines appended to a file or printed.
//!
//! Targets are written as dumphfdl writes them
//! (`decoded:json:udp:address=HOST,port=PORT`) or in short form
//! (`udp://HOST:PORT`, `HOST:PORT`, `tcp://HOST:PORT`, `-` for stdout).

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::broadcast;
use xng_types::{Message, Mode};

use crate::outputs::dumphfdl_json::format_dumphfdl;

/// Where one `--hfdl-output` sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HfdlSink {
    /// `host:port`, one datagram per message.
    Udp(String),
    /// `host:port`, newline-delimited on one connection.
    Tcp(String),
    /// Append to this file.
    File(PathBuf),
    /// Append to a file named for the local hour or day, as dumphfdl's
    /// `rotate=`: `hfdl.log` becomes `hfdl_20261213.log`.
    RotatingFile(PathBuf, Rotate),
    Stdout,
    /// The target inside, written as dumphfdl's `decoded:text` instead of
    /// JSON.
    Text(Box<HfdlSink>),
}

impl HfdlSink {
    /// Whether this output writes to stdout, in either format.
    pub fn is_stdout(&self) -> bool {
        match self {
            HfdlSink::Stdout => true,
            HfdlSink::Text(inner) => inner.is_stdout(),
            _ => false,
        }
    }

    fn is_text(&self) -> bool {
        matches!(self, HfdlSink::Text(_))
    }
}

static TEXT_UTC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TEXT_MILLIS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// HFDL decode and output settings shared by the command line and station
/// configs (`--hfdl-*`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HfdlSettings {
    /// A record for each MPDU ahead of its LPDUs (dumphfdl `--output-mpdus`).
    pub mpdus: bool,
    /// Records for PDUs that fail their checksum (`--output-corrupted-pdus`).
    pub corrupted_pdus: bool,
    /// A hex dump of each PDU in text output (`--raw-frames`).
    pub raw_frames: bool,
    /// Text output times in UTC (`--utc`).
    pub utc: bool,
    /// Text output times with milliseconds (`--milliseconds`).
    pub milliseconds: bool,
    /// A system table file to use in place of the built-in one.
    pub system_table: Option<PathBuf>,
    /// Where to write a newer system table heard on the air.
    pub system_table_save: Option<PathBuf>,
}

impl HfdlSettings {
    /// Put the settings in force for decoders and outputs started after
    /// this. Fails when the system table file cannot be read.
    pub fn apply(&self) -> Result<(), String> {
        use std::sync::atomic::Ordering;
        xng_mode_hfdl::options::set_parse_options(xng_mode_hfdl::options::ParseOptions {
            mpdus: self.mpdus,
            corrupted: self.corrupted_pdus,
            raw_frames: self.raw_frames,
        });
        TEXT_UTC.store(self.utc, Ordering::Relaxed);
        TEXT_MILLIS.store(self.milliseconds, Ordering::Relaxed);
        if let Some(p) = &self.system_table {
            let table = xng_mode_hfdl::systable::SystemTable::load(p)
                .map_err(|e| format!("HFDL system table {}: {e}", p.display()))?;
            tracing::info!(
                "HFDL system table version {} with {} ground stations from {}",
                table.version,
                table.stations.len(),
                p.display()
            );
            xng_mode_hfdl::options::set_system_table(table);
        }
        if let Some(p) = &self.system_table_save {
            xng_mode_hfdl::options::set_system_table_save(p.clone());
        }
        Ok(())
    }
}

fn text_options() -> crate::outputs::dumphfdl_text::TextOptions {
    use std::sync::atomic::Ordering;
    crate::outputs::dumphfdl_text::TextOptions {
        utc: TEXT_UTC.load(Ordering::Relaxed),
        milliseconds: TEXT_MILLIS.load(Ordering::Relaxed),
    }
}

/// How often a file output starts a new file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rotate {
    Hourly,
    Daily,
}

impl Rotate {
    fn stamp(self, now: chrono::DateTime<chrono::Local>) -> String {
        match self {
            Rotate::Hourly => now.format("_%Y%m%d_%H").to_string(),
            Rotate::Daily => now.format("_%Y%m%d").to_string(),
        }
    }
}

/// The file a rotating output writes for `stamp`: the stamp goes before
/// the extension of the file name, as in dumphfdl.
fn rotated_path(base: &std::path::Path, stamp: &str) -> PathBuf {
    let name = base
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => (&name[..i], &name[i..]),
        _ => (name.as_str(), ""),
    };
    base.with_file_name(format!("{stem}{stamp}{ext}"))
}

fn append(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
}

impl std::fmt::Display for HfdlSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HfdlSink::Udp(t) => write!(f, "udp://{t}"),
            HfdlSink::Tcp(t) => write!(f, "tcp://{t}"),
            HfdlSink::File(p) => write!(f, "file {}", p.display()),
            HfdlSink::RotatingFile(p, Rotate::Hourly) => write!(f, "file {} (hourly)", p.display()),
            HfdlSink::RotatingFile(p, Rotate::Daily) => write!(f, "file {} (daily)", p.display()),
            HfdlSink::Stdout => write!(f, "stdout"),
            HfdlSink::Text(inner) => write!(f, "{inner} as text"),
        }
    }
}

/// `host:port` with a port that parses; IPv6 hosts in brackets.
fn host_port(s: &str) -> Result<String, String> {
    let (host, port) = s
        .rsplit_once(':')
        .ok_or_else(|| format!("`{s}`: expected host:port"))?;
    if host.is_empty() {
        return Err(format!("`{s}`: missing host"));
    }
    port.parse::<u16>()
        .map_err(|_| format!("`{s}`: `{port}` is not a port number"))?;
    Ok(s.to_string())
}

/// `address=HOST,port=PORT` (dumphfdl's udp/tcp options) as `host:port`.
fn address_port(kv: &str) -> Result<String, String> {
    let (mut address, mut port) = (None, None);
    for pair in kv.split(',').filter(|p| !p.is_empty()) {
        match pair.split_once('=') {
            Some(("address", v)) => address = Some(v),
            Some(("port", v)) => port = Some(v),
            _ => return Err(format!("`{pair}`: expected address=HOST,port=PORT")),
        }
    }
    let address = address.ok_or("address not specified")?;
    let port = port.ok_or("port not specified")?;
    // A bare IPv6 address needs brackets to be told from the port.
    if address.contains(':') && !address.starts_with('[') {
        host_port(&format!("[{address}]:{port}"))
    } else {
        host_port(&format!("{address}:{port}"))
    }
}

/// Parse one `--hfdl-output` value.
pub fn parse_sink(spec: &str) -> Result<HfdlSink, String> {
    let spec = spec.trim();
    if spec == "-" {
        return Ok(HfdlSink::Stdout);
    }
    if let Some(t) = spec.strip_prefix("udp://") {
        return host_port(t).map(HfdlSink::Udp);
    }
    if let Some(t) = spec.strip_prefix("tcp://") {
        return host_port(t).map(HfdlSink::Tcp);
    }
    // Text instead of JSON: dumphfdl's decoded:text:..., or text: before
    // any of the short forms.
    if let Some(rest) = spec.strip_prefix("decoded:text:") {
        return parse_sink(&format!("decoded:json:{rest}"))
            .map(|s| HfdlSink::Text(Box::new(s)))
            .map_err(|e| e.replace("decoded:json:", "decoded:text:"));
    }
    if let Some(rest) = spec.strip_prefix("text:") {
        // A bare file name is a file here: a host:port is still UDP.
        let inner = match parse_sink(rest) {
            Ok(s) => s,
            Err(_) if !rest.is_empty() && !rest.contains("://") => {
                HfdlSink::File(PathBuf::from(rest))
            }
            Err(e) => return Err(e),
        };
        return Ok(HfdlSink::Text(Box::new(inner)));
    }
    // dumphfdl: <what>:<format>:<transport>:<options>
    let parts: Vec<&str> = spec.splitn(4, ':').collect();
    if parts.len() >= 3 && matches!(parts[0], "decoded" | "raw") {
        if parts[0] != "decoded" || parts[1] != "json" {
            return Err(format!(
                "`{spec}`: only decoded:json and decoded:text are supported (not {}:{})",
                parts[0], parts[1]
            ));
        }
        let opts = parts.get(3).copied().unwrap_or("");
        return match parts[2] {
            "udp" => address_port(opts).map(HfdlSink::Udp),
            "tcp" => address_port(opts).map(HfdlSink::Tcp),
            "file" => {
                let mut path = None;
                let mut rotate = None;
                for pair in opts.split(',').filter(|p| !p.is_empty()) {
                    match pair.split_once('=') {
                        Some(("path", v)) => path = Some(v),
                        Some(("rotate", "hourly")) => rotate = Some(Rotate::Hourly),
                        Some(("rotate", "daily")) => rotate = Some(Rotate::Daily),
                        Some(("rotate", v)) => {
                            return Err(format!("rotate={v}: expected hourly or daily"))
                        }
                        _ => {
                            return Err(format!(
                                "`{pair}`: expected path=FILE or rotate=hourly|daily"
                            ))
                        }
                    }
                }
                match (path.ok_or("path not specified")?, rotate) {
                    ("-", _) => Ok(HfdlSink::Stdout),
                    (p, None) => Ok(HfdlSink::File(PathBuf::from(p))),
                    (p, Some(r)) => Ok(HfdlSink::RotatingFile(PathBuf::from(p), r)),
                }
            }
            other => Err(format!(
                "`{spec}`: transport `{other}` is not supported (udp, tcp or file)"
            )),
        }
        .map_err(|e| format!("`{spec}`: {e}"));
    }
    host_port(spec).map(HfdlSink::Udp).map_err(|e| {
        format!("{e} (or decoded:json:udp:address=HOST,port=PORT, tcp://HOST:PORT, - for stdout)")
    })
}

/// Parse every `--hfdl-output` value.
pub fn parse_sinks(specs: &[String]) -> Result<Vec<HfdlSink>, String> {
    specs
        .iter()
        .map(|s| parse_sink(s).map_err(|e| format!("hfdl output {e}")))
        .collect()
}

/// One message as dumphfdl sends it: the JSON object and a newline. The
/// station is the message's own ident (dumphfdl `--station-id`). `None` for
/// anything that is not an HFDL frame dumphfdl would print.
pub fn datagram(msg: &Message) -> Option<Vec<u8>> {
    if !sendable(msg) {
        return None;
    }
    let v = format_dumphfdl(msg, Some(msg.source.station.ident.as_str()))?;
    let mut line = v.to_string().into_bytes();
    line.push(b'\n');
    Some(line)
}

/// Verified HFDL frames, and the records for failed PDUs that
/// --hfdl-corrupted-pdus asks for.
fn sendable(msg: &Message) -> bool {
    let failed_pdu = matches!(&msg.body, xng_types::MessageBody::Hfdl { kind, .. } if matches!(kind.as_str(), "pdu-error" | "lpdu-error"));
    msg.mode == Mode::Hfdl && (msg.decode.crc_ok || failed_pdu)
}

/// One message as dumphfdl's text output: the header line, the PDU, and an
/// empty line.
pub fn text_record(msg: &Message) -> Option<Vec<u8>> {
    if !sendable(msg) {
        return None;
    }
    crate::outputs::dumphfdl_text::format_text(msg, text_options()).map(String::into_bytes)
}

/// Time between connection attempts of a TCP target that is down.
const TCP_RETRY: Duration = Duration::from_secs(5);

enum Writer {
    Udp(UdpSocket, std::net::SocketAddr),
    Tcp {
        target: String,
        stream: Option<TcpStream>,
        retry_at: Option<Instant>,
    },
    File(std::fs::File),
    Rotating {
        base: PathBuf,
        rotate: Rotate,
        stamp: String,
        file: std::fs::File,
    },
    Stdout,
}

impl Writer {
    async fn open(sink: &HfdlSink) -> std::io::Result<Self> {
        let sink = match sink {
            HfdlSink::Text(inner) => &**inner,
            other => other,
        };
        Ok(match sink {
            HfdlSink::Udp(t) => {
                // The socket has to be of the target's address family.
                let addr = tokio::net::lookup_host(t.as_str())
                    .await?
                    .next()
                    .ok_or_else(|| {
                        std::io::Error::new(std::io::ErrorKind::NotFound, "no address found")
                    })?;
                let any = if addr.is_ipv6() {
                    "[::]:0"
                } else {
                    "0.0.0.0:0"
                };
                Writer::Udp(UdpSocket::bind(any).await?, addr)
            }
            HfdlSink::Tcp(t) => Writer::Tcp {
                target: t.clone(),
                stream: None,
                retry_at: None,
            },
            HfdlSink::File(p) => Writer::File(append(p)?),
            HfdlSink::RotatingFile(p, rotate) => {
                let stamp = rotate.stamp(chrono::Local::now());
                Writer::Rotating {
                    file: append(&rotated_path(p, &stamp))?,
                    base: p.clone(),
                    rotate: *rotate,
                    stamp,
                }
            }
            HfdlSink::Stdout => Writer::Stdout,
            HfdlSink::Text(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "text inside text",
                ))
            }
        })
    }

    /// Send one line. `Ok(false)` when it was dropped (target down).
    async fn send(&mut self, line: &[u8]) -> std::io::Result<bool> {
        match self {
            // Fire and forget, as dumphfdl: a failed send is reported, never fatal.
            Writer::Udp(socket, target) => match socket.send_to(line, *target).await {
                Ok(_) => Ok(true),
                Err(e) => {
                    tracing::warn!("hfdl output udp://{target}: send failed: {e}");
                    Ok(false)
                }
            },
            Writer::Tcp {
                target,
                stream,
                retry_at,
            } => {
                if stream.is_none() {
                    if retry_at.is_some_and(|t| Instant::now() < t) {
                        return Ok(false);
                    }
                    match tokio::time::timeout(TCP_RETRY, TcpStream::connect(target.as_str())).await
                    {
                        Ok(Ok(s)) => {
                            tracing::info!("hfdl output tcp://{target}: connected");
                            *stream = Some(s);
                            *retry_at = None;
                        }
                        Ok(Err(e)) => {
                            tracing::warn!("hfdl output tcp://{target}: {e}");
                            *retry_at = Some(Instant::now() + TCP_RETRY);
                            return Ok(false);
                        }
                        Err(_) => {
                            tracing::warn!("hfdl output tcp://{target}: connect timed out");
                            *retry_at = Some(Instant::now() + TCP_RETRY);
                            return Ok(false);
                        }
                    }
                }
                let s = stream.as_mut().expect("connected above");
                match s.write_all(line).await {
                    Ok(()) => Ok(true),
                    Err(e) => {
                        tracing::warn!("hfdl output tcp://{target}: {e}, reconnecting");
                        *stream = None;
                        Ok(false)
                    }
                }
            }
            Writer::File(f) => f.write_all(line).map(|()| true),
            Writer::Rotating {
                base,
                rotate,
                stamp,
                file,
            } => {
                let now = rotate.stamp(chrono::Local::now());
                if now != *stamp {
                    *file = append(&rotated_path(base, &now))?;
                    *stamp = now;
                }
                file.write_all(line).map(|()| true)
            }
            Writer::Stdout => {
                let mut out = std::io::stdout().lock();
                out.write_all(line)?;
                out.flush()?;
                Ok(true)
            }
        }
    }
}

/// Send every HFDL message on the bus to `sink` until the bus closes.
pub async fn run(mut rx: broadcast::Receiver<Arc<Message>>, sink: HfdlSink) -> std::io::Result<()> {
    // Say so now: the caller only looks at this task's result at shutdown.
    let mut writer = match Writer::open(&sink).await {
        Ok(w) => w,
        Err(e) => {
            tracing::error!("hfdl output {sink}: {e}; this output is off");
            return Err(std::io::Error::new(
                e.kind(),
                format!("hfdl output {sink}: {e}"),
            ));
        }
    };
    if !sink.is_stdout() {
        tracing::info!(
            "hfdl output (dumphfdl {}) to {sink}",
            if sink.is_text() { "text" } else { "JSON" }
        );
    }
    let mut sent: u64 = 0;
    loop {
        match rx.recv().await {
            Ok(msg) => {
                let record = if sink.is_text() {
                    text_record(&msg)
                } else {
                    datagram(&msg)
                };
                if let Some(line) = record {
                    match writer.send(&line).await {
                        Ok(true) => sent += 1,
                        Ok(false) => {}
                        // Whatever read our stdout went away: stop quietly.
                        // (A named pipe given as a file is reported below.)
                        Err(e)
                            if e.kind() == std::io::ErrorKind::BrokenPipe && sink.is_stdout() =>
                        {
                            break
                        }
                        Err(e) => {
                            tracing::error!("hfdl output {sink}: {e}; this output is off");
                            return Err(e);
                        }
                    }
                }
            }
            Err(broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!("hfdl output {sink} lagged, dropped {n} messages");
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
    tracing::info!("hfdl output to {sink}: {sent} messages sent");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rotating_file_is_named_as_dumphfdl_names_it() {
        use chrono::TimeZone;
        let t = chrono::Local
            .with_ymd_and_hms(2026, 12, 13, 4, 5, 6)
            .unwrap();
        assert_eq!(Rotate::Daily.stamp(t), "_20261213");
        assert_eq!(Rotate::Hourly.stamp(t), "_20261213_04");
        let p = |base: &str, stamp: &str| rotated_path(std::path::Path::new(base), stamp);
        assert_eq!(
            p("/var/log/rx.log", "_20261213"),
            PathBuf::from("/var/log/rx_20261213.log")
        );
        assert_eq!(
            p("/var/log.d/rx", "_20261213"),
            PathBuf::from("/var/log.d/rx_20261213")
        );
        assert_eq!(
            p("rx.a.json", "_20261213_04"),
            PathBuf::from("rx.a_20261213_04.json")
        );
        assert_eq!(
            p("/x/.hidden", "_20261213"),
            PathBuf::from("/x/.hidden_20261213")
        );
    }

    #[tokio::test]
    async fn a_rotating_file_output_writes_the_dated_file() {
        let dir = std::env::temp_dir().join(format!("xng-hfdl-rot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("rx.log");
        let mut w = Writer::open(&HfdlSink::RotatingFile(base.clone(), Rotate::Daily))
            .await
            .unwrap();
        assert!(w.send(b"{}\n").await.unwrap());
        drop(w);
        let want = rotated_path(&base, &Rotate::Daily.stamp(chrono::Local::now()));
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        // The day can turn between the write and the check.
        assert!(
            names.len() == 1 && (names[0] == want || names[0].to_string_lossy().contains("rx_")),
            "{names:?}"
        );
        assert_eq!(std::fs::read(&names[0]).unwrap(), b"{}\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
    use serde_json::{json, Value};
    use xng_types::*;

    fn squitter(mode: Mode) -> Message {
        Message {
            mode,
            timestamp: chrono::DateTime::from_timestamp(1_797_126_267, 14_226_000).unwrap(),
            frequency_hz: 21_931_000,
            signal: SignalQuality {
                rssi_db: Some(-26.9),
                snr_db: Some(15.3),
                ..Default::default()
            },
            decode: DecodeQuality {
                crc_ok: true,
                fec_corrected: None,
                errors: None,
            },
            body: MessageBody::Hfdl {
                kind: "squitter".into(),
                details: json!({
                    "bps": 300, "slot": "S", "gs_id": 4, "frame_index": 2397,
                    "frame_offset": 1, "systable_version": 52,
                    "gs_status": [{ "gs_id": 4, "utc_sync": true,
                        "freqs": [{ "id": 0, "freq": 21931.0 }] }],
                }),
            },
            raw: None,
            source: Provenance {
                station: StationIdentity::new("CO-CYTZ-TEST"),
                app: AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        }
    }

    #[test]
    fn parses_dumphfdl_and_short_targets() {
        let udp = HfdlSink::Udp("127.0.0.1:5542".into());
        assert_eq!(
            parse_sink("decoded:json:udp:address=127.0.0.1,port=5542"),
            Ok(udp.clone())
        );
        assert_eq!(parse_sink("udp://127.0.0.1:5542"), Ok(udp.clone()));
        assert_eq!(parse_sink("127.0.0.1:5542"), Ok(udp));
        assert_eq!(
            parse_sink("decoded:json:tcp:address=feed.airframes.io,port=5556"),
            Ok(HfdlSink::Tcp("feed.airframes.io:5556".into()))
        );
        assert_eq!(
            parse_sink("decoded:json:udp:address=::1,port=5542"),
            Ok(HfdlSink::Udp("[::1]:5542".into()))
        );
        assert_eq!(
            parse_sink("decoded:json:file:path=/tmp/hfdl.log,rotate=daily"),
            Ok(HfdlSink::RotatingFile(
                "/tmp/hfdl.log".into(),
                Rotate::Daily
            ))
        );
        assert_eq!(
            parse_sink("decoded:json:file:path=/tmp/hfdl.log,rotate=hourly"),
            Ok(HfdlSink::RotatingFile(
                "/tmp/hfdl.log".into(),
                Rotate::Hourly
            ))
        );
        assert!(parse_sink("decoded:json:file:path=/tmp/hfdl.log,rotate=weekly").is_err());
        assert_eq!(
            parse_sink("decoded:json:file:path=/tmp/hfdl.log"),
            Ok(HfdlSink::File("/tmp/hfdl.log".into()))
        );
        assert_eq!(parse_sink("decoded:json:file:path=-"), Ok(HfdlSink::Stdout));
        assert_eq!(parse_sink("-"), Ok(HfdlSink::Stdout));
    }

    #[test]
    fn parses_text_targets() {
        let text = |s: HfdlSink| Ok(HfdlSink::Text(Box::new(s)));
        assert_eq!(
            parse_sink("decoded:text:udp:address=h,port=1"),
            text(HfdlSink::Udp("h:1".into()))
        );
        assert_eq!(
            parse_sink("decoded:text:file:path=/tmp/hfdl.txt,rotate=daily"),
            text(HfdlSink::RotatingFile(
                "/tmp/hfdl.txt".into(),
                Rotate::Daily
            ))
        );
        assert_eq!(
            parse_sink("text:/tmp/hfdl.txt"),
            text(HfdlSink::File("/tmp/hfdl.txt".into()))
        );
        let stdout = parse_sink("decoded:text:file:path=-").unwrap();
        assert!(stdout.is_stdout() && stdout.is_text());
        assert!(!parse_sink("-").unwrap().is_text());
    }

    #[test]
    fn rejects_what_it_cannot_send() {
        for bad in [
            "decoded:text:zmq:mode=server,endpoint=tcp://*:5555",
            "decoded:basestation:tcp:address=h,port=1",
            "raw:json:udp:address=h,port=1",
            "decoded:json:zmq:mode=server,endpoint=tcp://*:5555",
            "decoded:json:udp:address=h",
            "decoded:json:udp:port=1",
            "decoded:json:udp:address=h,port=x",
            "host-without-port",
            "udp://:5542",
        ] {
            assert!(parse_sink(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn datagram_is_one_json_line_with_the_station() {
        let d = datagram(&squitter(Mode::Hfdl)).unwrap();
        assert_eq!(d.iter().filter(|&&b| b == b'\n').count(), 1);
        assert_eq!(d.last(), Some(&b'\n'));
        let v: Value = serde_json::from_slice(&d).unwrap();
        let h = &v["hfdl"];
        assert_eq!(h["station"], "CO-CYTZ-TEST");
        assert_eq!(h["t"], json!({ "sec": 1_797_126_267, "usec": 14_226 }));
        assert_eq!(h["freq"], 21_931_000);
        assert_eq!(h["slot"], "S");
        assert_eq!(h["spdu"]["src"]["id"], 4);

        assert!(datagram(&squitter(Mode::Vdl2)).is_none(), "HFDL only");
        let mut bad = squitter(Mode::Hfdl);
        bad.decode.crc_ok = false;
        assert!(datagram(&bad).is_none(), "verified frames only");
    }

    /// `--udp` sends HFDL in this shape too: before, it sent only the frames
    /// that carried ACARS, in acarsdec's shape, which nothing that takes HFDL
    /// reads.
    #[test]
    fn plain_udp_output_sends_hfdl_as_dumphfdl() {
        let m = squitter(Mode::Hfdl);
        assert_eq!(crate::outputs::acarsdec_json::udp_payload(&m), datagram(&m));
        assert!(datagram(&m).is_some());

        // HFDL ACARS that arrived without its link layer (`xng extern`)
        // cannot be a dumphfdl record; `--udp` keeps sending it as acarsdec.
        let mut m = squitter(Mode::Hfdl);
        m.body = MessageBody::Acars(AcarsCore {
            mode: '2',
            label: "H1".into(),
            text: "TEST".into(),
            ..Default::default()
        });
        assert!(datagram(&m).is_none());
        let v: Value =
            serde_json::from_slice(&crate::outputs::acarsdec_json::udp_payload(&m).unwrap())
                .unwrap();
        assert_eq!(v["label"], "H1");
    }

    #[tokio::test]
    async fn udp_sends_one_datagram_per_message() {
        let listener = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = listener.local_addr().unwrap().to_string();
        let (tx, rx) = broadcast::channel(8);
        let task = tokio::spawn(run(rx, HfdlSink::Udp(target)));
        tokio::time::sleep(Duration::from_millis(50)).await;
        tx.send(Arc::new(squitter(Mode::Vdl2))).unwrap();
        tx.send(Arc::new(squitter(Mode::Hfdl))).unwrap();
        tx.send(Arc::new(squitter(Mode::Hfdl))).unwrap();
        let mut buf = vec![0u8; 65536];
        for _ in 0..2 {
            let n = tokio::time::timeout(Duration::from_secs(2), listener.recv(&mut buf))
                .await
                .expect("datagram within 2s")
                .unwrap();
            assert_eq!(buf[n - 1], b'\n');
            let v: Value = serde_json::from_slice(&buf[..n]).unwrap();
            assert!(v["hfdl"]["spdu"].is_object());
        }
        drop(tx);
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn udp_reaches_an_ipv6_target() {
        // Skip where the host has no IPv6 loopback.
        let Ok(listener) = UdpSocket::bind("[::1]:0").await else {
            return;
        };
        let port = listener.local_addr().unwrap().port();
        let sink = parse_sink(&format!("decoded:json:udp:address=::1,port={port}")).unwrap();
        let (tx, rx) = broadcast::channel(8);
        let task = tokio::spawn(run(rx, sink));
        tokio::time::sleep(Duration::from_millis(50)).await;
        tx.send(Arc::new(squitter(Mode::Hfdl))).unwrap();
        let mut buf = vec![0u8; 65536];
        let n = tokio::time::timeout(Duration::from_secs(2), listener.recv(&mut buf))
            .await
            .expect("datagram within 2s")
            .unwrap();
        assert_eq!(buf[n - 1], b'\n');
        drop(tx);
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_opened_is_an_error() {
        let (_tx, rx) = broadcast::channel::<Arc<Message>>(8);
        let sink = HfdlSink::File("/nonexistent-dir-for-xng-test/hfdl.log".into());
        assert!(run(rx, sink).await.is_err());
    }

    #[tokio::test]
    async fn tcp_sends_lines_and_survives_a_dead_target() {
        use tokio::io::AsyncBufReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = listener.local_addr().unwrap().to_string();
        let (tx, rx) = broadcast::channel(8);
        let task = tokio::spawn(run(rx, HfdlSink::Tcp(target)));
        tokio::time::sleep(Duration::from_millis(50)).await;
        tx.send(Arc::new(squitter(Mode::Hfdl))).unwrap();
        let (stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .expect("connection within 2s")
            .unwrap();
        let mut lines = tokio::io::BufReader::new(stream).lines();
        let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .expect("line within 2s")
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["hfdl"]["station"], "CO-CYTZ-TEST");
        drop(tx);
        task.await.unwrap().unwrap();

        // Nothing listening: messages are dropped, the output keeps running.
        let dead = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().to_string()
        };
        let (tx, rx) = broadcast::channel(8);
        let task = tokio::spawn(run(rx, HfdlSink::Tcp(dead)));
        tokio::time::sleep(Duration::from_millis(50)).await;
        tx.send(Arc::new(squitter(Mode::Hfdl))).unwrap();
        tx.send(Arc::new(squitter(Mode::Hfdl))).unwrap();
        drop(tx);
        task.await.unwrap().unwrap();
    }
}
