//! `xng extern` — second-class wrapped external decoders: spawn a child
//! decoder (or read stdin) and normalize its JSON output onto the bus,
//! so wrapped decoders get every xng output (feeds, JSONL,
//! console) and the xng-acars application layer.

use crate::bus::{MessageBus, WeakBus};
use crate::engine::EngineState;
use crate::runtime::{self, OutputConfig};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use tokio::io::{AsyncBufReadExt, BufReader};
use xng_types::{
    AcarsCore, AppInfo, DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality,
    StationIdentity,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ExternFormat {
    Dumphfdl,
    Dumpvdl2,
    Acarsdec,
    /// Open Drone ID frames as hex lines (see `extern_odid`).
    Odid,
    /// The serial output of an xng-mini board (see `extern_mini`).
    Mini,
}

impl std::str::FromStr for ExternFormat {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "dumphfdl" | "hfdl" => Ok(Self::Dumphfdl),
            "dumpvdl2" | "vdl2" => Ok(Self::Dumpvdl2),
            "acarsdec" | "acars" => Ok(Self::Acarsdec),
            "odid" | "rid" | "remote-id" | "open-drone-id" => Ok(Self::Odid),
            "mini" | "xng-mini" => Ok(Self::Mini),
            other => Err(format!("unknown extern format: {other}")),
        }
    }
}

/// Find the first object under `key` anywhere in the JSON tree.
fn find_object<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(map) => {
            if let Some(found) = map.get(key) {
                return Some(found);
            }
            map.values().find_map(|child| find_object(child, key))
        }
        Value::Array(items) => items.iter().find_map(|child| find_object(child, key)),
        _ => None,
    }
}

fn str_of<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| v.get(*k).and_then(Value::as_str))
}

fn char_of(v: &Value, keys: &[&str]) -> Option<char> {
    str_of(v, keys).and_then(|s| s.chars().next())
}

/// Parse one JSON line from an external decoder into a normalized
/// message. Tolerant: unknown layouts still produce a raw event.
pub fn parse_line(line: &str, format: ExternFormat, station: &StationIdentity) -> Option<Message> {
    match format {
        ExternFormat::Odid => return super::extern_odid::parse_line(line, station),
        ExternFormat::Mini => return super::extern_mini::Input::default().parse_line(line, station).into_iter().next(),
        _ => {}
    }
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let (mode, envelope) = match format {
        ExternFormat::Dumphfdl => (Mode::Hfdl, v.get("hfdl").unwrap_or(&v)),
        ExternFormat::Dumpvdl2 => (Mode::Vdl2, v.get("vdl2").unwrap_or(&v)),
        ExternFormat::Acarsdec => (Mode::AcarsPoa, &v),
        ExternFormat::Odid | ExternFormat::Mini => unreachable!("handled above"),
    };

    // Timestamp: {"t":{"sec","usec"}} or float "timestamp".
    let timestamp: DateTime<Utc> = envelope
        .get("t")
        .and_then(|t| {
            let sec = t.get("sec")?.as_i64()?;
            let usec = t.get("usec").and_then(Value::as_i64).unwrap_or(0);
            Utc.timestamp_opt(sec, (usec * 1000) as u32).single()
        })
        .or_else(|| {
            let ts = envelope.get("timestamp")?.as_f64()?;
            Utc.timestamp_opt(ts as i64, ((ts.fract()) * 1e9) as u32).single()
        })
        .unwrap_or_else(Utc::now);

    // Frequency: Hz int (dumphfdl/dumpvdl2) or MHz float (acarsdec).
    let frequency_hz = envelope
        .get("freq")
        .and_then(|f| {
            if let Some(hz) = f.as_u64() {
                Some(if hz < 1_000_000 { (f.as_f64()? * 1e6) as u64 } else { hz })
            } else {
                f.as_f64().map(|mhz| (mhz * 1e6) as u64)
            }
        })
        .unwrap_or(0);

    let signal = SignalQuality {
        rssi_db: envelope
            .get("sig_level")
            .or_else(|| envelope.get("level"))
            .and_then(Value::as_f64)
            .map(|x| x as f32),
        noise_db: envelope.get("noise_level").and_then(Value::as_f64).map(|x| x as f32),
        freq_skew_hz: envelope.get("freq_skew").and_then(Value::as_f64).map(|x| x as f32),
        ..Default::default()
    };

    // ACARS content anywhere in the tree.
    let acars = if format == ExternFormat::Acarsdec {
        Some(envelope)
    } else {
        find_object(envelope, "acars")
    };
    let body = match acars {
        Some(a) if a.get("label").is_some() => {
            let label = str_of(a, &["label"]).unwrap_or("").to_string();
            let text = str_of(a, &["text", "msg_text"]).unwrap_or("").to_string();
            let block_id = char_of(a, &["blk_id", "block_id"]);
            let downlink = block_id.map(|c| c.is_ascii_digit()).unwrap_or(false);
            let appdec = xng_acars::decode(&label, &text, downlink);
            let app = appdec.app_value(downlink);
            MessageBody::Acars(AcarsCore {
                mode: char_of(a, &["mode"]).unwrap_or('2'),
                tail: str_of(a, &["reg", "tail"]).map(|s| s.trim_start_matches('.').to_string()),
                label,
                sublabel: appdec.sublabel.or(str_of(a, &["sublabel"]).map(String::from)),
                mfi: appdec.mfi.or(str_of(a, &["mfi"]).map(String::from)),
                block_id,
                ack: match a.get("ack") {
                    Some(Value::Bool(false)) => None,
                    Some(Value::String(s)) => s.chars().next(),
                    _ => None,
                },
                flight: str_of(a, &["flight"]).map(String::from),
                msg_num: str_of(a, &["msg_num", "msgno"]).map(String::from),
                text,
                more_to_come: false,
                reassembled: false,
                assstat: str_of(a, &["assstat"]).map(String::from),
                app,
                link: None,
            })
        }
        _ => MessageBody::Hfdl {
            kind: "extern".into(),
            details: envelope.clone(),
        },
    };
    let crc_ok = acars
        .and_then(|a| a.get("err").map(|e| e != &Value::Bool(true)))
        .unwrap_or(true);

    Some(Message {
        mode,
        timestamp,
        frequency_hz,
        signal,
        decode: DecodeQuality { crc_ok, fec_corrected: None, errors: None },
        body,
        raw: None,
        source: Provenance {
            station: station.clone(),
            app: AppInfo::xng(),
            sdr: None,
            channel: None,
        },
    })
}

