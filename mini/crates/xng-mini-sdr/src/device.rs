//! The device: one radio, one decoder, and what is known about them. A board
//! supplies a [`Platform`]; everything else is the same on every board and on a
//! computer.

use crate::config::Config;
use crate::modes::{Back, Block, Plan};
use crate::outputs::Outputs;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use xng_mini_core::auth::{new_key, Nonces};
use xng_types::{AppInfo, Message, Provenance, SdrInfo, StationIdentity};

/// Messages kept for the API.
const KEPT: usize = 200;
/// Bytes read from the radio at a time: 4096 samples, 3 ms at 1.2 MS/s. Small
/// enough to stay in a chip's cache.
const READ: usize = 8192;
/// Blocks between the two halves of the decoder: a quarter of a second at the
/// highest rate, for when a long message takes a while to work out.
const QUEUE: usize = 128;

#[derive(Debug, Clone, PartialEq)]
pub struct Tuning {
    pub rate: u32,
    pub center_hz: u64,
    pub gain_tenths_db: Option<i32>,
    pub ppm: i32,
    pub bias_tee: bool,
}

pub trait Radio {
    /// Such as "RTL-SDR Blog V4".
    fn model(&self) -> String;
    fn tune(&mut self, t: &Tuning) -> Result<(), String>;
    /// Waits for samples, a second at most. 0 means none came.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String>;
    /// Bytes lost so far because nothing read them in time.
    fn lost(&self) -> u64 {
        0
    }
}

pub trait Platform: Send + Sync + 'static {
    /// "ESP32-P4", for people.
    fn board(&self) -> String;
    fn firmware(&self) -> String;
    /// Unique and permanent: the network address without colons.
    fn device_id(&self) -> String;
    fn open_radio(&self) -> Result<Box<dyn Radio>, String>;
    /// Keep this text; the next start gets it back.
    fn save(&self, stored: &str) -> Result<(), String>;
    /// Random bytes that nobody can guess: passwords come from them.
    fn random(&self, out: &mut [u8]);
    fn restart(&self);
    /// Messages are only fed once the time is right.
    fn clock_set(&self) -> bool {
        true
    }
    /// Board readings merged into the system info: temperature_c, memory_free.
    fn readings(&self) -> Value {
        json!({})
    }
    /// Name changed: announce the new one.
    fn renamed(&self, _name: &str) {}
    /// Called just before starting a thread, for a board that picks its core
    /// and priority: "radio", "decode" or "outputs". The first two are heavy
    /// and want a core each.
    fn about_to_start(&self, _thread: &str) {}
}

#[derive(Debug, Clone, Default, Serialize)]
struct RadioState {
    /// searching, listening or error
    state: &'static str,
    model: Option<String>,
    error: Option<String>,
    mode: Option<&'static str>,
    channels: Vec<u64>,
    center_hz: u64,
    rate: u32,
}

#[derive(Default)]
struct Log {
    seq: u64,
    kept: VecDeque<(u64, String)>,
    by_mode: BTreeMap<String, u64>,
    last_at: Option<i64>,
}

pub struct Device {
    pub platform: Arc<dyn Platform>,
    config: Mutex<Config>,
    /// The device password: whoever has it may change the board over the
    /// network. Stored with the settings, but never shown among them.
    key: String,
    nonces: Mutex<Nonces>,
    /// Goes up with every change, so the radio thread knows to start over.
    version: AtomicU32,
    radio: Mutex<RadioState>,
    log: Mutex<Log>,
    started: Instant,
    /// Different after every start, so a client knows that counts began again.
    boot: u32,
    /// Share of time each half was busy, in tenths of a percent.
    busy: [AtomicU32; 2],
    /// Samples lost at the radio, and blocks the decoder had no time for.
    lost_bytes: Mutex<u64>,
    lost_blocks: AtomicU32,
    level_centidb: AtomicU32,
    fed: AtomicU32,
    stop: AtomicBool,
}

/// What passes from the first half to the second.
enum Work {
    Start(Back),
    Block(Block),
}

/// Used buffers. The last one back goes out first: it is still in the cache.
type Spare = Arc<Mutex<Vec<Block>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Counts the share of time spent working.
struct Meter {
    since: Instant,
    busy: Duration,
}

