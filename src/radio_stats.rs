//! Per-radio health for diagnostics: what each SDR delivers, what it loses,
//! how hard its decoders work and what it hears.
//!
//! [`tap`] wraps a radio's own source and [`meter`] wraps what each session
//! reads (the radio's source, or its share of a shared radio). The registry
//! they fill is served as JSON at `/api/radios` on the dashboard port and as
//! `xng_radio_*` metrics.
//!
//! Signal figures cover the last ten seconds of samples, from an averaged
//! 1024-bin power spectrum (ten spectra a second, DC and the outer tenth of
//! each edge left out) and the power of 512-sample frames:
//! - `noise_floor_dbfs`: the median bin;
//! - `peak_dbfs`: the strongest bin;
//! - `signal_margin_db`: peak minus floor;
//! - `wide_signals`: runs of bins at least 50 kHz wide standing 10 dB or
//!   more above the floor;
//! - `bursts_per_s`: frames rising 6 dB or more over the previous second's
//!   median frame power (ADS-B, VDL2 and other short transmissions);
//! - `clipped_percent`: samples at full scale (gain too high).

use num_complex::Complex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use xng_sdr::{IqSource, SdrError};

const FFT_LEN: usize = 1024;
const FRAME_LEN: usize = 512;
const WINDOW_BLOCKS: usize = 10;
/// Errors and drops counted as "recent" over this long.
const RECENT: Duration = Duration::from_secs(60);
/// Sample shortfall within one second that is put down to read timing, not loss.
const SHORTFALL_TOLERANCE: f64 = 0.01;
/// A radio that has delivered no samples for this long has stopped.
const STALLED: Duration = Duration::from_secs(15);

/// One physical radio.
pub struct RadioStats {
    pub sdr: String,
    pub driver: String,
    pub sample_rate: f64,
    pub center_hz: u64,
    pub opened_at: chrono::DateTime<chrono::Utc>,
    opened: Instant,
    /// When samples last arrived, in milliseconds after `opened`.
    last_read_ms: AtomicU64,
    samples: AtomicU64,
    dropped: AtomicU64,
    overflows: AtomicU64,
    timeouts: AtomicU64,
    errors: AtomicU64,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    last_error: Option<(String, chrono::DateTime<chrono::Utc>)>,
    /// When each recent overflow, timeout, error or loss happened.
    recent_overflows: VecDeque<Instant>,
    recent_errors: VecDeque<Instant>,
    recent_dropped: VecDeque<(Instant, u64)>,
    /// Samples per second over the last full second.
    achieved_rate: Option<f64>,
    signal: Option<Signal>,
    modes: Vec<Arc<ModeLoad>>,
}

/// One session reading a radio.
pub struct ModeLoad {
    pub mode: String,
    samples: AtomicU64,
    busy_ns: AtomicU64,
    started: Instant,
    window: Mutex<LoadWindow>,
}

struct LoadWindow {
    at: Instant,
    busy_ns: u64,
    samples: u64,
    cpu_percent: Option<f64>,
    behind_samples: u64,
    /// Shortfall over the last window alone.
    behind_recent: u64,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Signal {
    pub noise_floor_dbfs: f32,
    pub peak_dbfs: f32,
    pub signal_margin_db: f32,
    pub wide_signals: u32,
    pub bursts_per_s: f32,
    pub clipped_percent: f32,
    pub seconds: u32,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

fn registry() -> &'static Mutex<Vec<Arc<RadioStats>>> {
    static R: OnceLock<Mutex<Vec<Arc<RadioStats>>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(Vec::new()))
}

fn process_start() -> chrono::DateTime<chrono::Utc> {
    static S: OnceLock<chrono::DateTime<chrono::Utc>> = OnceLock::new();
    *S.get_or_init(chrono::Utc::now)
}

/// Register a radio and wrap its source so reads are counted and analysed.
/// A radio opened again under the same selector replaces the old entry.
pub fn tap(
    source: Box<dyn IqSource>,
    sdr: &str,
    driver: &str,
) -> (Box<dyn IqSource>, Arc<RadioStats>) {
    process_start();
    let stats = Arc::new(RadioStats {
        sdr: sdr.trim().to_string(),
        driver: driver.to_string(),
        sample_rate: source.sample_rate(),
        center_hz: source.center_freq_hz(),
        opened_at: chrono::Utc::now(),
        opened: Instant::now(),
        last_read_ms: AtomicU64::new(0),
        samples: AtomicU64::new(0),
        dropped: AtomicU64::new(0),
        overflows: AtomicU64::new(0),
        timeouts: AtomicU64::new(0),
        errors: AtomicU64::new(0),
        inner: Mutex::new(Inner::default()),
    });
    {
        let mut r = registry().lock().unwrap();
        r.retain(|s| s.sdr != stats.sdr);
        r.push(stats.clone());
    }
    let rate = source.sample_rate();
    let tap = Tap {
        source,
        stats: stats.clone(),
        analyzer: Analyzer::new(rate),
        second: None,
        health: None,
    };
    (Box::new(tap), stats)
}