pub(crate) type OutputTask = tokio::task::JoinHandle<Result<(), std::io::Error>>;

/// The running outputs. The TCP servers are held apart: they never end on
/// their own, and a wrapped input must still exit when it runs out.
pub(crate) struct Outputs {
    tasks: Vec<(&'static str, OutputTask)>,
    servers: Vec<OutputTask>,
}

/// Start the configured outputs, the same set a decode session gets, except
/// the sonde and Airband ones: nothing here produces sondes, so the tracker
/// would only prune the history of the station that does, and the audio hub
/// is process-wide, so its audio is not this session's to forward.
pub(crate) fn spawn_outputs(bus: &MessageBus, outputs: &OutputConfig, station: &StationIdentity) -> Outputs {
    if outputs.metrics.is_some() {
        tracing::warn!("--metrics is ignored here: a wrapped decoder or packet capture has no channel statistics");
    }
    if outputs.sonde.configured() {
        tracing::warn!("the sonde outputs are ignored here: a wrapped decoder or packet capture has no radiosondes");
    }
    if outputs.airband != Default::default() {
        tracing::warn!("the airband outputs are ignored here: a wrapped decoder or packet capture has no audio");
    }
    let rest = OutputConfig {
        sbs: None,
        beast: None,
        uat_raw: None,
        uat_json: None,
        nmea_tcp: None,
        sonde: Default::default(),
        airband: Default::default(),
        ..outputs.clone()
    };
    Outputs {
        tasks: runtime::spawn_named_outputs(bus, &rest, station, &[]),
        servers: runtime::spawn_servers(bus, outputs),
    }
}

/// A runtime for a wrapped input or a capture: at least two workers, so an
/// output stuck in a write doesn't stop the timers and signals on one CPU.
pub(crate) fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    tokio::runtime::Builder::new_multi_thread().worker_threads(cpus.max(2)).enable_all().build()
}

/// How long the outputs get, together, to send what is left once the input
/// has ended. SondeHub uploads on a 15 s interval.
const DRAIN: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 3 } else { 20 });