impl Meter {
    fn new() -> Self {
        Self { since: Instant::now(), busy: Duration::ZERO }
    }
    fn run<T>(&mut self, into: &AtomicU32, f: impl FnOnce() -> T) -> T {
        let t = Instant::now();
        let r = f();
        self.busy += t.elapsed();
        let all = self.since.elapsed();
        if all > Duration::from_secs(2) {
            into.store((self.busy.as_secs_f32() / all.as_secs_f32() * 1000.0) as u32, Relaxed);
            *self = Self::new();
        }
        r
    }
}

impl Device {
    /// `saved` is what [`Platform::save`] stored last.
    pub fn new(platform: Arc<dyn Platform>, saved: Option<&str>) -> Arc<Self> {
        let stored = saved.and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or_default();
        let key = stored["key"].as_str().filter(|k| !k.is_empty()).map(String::from);
        let config = saved
            .and_then(|s| serde_json::from_str::<Config>(s).ok())
            .filter(|c| c.check().is_ok())
            .unwrap_or_default();
        let made = key.is_none();
        let key = key.unwrap_or_else(|| {
            let mut random = [0; 12];
            platform.random(&mut random);
            new_key(random)
        });
        if made {
            // Kept before anyone can be told it.
            if let Err(e) = platform.save(&stored_form(&config, &key)) {
                log::warn!("device password: {e}");
            }
        }
        Arc::new(Self {
            platform,
            config: Mutex::new(config),
            key,
            nonces: Mutex::default(),
            version: AtomicU32::new(0),
            radio: Mutex::new(RadioState { state: "searching", ..Default::default() }),
            log: Mutex::default(),
            started: Instant::now(),
            boot: RandomState::new().build_hasher().finish() as u32,
            busy: Default::default(),
            lost_bytes: Mutex::new(0),
            lost_blocks: AtomicU32::new(0),
            level_centidb: AtomicU32::new(0),
            fed: AtomicU32::new(0),
            stop: AtomicBool::new(false),
        })
    }

    pub fn config(&self) -> Config {
        lock(&self.config).clone()
    }

    /// The name people see: theirs, or the board and the end of its address.
    pub fn name(&self) -> String {
        let n = lock(&self.config).name.clone();
        if !n.is_empty() {
            return n;
        }
        let id = self.platform.device_id();
        format!("{} {}", self.platform.board(), id[id.len().saturating_sub(4)..].to_uppercase())
    }