/// Wrap one session's source so the time its decoders spend between reads
/// is counted against `mode` on `radio`.
pub fn meter(source: Box<dyn IqSource>, radio: &Arc<RadioStats>, mode: &str) -> Box<dyn IqSource> {
    let load = Arc::new(ModeLoad {
        mode: mode.to_string(),
        samples: AtomicU64::new(0),
        busy_ns: AtomicU64::new(0),
        started: Instant::now(),
        window: Mutex::new(LoadWindow {
            at: Instant::now(),
            busy_ns: 0,
            samples: 0,
            cpu_percent: None,
            behind_samples: 0,
            behind_recent: 0,
        }),
    });
    radio.inner.lock().unwrap().modes.push(load.clone());
    Box::new(Meter {
        source,
        load,
        returned_at: None,
    })
}

/// Forget every radio (tests, and a station that restarts in-process).
pub fn reset() {
    registry().lock().unwrap().clear();
}

pub fn radios() -> Vec<Arc<RadioStats>> {
    registry().lock().unwrap().clone()
}

struct Tap {
    source: Box<dyn IqSource>,
    stats: Arc<RadioStats>,
    analyzer: Analyzer,
    /// Start of the current one-second accounting window and samples in it.
    second: Option<(Instant, u64)>,
    /// The backend's own loss counts at the last window, when it has them.
    health: Option<xng_sdr::StreamHealth>,
}

impl IqSource for Tap {
    fn sample_rate(&self) -> f64 {
        self.source.sample_rate()
    }
    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        self.source.retune(center_hz)
    }
    fn center_freq_hz(&self) -> u64 {
        self.source.center_freq_hz()
    }
    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        let res = self.source.read(buf);
        match &res {
            Ok(n) => {
                let n = *n;
                if n > 0 {
                    self.stats.last_read_ms.store(self.stats.opened.elapsed().as_millis() as u64, Ordering::Relaxed);
                }
                self.stats.samples.fetch_add(n as u64, Ordering::Relaxed);
                self.account(n);
                if let Some(sig) = self.analyzer.push(&buf[..n]) {
                    self.stats.inner.lock().unwrap().signal = Some(sig);
                }
            }
            Err(SdrError::EndOfStream) => {}
            Err(e) => self.stats.record_error(&e.to_string()),
        }
        res
    }
}

impl Tap {
    /// Compare what arrived each second with the sample rate: a shortfall is
    /// samples the radio, USB or driver lost.
    fn account(&mut self, n: usize) {
        let now = Instant::now();
        let Some((start, got)) = &mut self.second else {
            // The first read includes whatever queued while the radio
            // started; count from after it.
            self.second = Some((now, 0));
            return;
        };
        *got += n as u64;
        let elapsed = now.duration_since(*start).as_secs_f64();
        if elapsed < 1.0 {
            return;
        }
        let expected = self.stats.sample_rate * elapsed;
        let got_f = *got as f64;
        let short = expected - got_f;
        // A backend that counts its own losses (device drops, transfers it
        // dropped) is believed over the wall clock: reads arrive in blocks,
        // so a one-second window can come up short (and the next one long)
        // with nothing lost.
        if let Some(h) = self.source.stream_health() {
            let prev = self.health.replace(h.clone()).unwrap_or_default();
            let lost = h.dropped_samples.saturating_sub(prev.dropped_samples);
            let overruns = h.overruns.saturating_sub(prev.overruns);
            let mut inner = self.stats.inner.lock().unwrap();
            inner.achieved_rate = Some(got_f / elapsed);
            if lost > 0 {
                self.stats.dropped.fetch_add(lost, Ordering::Relaxed);
                inner.recent_dropped.push_back((now, lost));
            }
            // Every overrun counts in the total; the recent window holds a
            // timestamp per event, so it takes at most a thousand a window.
            self.stats.overflows.fetch_add(overruns, Ordering::Relaxed);
            for _ in 0..overruns.min(1000) {
                inner.recent_overflows.push_back(now);
            }
            trim(&mut inner.recent_dropped, now, |e| e.0);
            trim(&mut inner.recent_overflows, now, |t| *t);
            drop(inner);
            self.second = Some((now, 0));
            return;
        }
        let mut inner = self.stats.inner.lock().unwrap();
        inner.achieved_rate = Some(got_f / elapsed);
        if short > expected * SHORTFALL_TOLERANCE {
            let lost = short as u64;
            self.stats.dropped.fetch_add(lost, Ordering::Relaxed);
            inner.recent_dropped.push_back((now, lost));
        }
        trim(&mut inner.recent_dropped, now, |e| e.0);
        drop(inner);
        self.second = Some((now, 0));
    }
}