/// Close the bus, let the outputs drain (for at most [`DRAIN`]), then stop
/// the servers.
pub(crate) async fn finish_outputs(bus: MessageBus, outputs: Outputs) {
    drop(bus);
    let report = |done: Result<std::io::Result<()>, tokio::task::JoinError>| match done {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!("output error: {e}"),
        Err(e) => tracing::warn!("output task failed: {e}"),
    };
    let deadline = tokio::time::Instant::now() + DRAIN;
    // One moment for all the abandoned outputs together, not one each.
    let grace = deadline + std::time::Duration::from_secs(1);
    for (name, mut t) in outputs.tasks {
        match tokio::time::timeout_at(deadline, &mut t).await {
            Ok(done) => report(done),
            Err(_) => {
                t.abort();
                // A blocked write can't be aborted, so wait only a moment.
                let _ = tokio::time::timeout_at(grace, t).await;
                tracing::warn!("{name} output did not finish within {}s; abandoned", DRAIN.as_secs());
            }
        }
    }
    if !outputs.servers.is_empty() {
        // shortcut: each server's client writers are detached tasks, so they
        // get a fixed moment to send what is queued; join them if the servers
        // ever learn to end with the bus.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    for t in outputs.servers {
        // One already finished could not bind its address.
        if t.is_finished() {
            report(t.await);
        } else {
            t.abort();
            // Its listener holds the address until the task is gone.
            let _ = t.await;
        }
    }
}

/// Read decoder JSON lines from `reader` onto the bus until it ends or
/// `stop` is set. Returns how many messages were normalized.
async fn pump_lines<R: tokio::io::AsyncRead + Unpin>(
    reader: R,
    format: ExternFormat,
    station: &StationIdentity,
    bus: &MessageBus,
    stop: &AtomicBool,
) -> std::io::Result<u64> {
    // Bytes, because a board's serial port may open with noise, which must not
    // end the session. From a decoder, text that is not UTF-8 is an error.
    let mut lines = BufReader::new(reader).split(b'\n');
    let mut poll = tokio::time::interval(std::time::Duration::from_millis(100));
    let mut count = 0;
    // Open Drone ID lines are stateful (a sender's ID arrives separately
    // from its position); the state lives exactly as long as this input.
    let mut odid = super::extern_odid::Input::default();
    let mut mini = super::extern_mini::Input::default();
    loop {
        tokio::select! {
            line = lines.next_segment() => match line? {
                Some(line) => {
                    let line = match format {
                        ExternFormat::Mini => String::from_utf8_lossy(&line).into_owned(),
                        _ => String::from_utf8(line)
                            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?,
                    };
                    let msgs = match format {
                        ExternFormat::Odid => odid.parse_line(&line, station).into_iter().collect(),
                        ExternFormat::Mini => mini.parse_line(&line, station),
                        _ => parse_line(&line, format, station).into_iter().collect::<Vec<_>>(),
                    };
                    for msg in msgs {
                        bus.publish(msg);
                        count += 1;
                    }
                }
                None => return Ok(count),
            },
            _ = poll.tick() => {
                if stop.load(Ordering::Relaxed) {
                    return Ok(count);
                }
            }
        }
    }
}

/// Start the decoder. `windowless` keeps Windows from opening a console
/// window for it when the caller is a GUI app.
/// A GUI caller also has no terminal for the decoder's own messages, so
/// its stderr is piped for [`stderr_tail`] instead of inherited.
fn spawn_child(command: &[String], windowless: bool) -> anyhow::Result<tokio::process::Child> {
    tracing::info!("spawning: {}", command.join(" "));
    let mut cmd = tokio::process::Command::new(&command[0]);
    cmd.args(&command[1..]).stdout(std::process::Stdio::piped()).kill_on_drop(true);
    if windowless {
        cmd.stderr(std::process::Stdio::piped());
    }
    #[cfg(windows)]
    if windowless {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn().map_err(|e| anyhow::anyhow!("could not start {:?}: {e}", command[0]))
}

/// How many of the decoder's last stderr lines an error message carries.
const STDERR_TAIL_LINES: usize = 6;

/// Follow a piped stderr in the background, logging each line and keeping
/// the last few: they are what says why a decoder gave up.
type StderrTail = Arc<Mutex<std::collections::VecDeque<String>>>;

fn stderr_tail(child: &mut tokio::process::Child) -> (StderrTail, Option<tokio::task::JoinHandle<()>>) {
    let tail: StderrTail = Arc::default();
    let reader = child.stderr.take().map(|stderr| {
        let tail = tail.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let line = line.trim_end().to_string();
                if line.is_empty() {
                    continue;
                }
                tracing::info!("decoder: {line}");
                let mut t = tail.lock().unwrap();
                if t.len() == STDERR_TAIL_LINES {
                    t.pop_front();
                }
                t.push_back(line);
            }
        })
    });
    (tail, reader)
}