    pub fn change(&self, patch: &Value) -> Result<Config, String> {
        let new = {
            let mut c = lock(&self.config);
            let new = c.patched(patch)?;
            self.platform.save(&stored_form(&new, &self.key))?;
            // Only settings the radio works from start it over.
            let same = (&c.jobs, c.dwell_seconds, c.gain_tenths_db, c.ppm, c.bias_tee, &c.station)
                == (&new.jobs, new.dwell_seconds, new.gain_tenths_db, new.ppm, new.bias_tee, &new.station);
            *c = new.clone();
            if !same {
                self.version.fetch_add(1, Relaxed);
            }
            new
        };
        self.platform.renamed(&self.name());
        Ok(new)
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn nonce(&self) -> String {
        let mut random = [0; 16];
        self.platform.random(&mut random);
        lock(&self.nonces).issue(random, self.started.elapsed().as_millis() as u64)
    }

    /// Whether the request is signed with the device password.
    pub fn signed(&self, method: &str, path: &str, authorization: &str, body: &[u8]) -> bool {
        let now = self.started.elapsed().as_millis() as u64;
        lock(&self.nonces).signed(&self.key, method, path, authorization, body, now)
    }

    /// Forget the settings and the password, for a restart right after.
    pub fn reset(&self) -> Result<(), String> {
        self.platform.save("{}")
    }

    pub fn hostname(&self) -> String {
        hostname(&self.platform.device_id())
    }

    pub fn info(&self) -> Value {
        let mut v = json!({
            "product": "Airframes Decoder",
            "device_id": self.platform.device_id(),
            "device_name": self.name(),
            "hostname": self.hostname(),
            "board": self.platform.board(),
            "firmware": self.platform.firmware(),
            "uptime_seconds": self.started.elapsed().as_secs(),
            "edition": "xng-mini",
            "product_name": "xng-mini",
            "output": "messages",
            "auth": "signature",
            "mode": "network",
            "clock_set": self.platform.clock_set(),
        });
        if let (Some(o), Value::Object(r)) = (v.as_object_mut(), self.platform.readings()) {
            o.extend(r);
        }
        v
    }

    pub fn status(&self) -> Value {
        let c = self.config();
        let log = lock(&self.log);
        let pct = |i: usize| self.busy[i].load(Relaxed) as f32 / 10.0;
        json!({
            "boot": self.boot,
            "radio": &*lock(&self.radio),
            "level_dbfs": self.level_centidb.load(Relaxed) as i32 as f32 / 100.0,
            "cpu": [pct(0), pct(1)],
            "lost": { "samples": *lock(&self.lost_bytes) / 2, "blocks": self.lost_blocks.load(Relaxed) },
            "messages": { "total": log.seq, "by_mode": log.by_mode, "last_at": log.last_at },
            "feed": { "enabled": c.feed_airframes, "station": c.station, "sent": self.fed.load(Relaxed) },
            "clock_set": self.platform.clock_set(),
        })
    }

    /// Kept messages after `since`, oldest first, as a JSON array.
    pub fn messages(&self, since: u64, limit: usize) -> String {
        let log = lock(&self.log);
        let from = log.kept.iter().position(|(n, _)| *n > since).unwrap_or(log.kept.len());
        let from = from.max(log.kept.len().saturating_sub(limit));
        let mut s = String::from("[");
        for (i, (n, m)) in log.kept.iter().skip(from).enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!("{{\"seq\":{n},\"message\":{m}}}"));
        }
        s.push(']');
        s
    }

    fn record(&self, m: &Message) {
        let Ok(j) = serde_json::to_string(m) else { return };
        let mode = serde_json::to_value(m.mode).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
        let mut log = lock(&self.log);
        log.seq += 1;
        let seq = log.seq;
        *log.by_mode.entry(mode).or_default() += 1;
        log.last_at = Some(m.timestamp.timestamp());
        if log.kept.len() == KEPT {
            log.kept.pop_front();
        }
        log.kept.push_back((seq, j));
    }

    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }

    /// Reads the radio and splits channels, for the life of the device.
    fn run_radio(&self, to: SyncSender<Work>, spare: Spare) {
        while !self.stop.load(Relaxed) {
            let r = self.platform.open_radio().and_then(|r| self.listen(r, &to, &spare));
            if let Err(e) = r {
                log::warn!("radio: {e}");
                *lock(&self.radio) = RadioState { state: "error", error: Some(e), ..Default::default() };
                for _ in 0..20 {
                    if !self.stop.load(Relaxed) {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
    }

    fn listen(&self, mut radio: Box<dyn Radio>, to: &SyncSender<Work>, spare: &Spare) -> Result<(), String> {
        let model = radio.model();
        let mut meter = Meter::new();
        let mut bytes = vec![0u8; READ];
        let mut turn = 0;
        loop {
            let version = self.version.load(Relaxed);
            let c = self.config();
            let plans: Vec<Plan> = c.plans()?;
            let plan = &plans[turn % plans.len()];
            let src = Provenance {
                station: StationIdentity::new(c.station.clone()),
                app: AppInfo { name: "xng-mini".into(), version: self.platform.firmware() },
                sdr: Some(SdrInfo { id: "0".into(), driver: "rtlsdr".into(), serial: None }),
                channel: None,
            };
            let decoder = plan.build(&src)?;
            radio.tune(&Tuning {
                rate: plan.rate,
                center_hz: plan.center_hz,
                gain_tenths_db: c.gain_tenths_db,
                ppm: c.ppm,
                bias_tee: c.bias_tee,
            })?;
            *lock(&self.radio) = RadioState {
                state: "listening",
                model: Some(model.clone()),
                error: None,
                mode: Some(plan.id),
                channels: plan.channels.clone(),
                center_hz: plan.center_hz,
                rate: plan.rate,
            };
            let (mut front, back) = (decoder.front, decoder.back);
            to.send(Work::Start(back)).map_err(|_| "decoder stopped")?;
            let until = (plans.len() > 1).then(|| Instant::now() + Duration::from_secs(c.dwell_seconds as u64));
            let lost_before = lock(&self.lost_bytes).wrapping_sub(radio.lost());
            let mut silent = 0;
            while self.version.load(Relaxed) == version && until.is_none_or(|t| Instant::now() < t) {
                if self.stop.load(Relaxed) {
                    return Ok(());
                }
                let n = radio.read(&mut bytes)?;
                *lock(&self.lost_bytes) = lost_before.wrapping_add(radio.lost());
                if n == 0 {
                    silent += 1;
                    if silent > 3 {
                        return Err("The dongle stopped sending samples.".into());
                    }
                    continue;
                }
                silent = 0;
                // Buffers come back from the decoder, so nothing is allocated
                // once running.
                let mut block = lock(spare).pop().unwrap_or_default();
                meter.run(&self.busy[0], || front.process(&bytes[..n], &mut block));
                match to.try_send(Work::Block(block)) {
                    Ok(()) => {}
                    Err(TrySendError::Full(w)) => {
                        if let Work::Block(b) = w {
                            lock(spare).push(b);
                        }
                        self.lost_blocks.fetch_add(1, Relaxed);
                    }
                    Err(TrySendError::Disconnected(_)) => return Err("decoder stopped".into()),
                }
            }
            turn += 1;
            if self.version.load(Relaxed) != version {
                turn = 0;
            }
        }
    }

    /// Decodes and passes messages on to [`Self::run_outputs`].
    fn run_decoder(&self, from: Receiver<Work>, spare: Spare, out: SyncSender<Message>) {
        let mut back: Option<Back> = None;
        let mut meter = Meter::new();
        let mut emit = |mut m: Message| {
            // xng's ACARS noise floor starts near zero and climbs from there:
            // not known yet.
            if m.signal.noise_db.is_some_and(|n| n < -100.0) {
                (m.signal.noise_db, m.signal.snr_db) = (None, None);
            }
            if out.try_send(m).is_err() {
                log::warn!("outputs are behind: message dropped");
            }
        };
        for w in from {
            match w {
                Work::Start(b) => {
                    if let Some(mut old) = back.replace(b) {
                        old.finish(&mut emit);
                    }
                }
                Work::Block(b) => {
                    if let Some(d) = &mut back {
                        meter.run(&self.busy[1], || d.process(&b, &mut emit));
                        let l = d.level_dbfs();
                        self.level_centidb.store((l.clamp(-200.0, 10.0) * 100.0) as i32 as u32, Relaxed);
                    }
                    lock(&spare).push(b);
                }
            }
        }
    }

    fn run_outputs(&self, from: Receiver<Message>, mut outputs: Outputs) {
        while !self.stop.load(Relaxed) {
            match from.recv_timeout(Duration::from_millis(250)) {
                Ok(m) => {
                    self.record(&m);
                    if outputs.send(&m, &self.config(), self.platform.clock_set()) {
                        self.fed.fetch_add(1, Relaxed);
                    }
                }
                Err(RecvTimeoutError::Timeout) => outputs.poll(),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Starts everything but the web API.
    pub fn start(self: &Arc<Self>, outputs: Outputs) -> std::io::Result<()> {
        let (work_tx, work_rx) = sync_channel::<Work>(QUEUE);
        let spare = Spare::default();
        let (msg_tx, msg_rx) = sync_channel::<Message>(64);
        let spawn = |name: &str, stack: usize, f: Box<dyn FnOnce() + Send>| {
            self.platform.about_to_start(name);
            std::thread::Builder::new().name(name.into()).stack_size(stack).spawn(f).map(|_| ())
        };
        let (d, s) = (self.clone(), spare.clone());
        spawn("decode", 64 * 1024, Box::new(move || d.run_decoder(work_rx, s, msg_tx)))?;
        let d = self.clone();
        spawn("outputs", 32 * 1024, Box::new(move || d.run_outputs(msg_rx, outputs)))?;
        let d = self.clone();
        spawn("radio", 48 * 1024, Box::new(move || d.run_radio(work_tx, spare)))
    }
}

/// What is stored: the settings and the device password.
fn stored_form(config: &Config, key: &str) -> String {
    let mut v = json!(config);
    v["key"] = key.into();
    v.to_string()
}

/// The name on the network: airframes-1a2b3c.
pub fn hostname(device_id: &str) -> String {
    format!("airframes-{}", device_id[device_id.len().saturating_sub(6)..].to_lowercase())
}