impl RadioStats {
    fn record_error(&self, msg: &str) {
        let lower = msg.to_ascii_lowercase();
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        if lower.contains("overflow") {
            self.overflows.fetch_add(1, Ordering::Relaxed);
            inner.recent_overflows.push_back(now);
            trim(&mut inner.recent_overflows, now, |t| *t);
            return;
        }
        if lower.contains("timeout") {
            self.timeouts.fetch_add(1, Ordering::Relaxed);
        } else {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
        inner.recent_errors.push_back(now);
        trim(&mut inner.recent_errors, now, |t| *t);
        inner.last_error = Some((msg.to_string(), chrono::Utc::now()));
    }

    pub fn to_json(&self) -> serde_json::Value {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        trim(&mut inner.recent_overflows, now, |t| *t);
        trim(&mut inner.recent_errors, now, |t| *t);
        trim(&mut inner.recent_dropped, now, |e| e.0);
        let modes: Vec<serde_json::Value> = inner
            .modes
            .iter()
            .map(|m| m.to_json(self.sample_rate))
            .collect();
        let cpu: f64 = modes.iter().filter_map(|m| m["cpu_percent"].as_f64()).sum();
        serde_json::json!({
            "sdr": self.sdr,
            "serial": serial_of(&self.sdr),
            "driver": self.driver,
            "sample_rate": self.sample_rate,
            "center_hz": self.center_hz,
            "opened_at": self.opened_at,
            "samples": self.samples.load(Ordering::Relaxed),
            "achieved_rate": inner.achieved_rate,
            "dropped_samples": self.dropped.load(Ordering::Relaxed),
            "dropped_samples_recent": inner.recent_dropped.iter().map(|e| e.1).sum::<u64>(),
            "overflows": self.overflows.load(Ordering::Relaxed),
            "overflows_recent": inner.recent_overflows.len(),
            "timeouts": self.timeouts.load(Ordering::Relaxed),
            "errors": self.errors.load(Ordering::Relaxed),
            "errors_recent": inner.recent_errors.len(),
            "recent_seconds": RECENT.as_secs(),
            "last_error": inner.last_error.as_ref().map(|e| e.0.clone()),
            "last_error_at": inner.last_error.as_ref().map(|e| e.1),
            "cpu_percent": round1(cpu),
            "modes": modes,
            "signal": inner.signal,
        })
    }
}

impl ModeLoad {
    /// CPU (percent of one core) and samples not kept up with since the last
    /// call at least two seconds ago.
    fn to_json(&self, rate: f64) -> serde_json::Value {
        let now = Instant::now();
        let busy = self.busy_ns.load(Ordering::Relaxed);
        let samples = self.samples.load(Ordering::Relaxed);
        let mut w = self.window.lock().unwrap();
        let elapsed = now.duration_since(w.at).as_secs_f64();
        if elapsed >= 2.0 {
            w.cpu_percent = Some((busy - w.busy_ns) as f64 / 1e9 / elapsed * 100.0);
            // A reader that keeps up consumes the radio's rate; on a shared
            // radio one that falls behind misses chunks.
            let expected = rate * elapsed;
            let got = (samples - w.samples) as f64;
            w.behind_recent = 0;
            if now.duration_since(self.started) > Duration::from_secs(5)
                && expected - got > expected * 0.05
            {
                w.behind_recent = (expected - got) as u64;
                w.behind_samples += w.behind_recent;
            }
            w.at = now;
            w.busy_ns = busy;
            w.samples = samples;
        }
        serde_json::json!({
            "mode": self.mode,
            "cpu_percent": w.cpu_percent.map(round1),
            "busy_seconds": round1(busy as f64 / 1e9),
            "samples": samples,
            "behind_samples": w.behind_samples,
            "behind_samples_recent": w.behind_recent,
        })
    }
}

/// Counts a session's time between reads as busy. Waiting for a shared block's
/// transform happens inside the read, so it isn't counted, and neither is the
/// transform threads' own time.
struct Meter {
    source: Box<dyn IqSource>,
    load: Arc<ModeLoad>,
    returned_at: Option<Instant>,
}

impl IqSource for Meter {
    fn sample_rate(&self) -> f64 {
        self.source.sample_rate()
    }
    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        self.source.retune(center_hz)
    }
    fn center_freq_hz(&self) -> u64 {
        self.source.center_freq_hz()
    }
    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        if let Some(t) = self.returned_at.take() {
            self.load
                .busy_ns
                .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        let res = self.source.read(buf);
        if let Ok(n) = &res {
            self.load.samples.fetch_add(*n as u64, Ordering::Relaxed);
        }
        self.returned_at = Some(Instant::now());
        res
    }
    fn block_plan(&self) -> Option<(usize, usize)> {
        self.source.block_plan()
    }
    fn use_spectrum(&mut self) {
        self.source.use_spectrum();
    }
    fn drain_on_stop(&mut self, stop: Arc<std::sync::atomic::AtomicBool>) -> bool {
        self.source.drain_on_stop(stop)
    }
    fn read_block(&mut self) -> Result<std::sync::Arc<xng_sdr::SharedBlock>, SdrError> {
        if let Some(t) = self.returned_at.take() {
            self.load
                .busy_ns
                .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        let res = self.source.read_block();
        if let Ok(b) = &res {
            self.load.samples.fetch_add(b.real as u64, Ordering::Relaxed);
        }
        self.returned_at = Some(Instant::now());
        res
    }
    fn lends(&self) -> bool {
        self.source.lends()
    }
    fn read_borrowed(&mut self) -> Result<&[Complex<f32>], SdrError> {
        if let Some(t) = self.returned_at.take() {
            self.load
                .busy_ns
                .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        let res = self.source.read_borrowed();
        if let Ok(run) = &res {
            self.load.samples.fetch_add(run.len() as u64, Ordering::Relaxed);
        }
        self.returned_at = Some(Instant::now());
        res
    }
}

/// `/api/radios`.
/// A radio's health in the terms the Airframes feed gateway takes for a
/// feed's receiver (`airframes-feed/1` STATS `sdr`).
#[derive(Clone, Debug)]
pub struct Health {
    /// `ok`, `overflow` (the host is not keeping up) or `error` (reads
    /// failing or timing out), over the last [`RECENT`]; `stopped` when no
    /// samples have arrived for [`STALLED`] (the reader gave up, or the
    /// device hangs), however long ago its last error was.
    pub state: &'static str,
    /// The latest read error while `state` is `error`; for `stopped`, that
    /// error or how long the radio has been silent.
    pub reason: Option<String>,
    pub driver: String,
    pub serial: Option<String>,
    pub overflows: u64,
    pub dropped_samples_recent: u64,
    pub achieved_rate: Option<f64>,
    pub sample_rate: f64,
    pub signal: Option<Signal>,
}

impl RadioStats {
    pub fn health(&self) -> Health {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        trim(&mut inner.recent_overflows, now, |t| *t);
        trim(&mut inner.recent_errors, now, |t| *t);
        trim(&mut inner.recent_dropped, now, |e| e.0);
        let silent = self.opened.elapsed().saturating_sub(Duration::from_millis(self.last_read_ms.load(Ordering::Relaxed)));
        let state = if silent >= STALLED {
            "stopped"
        } else if !inner.recent_errors.is_empty() {
            "error"
        } else if !inner.recent_overflows.is_empty() {
            "overflow"
        } else {
            "ok"
        };
        Health {
            state,
            reason: match state {
                "error" => inner.last_error.as_ref().map(|e| e.0.clone()),
                "stopped" => Some(match &inner.last_error {
                    Some(e) => format!("no samples for {} s; last error: {}", silent.as_secs(), e.0),
                    None => format!("no samples for {} s", silent.as_secs()),
                }),
                _ => None,
            },
            driver: self.driver.clone(),
            serial: serial_of(&self.sdr),
            overflows: self.overflows.load(Ordering::Relaxed),
            dropped_samples_recent: inner.recent_dropped.iter().map(|e| e.1).sum(),
            achieved_rate: inner.achieved_rate,
            sample_rate: self.sample_rate,
            signal: inner.signal.clone(),
        }
    }
}

/// Whether a session in `mode` has read samples from the radio registered
/// under `sdr`: it is running, not one left out at start (no channel fits
/// the capture).
pub fn reading(sdr: &str, mode: &str) -> bool {
    let sdr = sdr.trim();
    let radios = registry().lock().unwrap().clone();
    radios.iter().filter(|r| r.sdr == sdr).any(|r| {
        let inner = r.inner.lock().unwrap();
        inner.modes.iter().any(|m| m.mode == mode && m.samples.load(Ordering::Relaxed) > 0)
    })
}

/// The health of the radio registered under `sdr`, if there is one (file
/// input and `xng extern` have none).
pub fn health(sdr: &str) -> Option<Health> {
    let sdr = sdr.trim();
    registry().lock().unwrap().iter().find(|r| r.sdr == sdr).map(|r| r.health())
}

pub fn radios_json() -> String {
    let started = process_start();
    serde_json::json!({
        "started_at": started,
        "uptime_s": (chrono::Utc::now() - started).num_seconds(),
        "radios": radios().iter().map(|r| r.to_json()).collect::<Vec<_>>(),
    })
    .to_string()
}

/// `xng_radio_*` Prometheus families.
pub fn render_metrics(out: &mut String) {
    let radios = radios();
    if radios.is_empty() {
        return;
    }
    out.push_str(
        "# TYPE xng_radio_samples_total counter\n# TYPE xng_radio_dropped_samples_total counter\n",
    );
    out.push_str(
        "# TYPE xng_radio_overflows_total counter\n# TYPE xng_radio_read_errors_total counter\n",
    );
    out.push_str("# TYPE xng_radio_sample_rate gauge\n# TYPE xng_radio_noise_floor_dbfs gauge\n");
    out.push_str(
        "# TYPE xng_radio_signal_margin_db gauge\n# TYPE xng_radio_bursts_per_second gauge\n",
    );
    out.push_str("# TYPE xng_radio_decoder_busy_seconds_total counter\n");
    for r in radios {
        let l = format!(
            "{{sdr=\"{}\"}}",
            r.sdr.replace('\\', "\\\\").replace('"', "\\\"")
        );
        out.push_str(&format!(
            "xng_radio_samples_total{l} {}\n",
            r.samples.load(Ordering::Relaxed)
        ));
        out.push_str(&format!(
            "xng_radio_dropped_samples_total{l} {}\n",
            r.dropped.load(Ordering::Relaxed)
        ));
        out.push_str(&format!(
            "xng_radio_overflows_total{l} {}\n",
            r.overflows.load(Ordering::Relaxed)
        ));
        out.push_str(&format!(
            "xng_radio_read_errors_total{l} {}\n",
            r.timeouts.load(Ordering::Relaxed) + r.errors.load(Ordering::Relaxed)
        ));
        out.push_str(&format!("xng_radio_sample_rate{l} {}\n", r.sample_rate));
        let inner = r.inner.lock().unwrap();
        if let Some(s) = &inner.signal {
            out.push_str(&format!(
                "xng_radio_noise_floor_dbfs{l} {:.1}\n",
                s.noise_floor_dbfs
            ));
            out.push_str(&format!(
                "xng_radio_signal_margin_db{l} {:.1}\n",
                s.signal_margin_db
            ));
            out.push_str(&format!(
                "xng_radio_bursts_per_second{l} {:.1}\n",
                s.bursts_per_s
            ));
        }
        for m in &inner.modes {
            let ml = format!(
                "{{sdr=\"{}\",mode=\"{}\"}}",
                r.sdr.replace('"', "\\\""),
                m.mode
            );
            out.push_str(&format!(
                "xng_radio_decoder_busy_seconds_total{ml} {:.3}\n",
                m.busy_ns.load(Ordering::Relaxed) as f64 / 1e9
            ));
        }
    }
}

fn serial_of(selector: &str) -> Option<String> {
    selector.split(',').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k.trim() == "serial").then(|| v.trim().to_string())
    })
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn trim<T>(q: &mut VecDeque<T>, now: Instant, at: impl Fn(&T) -> Instant) {
    while q
        .front()
        .is_some_and(|e| now.duration_since(at(e)) > RECENT)
    {
        q.pop_front();
    }
    while q.len() > 10_000 {
        q.pop_front();
    }
}