/// Pump a spawned decoder until it exits or `stop` is set (then it is
/// killed). Returns the message count and, when the decoder ended on its
/// own, how it exited.
async fn pump_child(
    mut child: tokio::process::Child,
    format: ExternFormat,
    station: &StationIdentity,
    bus: &MessageBus,
    stop: &AtomicBool,
) -> std::io::Result<(u64, Option<std::process::ExitStatus>)> {
    let stdout = child.stdout.take().expect("piped stdout");
    let count = pump_lines(stdout, format, station, bus, stop).await;
    if stop.load(Ordering::Relaxed) || count.is_err() {
        let _ = child.kill().await;
        return Ok((count?, None));
    }
    // A decoder can close its output and keep running, so watch `stop` here too.
    let mut poll = tokio::time::interval(std::time::Duration::from_millis(100));
    loop {
        tokio::select! {
            status = child.wait() => return Ok((count?, status.ok())),
            _ = poll.tick() => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
            }
        }
    }
    let _ = child.kill().await;
    Ok((count?, None))
}

pub fn run(
    format: ExternFormat,
    command: &[String],
    station_ident: String,
    outputs: OutputConfig,
) -> anyhow::Result<()> {
    let station = StationIdentity::new(station_ident);
    let rt = runtime()?;
    let result = rt.block_on(async {
        let bus = MessageBus::new();
        let tasks = spawn_outputs(&bus, &outputs, &station);
        let stop = Arc::new(AtomicBool::new(false));
        // A second Ctrl-C quits if an output cannot drain.
        crate::runtime::spawn_interrupt_handler(stop.clone(), "extern");
        let pumped = if command.is_empty() {
            tracing::info!("reading external decoder JSON from stdin");
            pump_lines(tokio::io::stdin(), format, &station, &bus, &stop).await
        } else {
            pump_child(spawn_child(command, false)?, format, &station, &bus, &stop).await.map(|(count, _)| count)
        };
        // What was read before an input error is still delivered; the error
        // then fails the run.
        finish_outputs(bus, tasks).await;
        let count = pumped?;
        tracing::info!("extern session: {count} message(s) normalized");
        Ok(())
    });
    // A read of a quiet stdin cannot be cancelled; do not wait for it.
    rt.shutdown_background();
    result
}

/// A wrapped external decoder running in the background, for front ends
/// that show its messages themselves: the same normalization and outputs
/// as `xng extern`, without the CLI's console or Ctrl-C handling.
pub struct ExternSession {
    bus: WeakBus,
    first_rx: Mutex<Option<broadcast::Receiver<Arc<Message>>>>,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<EngineState>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ExternSession {
    /// Spawn `command` and start normalizing its JSON output. Fails if the
    /// command cannot be started.
    pub fn start(
        format: ExternFormat,
        command: Vec<String>,
        station_ident: String,
        outputs: OutputConfig,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(!command.is_empty(), "no decoder command given");
        let station = StationIdentity::new(station_ident);
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(EngineState::Running));
        // The worker reports whether the decoder started, with the bus
        // handles when it did.
        type Ready = anyhow::Result<(WeakBus, broadcast::Receiver<Arc<Message>>)>;
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Ready>();
        let thread = std::thread::Builder::new().name("xng-extern".into()).spawn({
            let (stop, state) = (stop.clone(), state.clone());
            move || {
                let rt = match runtime() {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.into()));
                        return;
                    }
                };
                let result: anyhow::Result<()> = rt.block_on(async {
                    let mut child = match spawn_child(&command, true) {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return Ok(());
                        }
                    };
                    let (said, said_reader) = stderr_tail(&mut child);
                    let bus = MessageBus::new();
                    let _ = ready_tx.send(Ok((bus.downgrade(), bus.subscribe())));
                    let tasks = spawn_outputs(&bus, &outputs, &station);
                    let pumped = pump_child(child, format, &station, &bus, &stop).await;
                    finish_outputs(bus, tasks).await;
                    let (count, status) = pumped?;
                    tracing::info!("extern session: {count} message(s) normalized");
                    match status {
                        Some(s) if !s.success() => {
                            // The reader ends when the decoder's stderr
                            // closes; give it a moment to take in the
                            // last lines.
                            if let Some(r) = said_reader {
                                let _ = tokio::time::timeout(std::time::Duration::from_secs(1), r).await;
                            }
                            let said: Vec<String> = said.lock().unwrap().iter().cloned().collect();
                            let why = if said.is_empty() {
                                String::new()
                            } else {
                                format!(": {}", said.join(" | "))
                            };
                            anyhow::bail!("{} stopped ({s}) after {count} message(s){why}", command[0])
                        }
                        _ => Ok(()),
                    }
                });
                *state.lock().unwrap() = match result {
                    Ok(()) => EngineState::Finished,
                    Err(e) => EngineState::Failed(format!("{e:#}")),
                };
                rt.shutdown_background();
            }
        })?;
        let (bus, rx) = ready_rx
            .recv()
            .map_err(|_| anyhow::anyhow!("the decoder worker ended before starting"))??;
        Ok(Self { bus, first_rx: Mutex::new(Some(rx)), stop, state, thread: Some(thread) })
    }

    /// Subscribe to normalized messages. The first call returns a receiver
    /// attached before the decoder produced anything.
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Message>> {
        if let Some(rx) = self.first_rx.lock().unwrap().take() {
            return rx;
        }
        self.bus.subscribe().unwrap_or_else(|| broadcast::channel(1).1)
    }

    /// Ask the decoder to stop; it is killed and the outputs drain.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn state(&self) -> EngineState {
        self.state.lock().unwrap().clone()
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }
}