/// Total power and the number of clipped samples (either rail within 2% of
/// full scale) in `s`. Eight independent lanes, so the compiler vectorises
/// it; the power sum is associated differently from a sample-by-sample sum
/// (last-bit differences only).
fn power_and_clips(s: &[Complex<f32>]) -> (f32, u64) {
    let mut pow = [0.0f32; 8];
    let mut clip = [0u32; 8];
    let (blocks, rest) = s.as_chunks::<8>();
    for b in blocks {
        for (j, x) in b.iter().enumerate() {
            pow[j] += x.re * x.re + x.im * x.im;
            clip[j] += (x.re.abs().max(x.im.abs()) >= 0.98) as u32;
        }
    }
    let mut p: f32 = pow.iter().sum();
    let mut c: u64 = clip.iter().map(|&v| v as u64).sum();
    for x in rest {
        p += x.norm_sqr();
        c += (x.re.abs().max(x.im.abs()) >= 0.98) as u64;
    }
    (p, c)
}

/// One second of samples.
struct Block {
    spectrum: Vec<f32>,
    spectra: u32,
    bursts: u32,
    clipped: u64,
    samples: u64,
    /// Whether a burst threshold existed for the whole second.
    counted: bool,
}

/// Spectrum, burst and clipping figures over the last ten seconds, counted
/// in samples so they do not depend on read timing.
struct Analyzer {
    rate: f64,
    fft: Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    scratch: Vec<Complex<f32>>,
    fft_fill: Vec<Complex<f32>>,
    /// Samples to skip before the next spectrum.
    fft_skip: usize,
    fft_every: usize,
    frame_pow: f32,
    frame_n: usize,
    frames: Vec<f32>,
    threshold: Option<f32>,
    above: bool,
    cur: Block,
    blocks: VecDeque<Block>,
}