impl Drop for ExternSession {
    /// Never leave the wrapped decoder running behind a dropped session.
    fn drop(&mut self) {
        self.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outputs::console;

    fn station() -> StationIdentity {
        StationIdentity::new("XX-TEST")
    }

    #[test]
    fn parses_dumphfdl_acars() {
        let line = r#"{"hfdl":{"app":{"name":"dumphfdl","ver":"1.6.0"},"station":"XX","t":{"sec":1717000000,"usec":250000},"freq":10063000,"bit_rate":1800,"sig_level":-18.5,"noise_level":-39.1,"lpdu":{"src":{"type":"Aircraft"},"hfnpdu":{"type":"ACARS","acars":{"err":false,"mode":"2","reg":".N471XG","ack":"!","label":"H1","blk_id":"3","msg_num":"M42A","flight":"UA0042","text":"POSN 4737.2N"}}}}}"#;
        let m = parse_line(line, ExternFormat::Dumphfdl, &station()).unwrap();
        assert_eq!(m.mode, Mode::Hfdl);
        assert_eq!(m.frequency_hz, 10_063_000);
        assert_eq!(m.signal.rssi_db, Some(-18.5));
        let MessageBody::Acars(a) = &m.body else { panic!("expected acars") };
        assert_eq!(a.tail.as_deref(), Some("N471XG"));
        assert_eq!(a.label, "H1");
        assert_eq!(a.flight.as_deref(), Some("UA0042"));
    }

    #[test]
    fn parses_acarsdec_flat() {
        let line = r#"{"timestamp":1717000123.456,"station_id":"XX","channel":2,"freq":131.550,"level":-21.0,"error":0,"mode":"2","label":"B6","block_id":"4","ack":false,"tail":"VT-ANB","flight":"AI0142","msgno":"M11A","text":"/BOMASAI.ADS.VT-ANB072501A070A988CA73248F0E5DC10200000F5EE1ABC000102B885E0A19F5","end":true}"#;
        let m = parse_line(line, ExternFormat::Acarsdec, &station()).unwrap();
        assert_eq!(m.mode, Mode::AcarsPoa);
        assert_eq!(m.frequency_hz, 131_550_000);
        let MessageBody::Acars(a) = &m.body else { panic!() };
        assert_eq!(a.label, "B6");
        // The xng application layer runs on wrapped output too.
        assert_eq!(a.app.as_ref().unwrap()["app"], "adsc");
    }

    #[test]
    fn parses_dumpvdl2_avlc_acars() {
        let line = r#"{"vdl2":{"app":{"name":"dumpvdl2"},"t":{"sec":1717000200,"usec":1000},"freq":136975000,"sig_level":-25.2,"freq_skew":1.2,"avlc":{"src":{"addr":"A1B2C3"},"dst":{"addr":"10A234"},"acars":{"err":false,"mode":"2","reg":".N818WX","label":"Q0","blk_id":"A","text":""}}}}"#;
        let m = parse_line(line, ExternFormat::Dumpvdl2, &station()).unwrap();
        assert_eq!(m.mode, Mode::Vdl2);
        assert_eq!(m.frequency_hz, 136_975_000);
        let MessageBody::Acars(a) = &m.body else { panic!() };
        assert_eq!(a.tail.as_deref(), Some("N818WX"));
    }

    #[test]
    fn non_acars_becomes_raw_event() {
        let line = r#"{"hfdl":{"t":{"sec":1717000300},"freq":10063000,"spdu":{"gs":{"id":7}}}}"#;
        let m = parse_line(line, ExternFormat::Dumphfdl, &station()).unwrap();
        assert!(matches!(m.body, MessageBody::Hfdl { .. }));
    }

    fn quiet() -> OutputConfig {
        OutputConfig {
            console: console::ConsoleFormat::Off,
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
            zmq: vec![],
            display: vec![],
            airframes: None,
            own_ship_mmsi: None,
            sonde: Default::default(),
            airband: Default::default(),
        }
    }

    fn wait(s: &ExternSession) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !s.is_finished() {
            assert!(std::time::Instant::now() < deadline, "session should finish");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_session_normalizes_a_decoder_and_finishes() {
        let line = r#"{"timestamp":1717000123.4,"freq":131.550,"mode":"2","label":"H1","block_id":"4","tail":"N1","text":"HI"}"#;
        let cmd = vec!["sh".to_string(), "-c".to_string(), format!("echo '{line}'; echo junk")];
        let s = ExternSession::start(ExternFormat::Acarsdec, cmd, "XX-TEST".into(), quiet()).unwrap();
        let mut rx = s.subscribe();
        wait(&s);
        assert_eq!(s.state(), EngineState::Finished);
        let m = rx.try_recv().expect("one message");
        assert_eq!(m.frequency_hz, 131_550_000);
        assert!(matches!(rx.try_recv(), Err(broadcast::error::TryRecvError::Closed)));
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_decoder_is_reported() {
        let script = "echo 'unable to open device 0' >&2; exit 3";
        let cmd = vec!["sh".to_string(), "-c".to_string(), script.to_string()];
        let s = ExternSession::start(ExternFormat::Acarsdec, cmd, "XX-TEST".into(), quiet()).unwrap();
        wait(&s);
        let EngineState::Failed(e) = s.state() else { panic!("expected a failure") };
        assert!(e.contains("stopped"), "{e}");
        // What the decoder said on stderr is the reason the user needs.
        assert!(e.contains("unable to open device 0"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn stop_kills_a_decoder_that_never_ends() {
        let cmd = vec!["sh".to_string(), "-c".to_string(), "exec sleep 600".to_string()];
        let s = ExternSession::start(ExternFormat::Acarsdec, cmd, "XX-TEST".into(), quiet()).unwrap();
        s.stop();
        wait(&s);
        assert_eq!(s.state(), EngineState::Finished);
    }

    #[cfg(unix)]
    #[test]
    fn a_server_output_is_served_and_does_not_outlive_the_input() {
        use std::io::{BufRead, Read};
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = free.local_addr().unwrap().to_string();
        drop(free);
        // The decoder speaks only once the client is connected.
        let go = std::env::temp_dir().join(format!("xng-extern-go-{}", std::process::id()));
        let _ = std::fs::remove_file(&go);
        let line = r#"{"hfdl":{"position":{"icao":"ABCDEF","lat":51.5,"lon":-0.12}}}"#;
        let script = format!("while [ ! -e '{}' ]; do sleep 0.05; done; echo '{line}'", go.display());
        let cmd = vec!["sh".to_string(), "-c".to_string(), script];
        let outputs = OutputConfig { sbs: Some(addr.clone()), ..quiet() };
        let s = ExternSession::start(ExternFormat::Dumphfdl, cmd, "XX-TEST".into(), outputs).unwrap();
        let client = (0..100).find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::net::TcpStream::connect(&addr).ok()
        });
        // Let the server take the client before the message is published.
        std::thread::sleep(std::time::Duration::from_millis(200));
        std::fs::write(&go, "").unwrap();
        let mut client = std::io::BufReader::new(client.expect("nothing listens on the --sbs address"));
        client.get_ref().set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
        let mut got = String::new();
        client.read_line(&mut got).unwrap();
        assert!(got.starts_with("MSG,3,1,1,ABCDEF,"), "{got}");
        wait(&s);
        assert_eq!(s.state(), EngineState::Finished);
        assert_eq!(client.read(&mut [0u8; 1]).unwrap(), 0, "the server closes the client");
        let _ = std::fs::remove_file(&go);
    }

    // The audio hub is process-wide: another session's audio is not this
    // session's to forward.
    #[cfg(unix)]
    #[test]
    fn a_wrapped_session_does_not_forward_the_audio_hub() {
        use crate::airband::hub::{hub, AudioEvent, ChannelMeta, StreamId};
        let sink = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        sink.set_read_timeout(Some(std::time::Duration::from_millis(300))).unwrap();
        let airband = crate::airband::AirbandOutputs {
            udp: vec![sink.local_addr().unwrap().to_string()],
            ..Default::default()
        };
        let cmd = vec!["sh".to_string(), "-c".to_string(), "sleep 30".to_string()];
        let outputs = OutputConfig { airband, ..quiet() };
        let s = ExternSession::start(ExternFormat::Acarsdec, cmd, "XX-TEST".into(), outputs).unwrap();
        // Another session's transmission ends, again and again, so one lands
        // after the output has subscribed.
        for _ in 0..10 {
            hub().publish(AudioEvent::Close {
                stream: StreamId::Channel(118_300_000),
                chan: Arc::new(ChannelMeta { freq_hz: 118_300_000, ..ChannelMeta::mix() }),
                tx: 1,
                at: Utc::now(),
                duration_s: 1.0,
                peak_dbfs: -20.0,
                noise_dbfs: -60.0,
            });
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let mut buf = [0u8; 64];
        assert!(sink.recv_from(&mut buf).is_err(), "the session forwarded another session's audio");
        drop(s);
    }

    // A blocked write can't be cancelled; the drain limit still has to hold.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_output_stuck_in_a_write_does_not_hold_up_the_end() {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let (started_tx, started) = tokio::sync::oneshot::channel();
        let stuck: OutputTask = tokio::spawn(async move {
            let _ = started_tx.send(());
            let _ = held.recv_timeout(std::time::Duration::from_secs(30));
            Ok(())
        });
        started.await.unwrap();
        let outputs = Outputs { tasks: vec![("stuck", stuck)], servers: vec![] };
        let limit = DRAIN + std::time::Duration::from_secs(3);
        let done = tokio::time::timeout(limit, finish_outputs(MessageBus::new(), outputs)).await;
        drop(release);
        done.expect("the drain did not end");
    }

    // Each stuck output is abandoned at the same deadline: the moment they get
    // to stop is shared, not one each.
    // A stuck write holds its worker thread, so there are more than there are stuck outputs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 6)]
    async fn outputs_stuck_in_a_write_share_one_grace_period() {
        let mut held = Vec::new();
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let (release, wait) = std::sync::mpsc::channel::<()>();
            let (started_tx, started) = tokio::sync::oneshot::channel();
            let stuck: OutputTask = tokio::spawn(async move {
                let _ = started_tx.send(());
                let _ = wait.recv_timeout(std::time::Duration::from_secs(30));
                Ok(())
            });
            started.await.unwrap();
            held.push(release);
            tasks.push(("stuck", stuck));
        }
        let outputs = Outputs { tasks, servers: vec![] };
        // One second of grace, however many are stuck; four of their own
        // would end after DRAIN + 4 s.
        let limit = DRAIN + std::time::Duration::from_secs(2);
        let done = tokio::time::timeout(limit, finish_outputs(MessageBus::new(), outputs)).await;
        drop(held);
        done.expect("the abandoned outputs each took their own moment");
    }

    // A listener left behind would fail the next session's bind.
    #[tokio::test]
    async fn a_server_is_gone_when_the_outputs_are_finished() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server: OutputTask = tokio::spawn(async move {
            loop {
                listener.accept().await?;
            }
        });
        let outputs = Outputs { tasks: vec![], servers: vec![server] };
        finish_outputs(MessageBus::new(), outputs).await;
        std::net::TcpListener::bind(addr).expect("the server still holds its address");
    }

    /// Run `f` on its own thread, so a hang fails the test instead of it.
    #[cfg(unix)]
    fn within_secs(secs: u64, f: impl FnOnce() + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            f();
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(secs)).expect("did not finish in time");
    }

    /// A wrapped "decoder" that prints `count` messages, then runs `then`,
    /// feeding MQTT at `broker`.
    #[cfg(unix)]
    fn mqtt_session(count: u32, then: &str, broker: &str) -> ExternSession {
        let line = r#"{"timestamp":1717000123,"freq":131.55,"channel":0,"level":-20,"error":0,"mode":"2","label":"H1","tail":"N1","flight":"XX0001","text":"T"}"#;
        let script = format!("i=0; while [ $i -lt {count} ]; do echo '{line}'; i=$((i+1)); done; {then}");
        let cmd = vec!["sh".to_string(), "-c".to_string(), script];
        let outputs = OutputConfig { mqtt: Some(format!("mqtt://{broker}")), mqtt_topic: "xng".into(), ..quiet() };
        ExternSession::start(ExternFormat::Acarsdec, cmd, "XX-TEST".into(), outputs).unwrap()
    }

    // Port 1 refuses; 200 messages overflow the MQTT client's queue of 64.
    #[cfg(unix)]
    #[test]
    fn an_unreachable_broker_does_not_hold_up_the_end_of_input() {
        within_secs(15, || {
            let s = mqtt_session(200, "true", "127.0.0.1:1");
            wait(&s);
            assert_eq!(s.state(), EngineState::Finished);
        });
    }

    #[cfg(unix)]
    #[test]
    fn an_unreachable_broker_does_not_hold_up_stop() {
        let s = mqtt_session(200, "exec sleep 60", "127.0.0.1:1");
        // Drop only once more has been published than the MQTT client queues.
        let mut rx = s.subscribe();
        let mut seen = 0;
        while seen <= 64 {
            match rx.blocking_recv() {
                Ok(_) => seen += 1,
                Err(broadcast::error::RecvError::Lagged(n)) => seen += n,
                Err(broadcast::error::RecvError::Closed) => panic!("the session ended early"),
            }
        }
        within_secs(15, move || drop(s));
    }

    #[cfg(unix)]
    #[test]
    fn a_short_input_reaches_a_slow_broker() {
        use std::io::{Read, Write};
        let broker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = broker.local_addr().unwrap().to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut sock, _) = broker.accept().unwrap();
            let mut buf = [0u8; 4096];
            sock.read(&mut buf).unwrap(); // CONNECT
            std::thread::sleep(std::time::Duration::from_millis(500));
            sock.write_all(&[0x20, 0x02, 0x00, 0x00]).unwrap(); // CONNACK
            let mut got = Vec::new();
            while let Ok(n @ 1..) = sock.read(&mut buf) {
                got.extend_from_slice(&buf[..n]);
                if got.windows(6).any(|w| w == b"XX0001") {
                    let _ = tx.send(());
                    break;
                }
            }
        });
        within_secs(15, move || wait(&mqtt_session(1, "true", &addr)));
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("the broker got no PUBLISH");
    }

    #[cfg(unix)]
    #[test]
    fn stop_ends_a_decoder_that_closed_its_output() {
        let cmd = vec!["sh".to_string(), "-c".to_string(), "exec >&-; exec sleep 60".to_string()];
        let s = ExternSession::start(ExternFormat::Acarsdec, cmd, "XX-TEST".into(), quiet()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(!s.is_finished());
        within_secs(10, move || drop(s));
    }

    #[test]
    fn a_missing_decoder_is_refused() {
        let cmd = vec!["xng-test-no-such-decoder".to_string()];
        let err = ExternSession::start(ExternFormat::Acarsdec, cmd, "XX-TEST".into(), quiet()).err().unwrap();
        assert!(err.to_string().contains("could not start"), "{err}");
    }
}