impl Analyzer {
    fn new(rate: f64) -> Self {
        let fft = rustfft::FftPlanner::new().plan_fft_forward(FFT_LEN);
        let window = (0..FFT_LEN)
            .map(|k| 0.5 - 0.5 * (std::f32::consts::TAU * k as f32 / (FFT_LEN - 1) as f32).cos())
            .collect();
        let fft_every = ((rate / 10.0) as usize).max(FFT_LEN);
        Self {
            rate,
            fft,
            window,
            scratch: Vec::with_capacity(FFT_LEN),
            fft_fill: Vec::with_capacity(FFT_LEN),
            fft_skip: 0,
            fft_every,
            frame_pow: 0.0,
            frame_n: 0,
            frames: Vec::new(),
            threshold: None,
            above: false,
            cur: Block::new(),
            blocks: VecDeque::new(),
        }
    }

    /// Feed samples; returns fresh figures once a second.
    fn push(&mut self, samples: &[Complex<f32>]) -> Option<Signal> {
        let per_second = self.rate.max(1.0) as u64;
        let mut out = None;
        let mut rest = samples;
        while !rest.is_empty() {
            let room = (per_second - self.cur.samples).max(1) as usize;
            let take = room.min(rest.len());
            let (now, later) = rest.split_at(take);
            self.feed(now);
            rest = later;
            if self.cur.samples >= per_second {
                self.finish_block();
                out = self.summary();
            }
        }
        out
    }

    fn feed(&mut self, samples: &[Complex<f32>]) {
        // A frame's worth (or what is left of one) at a time, summed without
        // per-sample branches: this runs on every sample the radio delivers.
        let mut rest = samples;
        while !rest.is_empty() {
            let take = (FRAME_LEN - self.frame_n).min(rest.len());
            let (part, later) = rest.split_at(take);
            rest = later;
            let (pow, clipped) = power_and_clips(part);
            self.cur.clipped += clipped;
            self.frame_pow += pow;
            self.frame_n += take;
            if self.frame_n == FRAME_LEN {
                let p = self.frame_pow / FRAME_LEN as f32;
                self.frames.push(p);
                if let Some(t) = self.threshold {
                    let up = p >= t;
                    if up && !self.above {
                        self.cur.bursts += 1;
                    }
                    self.above = up;
                }
                self.frame_pow = 0.0;
                self.frame_n = 0;
            }
        }
        self.cur.samples += samples.len() as u64;
        // Spectra: FFT_LEN samples every fft_every.
        let mut i = 0;
        while i < samples.len() {
            if self.fft_skip > 0 {
                let skip = self.fft_skip.min(samples.len() - i);
                self.fft_skip -= skip;
                i += skip;
                continue;
            }
            let need = FFT_LEN - self.fft_fill.len();
            let take = need.min(samples.len() - i);
            self.fft_fill.extend_from_slice(&samples[i..i + take]);
            i += take;
            if self.fft_fill.len() == FFT_LEN {
                self.spectrum();
                self.fft_fill.clear();
                self.fft_skip = self.fft_every - FFT_LEN;
            }
        }
    }

    fn spectrum(&mut self) {
        self.scratch.clear();
        self.scratch
            .extend(self.fft_fill.iter().zip(&self.window).map(|(&x, &w)| x * w));
        self.fft.process(&mut self.scratch);
        // Hann window coherent gain 0.5: a full-scale tone reads 0 dBFS.
        let norm = 1.0 / (FFT_LEN as f32 * 0.5).powi(2);
        if self.cur.spectrum.is_empty() {
            self.cur.spectrum = vec![0.0; FFT_LEN];
        }
        for k in 0..FFT_LEN {
            let idx = (k + FFT_LEN / 2) % FFT_LEN;
            self.cur.spectrum[k] += self.scratch[idx].norm_sqr() * norm;
        }
        self.cur.spectra += 1;
    }

    fn finish_block(&mut self) {
        if !self.frames.is_empty() {
            let mid = self.frames.len() / 2;
            let (_, m, _) = self
                .frames
                .select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
            // 6 dB over the median.
            self.threshold = Some(*m * 3.981);
            self.frames.clear();
        }
        let mut next = Block::new();
        next.counted = self.threshold.is_some();
        let done = std::mem::replace(&mut self.cur, next);
        self.blocks.push_back(done);
        while self.blocks.len() > WINDOW_BLOCKS {
            self.blocks.pop_front();
        }
    }

    fn summary(&self) -> Option<Signal> {
        let with_spectra: Vec<&Block> = self.blocks.iter().filter(|b| b.spectra > 0).collect();
        if with_spectra.is_empty() {
            return None;
        }
        let total: u32 = with_spectra.iter().map(|b| b.spectra).sum();
        let mut avg = vec![0.0f32; FFT_LEN];
        for b in &with_spectra {
            for (a, v) in avg.iter_mut().zip(&b.spectrum) {
                *a += v;
            }
        }
        let db: Vec<f32> = avg
            .iter()
            .map(|p| 10.0 * (p / total as f32).max(1e-15).log10())
            .collect();
        let (floor, peak, wide) = analyse_spectrum(&db, self.rate);
        let samples: u64 = self.blocks.iter().map(|b| b.samples).sum();
        let clipped: u64 = self.blocks.iter().map(|b| b.clipped).sum();
        // The first second has no burst threshold yet.
        let burst_blocks: Vec<&Block> = self.blocks.iter().filter(|b| b.counted).collect();
        let bursts: u32 = burst_blocks.iter().map(|b| b.bursts).sum();
        Some(Signal {
            noise_floor_dbfs: round(floor),
            peak_dbfs: round(peak),
            signal_margin_db: round(peak - floor),
            wide_signals: wide,
            bursts_per_s: round(bursts as f32 / burst_blocks.len().max(1) as f32),
            clipped_percent: (clipped as f64 / samples.max(1) as f64 * 1000.0).round() as f32
                / 10.0,
            seconds: self.blocks.len() as u32,
            updated_at: chrono::Utc::now(),
        })
    }
}

impl Block {
    fn new() -> Self {
        Self {
            spectrum: Vec::new(),
            spectra: 0,
            bursts: 0,
            clipped: 0,
            samples: 0,
            counted: false,
        }
    }
}

fn round(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

/// Floor (median bin), peak and wide-signal count of a centred dB spectrum,
/// leaving out the bins around DC and the outer tenth of each edge.
fn analyse_spectrum(db: &[f32], rate: f64) -> (f32, f32, u32) {
    let n = db.len();
    let edge = n / 10;
    let dc = n / 2;
    let keep = |k: usize| k >= edge && k < n - edge && k.abs_diff(dc) > 2;
    let mut kept: Vec<f32> = (0..n).filter(|&k| keep(k)).map(|k| db[k]).collect();
    if kept.is_empty() {
        return (f32::NAN, f32::NAN, 0);
    }
    let peak = kept.iter().copied().fold(f32::MIN, f32::max);
    let mid = kept.len() / 2;
    let floor = *kept.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1;
    let bin_hz = rate / n as f64;
    let min_bins = (50_000.0 / bin_hz).ceil().max(2.0) as usize;
    let mut wide = 0;
    let mut run = 0usize;
    let mut gap = 0usize;
    for k in edge..n - edge {
        // The bins around DC neither extend nor end a run.
        if k.abs_diff(dc) <= 2 {
            continue;
        }
        if db[k] >= floor + 10.0 {
            run += 1 + gap;
            gap = 0;
        } else if run > 0 && gap == 0 {
            // One cold bin may sit inside a signal.
            gap = 1;
        } else {
            if run >= min_bins {
                wide += 1;
            }
            run = 0;
            gap = 0;
        }
    }
    if run >= min_bins {
        wide += 1;
    }
    (floor, peak, wide)
}

#[cfg(test)]
mod tests {
    /// Delivers 1 000 samples per read at about half its nominal rate, and
    /// reports `health` when it has one.
    struct Slow {
        health: Option<Arc<std::sync::Mutex<xng_sdr::StreamHealth>>>,
    }
    impl IqSource for Slow {
        fn sample_rate(&self) -> f64 {
            1e6
        }
        fn center_freq_hz(&self) -> u64 {
            100_000_000
        }
        fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
            std::thread::sleep(std::time::Duration::from_millis(2));
            let n = buf.len().min(1000);
            buf[..n].fill(Complex::new(0.1, 0.0));
            Ok(n)
        }
        fn stream_health(&self) -> Option<xng_sdr::StreamHealth> {
            self.health.as_ref().map(|h| h.lock().unwrap().clone())
        }
    }

    fn run_for(src: &mut Box<dyn IqSource>, secs: f64) {
        let mut buf = vec![Complex::new(0.0, 0.0); 1000];
        let t = Instant::now();
        while t.elapsed().as_secs_f64() < secs {
            src.read(&mut buf).unwrap();
        }
    }

    /// A backend that counts its own losses is believed: short wall-clock
    /// windows book nothing until it reports a loss, then exactly that.
    /// Without counts, the wall clock is all there is.
    #[test]
    fn backend_loss_counts_beat_the_wall_clock() {
        let health = Arc::new(std::sync::Mutex::new(xng_sdr::StreamHealth::default()));
        let (mut src, stats) = tap(Box::new(Slow { health: Some(health.clone()) }), "test", "test");
        run_for(&mut src, 1.3);
        assert_eq!(stats.dropped.load(Ordering::Relaxed), 0);
        health.lock().unwrap().dropped_samples = 5_000;
        run_for(&mut src, 1.2);
        assert_eq!(stats.dropped.load(Ordering::Relaxed), 5_000);

        // Overruns of unknown size: every one counts in the total, however
        // many arrive in one window.
        health.lock().unwrap().overruns = 1_001;
        run_for(&mut src, 1.2);
        assert_eq!(stats.overflows.load(Ordering::Relaxed), 1_001);

        let (mut src, stats) = tap(Box::new(Slow { health: None }), "test", "test");
        run_for(&mut src, 1.3);
        assert!(stats.dropped.load(Ordering::Relaxed) > 100_000);
    }

    #[test]
    fn power_and_clips_matches_a_sample_by_sample_count() {
        use num_complex::Complex;
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 40) as f32 / 8_388_608.0 - 1.0
        };
        for len in [0usize, 1, 7, 8, 9, 511, 512, 4099] {
            let s: Vec<Complex<f32>> = (0..len).map(|_| Complex::new(rnd(), rnd())).collect();
            let (p, c) = super::power_and_clips(&s);
            let want_c = s.iter().filter(|v| v.re.abs() >= 0.98 || v.im.abs() >= 0.98).count() as u64;
            let want_p: f64 = s.iter().map(|v| v.norm_sqr() as f64).sum();
            assert_eq!(c, want_c, "len {len}");
            assert!((p as f64 - want_p).abs() <= 1e-5 * want_p.max(1.0), "len {len}: {p} vs {want_p}");
        }
    }

    use super::*;

    /// Gaussian-ish noise from a small LCG (sum of uniforms).
    fn noise(n: usize, amp: f32, seed: &mut u64) -> Vec<Complex<f32>> {
        let mut u = || {
            *seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((*seed >> 33) as f32 / (1u64 << 31) as f32) - 0.5
        };
        (0..n)
            .map(|_| Complex::new((u() + u() + u()) * amp, (u() + u() + u()) * amp))
            .collect()
    }

    #[test]
    fn quiet_noise_has_no_signals() {
        let rate = 1_024_000.0;
        let mut a = Analyzer::new(rate);
        let mut seed = 1;
        let mut last = None;
        for _ in 0..3 {
            last = a.push(&noise(rate as usize, 0.01, &mut seed)).or(last);
        }
        let s = last.expect("summary after a second");
        assert_eq!(s.wide_signals, 0, "{s:?}");
        assert!(s.signal_margin_db < 10.0, "{s:?}");
        assert_eq!(s.clipped_percent, 0.0);
        assert!(s.noise_floor_dbfs < -40.0, "{s:?}");
    }

    #[test]
    fn finds_a_wide_signal_and_bursts() {
        let rate = 1_024_000.0;
        let mut a = Analyzer::new(rate);
        let mut seed = 7;
        let mut last = None;
        for _ in 0..3 {
            let mut x = noise(rate as usize, 0.002, &mut seed);
            // A 100 kHz-wide signal 200 kHz off centre: tones 2 kHz apart.
            for t in 0..50 {
                let f = 150_000.0 + 2_000.0 * t as f32;
                let phase0 = t as f32 * 1.7;
                for (i, s) in x.iter_mut().enumerate() {
                    let ph = std::f32::consts::TAU * f * i as f32 / rate as f32 + phase0;
                    *s += Complex::new(ph.cos(), ph.sin()) * 0.01;
                }
            }
            // Ten 200 µs bursts a second.
            for b in 0..10 {
                let at = b * (rate as usize / 10) + 5_000;
                for s in &mut x[at..at + 205] {
                    *s += Complex::new(0.5, 0.0);
                }
            }
            last = a.push(&x).or(last);
        }
        let s = last.expect("summary");
        assert!(s.wide_signals >= 1, "{s:?}");
        assert!(s.signal_margin_db >= 10.0, "{s:?}");
        assert!((s.bursts_per_s - 10.0).abs() <= 1.0, "{s:?}");
    }

    /// A receiver whose reader gave up stays reported as stopped: its
    /// errors ageing out must not turn it healthy again.
    #[test]
    fn a_radio_without_samples_is_stopped_not_ok() {
        let Some(long_ago) = Instant::now().checked_sub(Duration::from_secs(120)) else { return };
        let r = RadioStats {
            sdr: "driver=rtlsdr".into(),
            driver: "soapy".into(),
            sample_rate: 2_400_000.0,
            center_hz: 130_000_000,
            opened_at: chrono::Utc::now(),
            opened: long_ago,
            last_read_ms: AtomicU64::new(30_000),
            samples: AtomicU64::new(1),
            dropped: AtomicU64::new(0),
            overflows: AtomicU64::new(0),
            timeouts: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            inner: Mutex::new(Inner::default()),
        };
        r.inner.lock().unwrap().last_error = Some(("device error: stream read: StreamError".into(), chrono::Utc::now()));
        let h = r.health();
        assert_eq!(h.state, "stopped");
        assert!(h.reason.as_deref().is_some_and(|m| m.contains("no samples for") && m.contains("StreamError")), "{:?}", h.reason);
        // Samples arriving again clear it.
        r.last_read_ms.store(r.opened.elapsed().as_millis() as u64, Ordering::Relaxed);
        assert_eq!(r.health().state, "ok");
    }

    #[test]
    fn classifies_read_errors() {
        let r = RadioStats {
            sdr: "driver=rtlsdr,serial=00000101".into(),
            driver: "soapy".into(),
            sample_rate: 2_400_000.0,
            center_hz: 130_000_000,
            opened_at: chrono::Utc::now(),
            opened: Instant::now(),
            last_read_ms: AtomicU64::new(0),
            samples: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            overflows: AtomicU64::new(0),
            timeouts: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            inner: Mutex::new(Inner::default()),
        };
        r.record_error("device error: stream read: Overflow");
        r.record_error("device error: stream read: Overflow");
        r.record_error("device error: stream read: Timeout");
        r.record_error("device error: stream read: StreamError");
        let j = r.to_json();
        assert_eq!(j["overflows"], 2);
        assert_eq!(j["overflows_recent"], 2);
        assert_eq!(j["timeouts"], 1);
        assert_eq!(j["errors"], 1);
        assert_eq!(j["errors_recent"], 2);
        assert_eq!(j["serial"], "00000101");
        assert_eq!(j["last_error"], "device error: stream read: StreamError");
    }

    struct Const {
        rate: f64,
    }
    impl IqSource for Const {
        fn sample_rate(&self) -> f64 {
            self.rate
        }
        fn center_freq_hz(&self) -> u64 {
            0
        }
        fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
            buf.fill(Complex::new(0.001, 0.0));
            Ok(buf.len())
        }
    }

    #[test]
    fn tap_and_meter_count_samples_per_mode() {
        let (src, radio) = tap(
            Box::new(Const { rate: 48_000.0 }),
            "driver=test,serial=xyz",
            "test",
        );
        let mut m = meter(src, &radio, "acars");
        let mut buf = vec![Complex::new(0.0f32, 0.0); 4096];
        for _ in 0..3 {
            m.read(&mut buf).unwrap();
        }
        let j = radio.to_json();
        assert_eq!(j["samples"], 3 * 4096);
        assert_eq!(j["modes"][0]["mode"], "acars");
        assert_eq!(j["modes"][0]["samples"], 3 * 4096);
        assert!(radios_json().contains("driver=test,serial=xyz"));
    }
}
