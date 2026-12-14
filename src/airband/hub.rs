//! The process-wide airband audio hub: a broadcast channel of audio and
//! squelch events plus the live per-channel status the dashboard and
//! metrics read.

use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::broadcast;
use xng_mode_airband::squelch::SquelchMode;
use xng_mode_airband::Modulation;

/// Audio sample rate on the hub (Hz).
pub const AUDIO_RATE: u32 = xng_mode_airband::CHANNEL_RATE as u32;
/// Broadcast depth. One channel publishes roughly 40 audio frames a second
/// while open, so this rides out a slow consumer for a few seconds.
const CAPACITY: usize = 4_096;
/// Finished transmissions kept for the dashboard.
const RECENT: usize = 300;
/// Audio of recent transmissions kept in memory for replay on the dashboard:
/// at most this many bytes of 16-bit PCM (32 MiB is about 17 minutes of
/// calls at 16 kHz), and never more than the `RECENT` rows. The oldest clips
/// go first.
const CLIP_BUDGET_BYTES: usize = 32 * 1024 * 1024;
/// A clip keeps at most this much of one transmission (a stuck carrier).
const CLIP_MAX_S: usize = 300;

/// Which audio stream an event belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StreamId {
    Channel(u64),
    Mix,
    Scan,
}

impl std::fmt::Display for StreamId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StreamId::Channel(hz) => write!(f, "{hz}"),
            StreamId::Mix => f.write_str("mix"),
            StreamId::Scan => f.write_str("scan"),
        }
    }
}

impl Serialize for StreamId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

/// Static description of one channel.
#[derive(Clone, Debug, Serialize)]
pub struct ChannelMeta {
    pub freq_hz: u64,
    pub label: Option<String>,
    /// Stable key (ATC feed identity), `<sdr>:<freq>` unless configured.
    pub key: String,
    pub atc_frequency: Option<String>,
    pub modulation: Modulation,
    pub bandwidth_hz: f64,
    pub squelch: SquelchMode,
    /// The SDR selector this channel is received on, if any.
    pub sdr: Option<String>,
}

impl ChannelMeta {
    /// "KSFO Tower (118.300)" or "118.300".
    pub fn display(&self) -> String {
        let mhz = format!("{:.3}", self.freq_hz as f64 / 1e6);
        match &self.label {
            Some(l) => format!("{l} ({mhz})"),
            None => mhz,
        }
    }

    /// Synthetic meta for the mix stream.
    pub fn mix() -> Self {
        Self {
            freq_hz: 0,
            label: Some("Mix".into()),
            key: "mix".into(),
            atc_frequency: None,
            modulation: Modulation::Am,
            bandwidth_hz: 0.0,
            squelch: SquelchMode::Off,
            sdr: None,
        }
    }
}

/// A block of audio. `at` is the capture time of the first sample.
#[derive(Clone, Debug)]
pub struct AudioFrame {
    pub stream: StreamId,
    pub chan: Arc<ChannelMeta>,
    /// Transmission number within `stream`.
    pub tx: u64,
    pub at: DateTime<Utc>,
    pub samples: Arc<[f32]>,
    /// Samples were dropped just before this frame.
    pub discontinuity: bool,
}

/// What the hub carries.
#[derive(Clone, Debug)]
pub enum AudioEvent {
    Open {
        stream: StreamId,
        chan: Arc<ChannelMeta>,
        tx: u64,
        at: DateTime<Utc>,
        level_dbfs: f32,
        noise_dbfs: f32,
    },
    Audio(Arc<AudioFrame>),
    Close {
        stream: StreamId,
        chan: Arc<ChannelMeta>,
        tx: u64,
        at: DateTime<Utc>,
        duration_s: f64,
        peak_dbfs: f32,
        noise_dbfs: f32,
    },
    /// Periodic per-channel levels (about four a second).
    Status(Arc<ChannelStatus>),
    /// Speech-to-text of a finished transmission (arrives after its Close).
    Transcript(Arc<Transcript>),
}

/// What Whisper heard in one transmission (or one piece of a long one).
#[derive(Clone, Debug, Serialize)]
pub struct Transcript {
    pub stream: StreamId,
    #[serde(skip)]
    pub chan: Arc<ChannelMeta>,
    pub freq_hz: u64,
    /// The transmission's number within `stream` (as in Open/Close).
    pub tx: u64,
    /// Capture time of the first and last transcribed sample.
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub text: String,
    /// Implementation that made it (`whisper.cpp`, `sherpa-onnx`, ...).
    pub engine: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_version: Option<String>,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Mean token probability (0..1), when the engine reports one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    /// The whole transmission was transcribed and held no speech (`text` is
    /// empty): a carrier, noise or a key click. Airframes ATC hides such calls.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_speech: bool,
}

impl AudioEvent {
    pub fn stream(&self) -> StreamId {
        match self {
            AudioEvent::Open { stream, .. } | AudioEvent::Close { stream, .. } => *stream,
            AudioEvent::Audio(f) => f.stream,
            AudioEvent::Status(s) => StreamId::Channel(s.freq_hz),
            AudioEvent::Transcript(t) => t.stream,
        }
    }
}

/// Live state of one channel.
#[derive(Clone, Debug, Serialize)]
pub struct ChannelStatus {
    pub freq_hz: u64,
    pub level_dbfs: f32,
    pub noise_dbfs: f32,
    pub squelch_dbfs: f32,
    pub open: bool,
    pub transmissions: u64,
    pub airtime_s: f64,
    pub afc_hz: f32,
}

/// One finished transmission, for the dashboard's history.
#[derive(Clone, Debug, Serialize)]
pub struct TxRecord {
    pub stream: StreamId,
    pub freq_hz: u64,
    pub label: Option<String>,
    pub tx: u64,
    pub start: DateTime<Utc>,
    pub duration_s: f64,
    pub peak_dbfs: f32,
    pub noise_dbfs: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    /// The transmission's audio is still held for replay
    /// (`/airband/clip?s=<freq>&tx=<tx>`). Filled in when the list is read.
    #[serde(default)]
    pub audio: bool,
}

/// Recorded audio of recent transmissions, for replay.
#[derive(Default)]
struct Clips {
    /// Transmissions still open: (stream, tx) -> samples so far.
    open: BTreeMap<(StreamId, u64), Vec<i16>>,
    /// Finished clips, oldest first.
    done: VecDeque<((StreamId, u64), Arc<[i16]>)>,
    bytes: usize,
}

impl Clips {
    fn push(&mut self, stream: StreamId, tx: u64, samples: &[f32]) {
        let buf = self.open.entry((stream, tx)).or_default();
        let room = (CLIP_MAX_S * AUDIO_RATE as usize).saturating_sub(buf.len());
        let take = samples.len().min(room);
        buf.extend(samples[..take].iter().map(|&v| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16));
    }

    fn close(&mut self, stream: StreamId, tx: u64) {
        let Some(buf) = self.open.remove(&(stream, tx)) else { return };
        if buf.is_empty() {
            return;
        }
        self.bytes += buf.len() * 2;
        self.done.push_back(((stream, tx), buf.into()));
        while self.bytes > CLIP_BUDGET_BYTES || self.done.len() > RECENT {
            match self.done.pop_front() {
                Some((_, c)) => self.bytes -= c.len() * 2,
                None => break,
            }
        }
        // A transmission whose Close never came (session torn down) must not
        // hold memory forever.
        while self.open.len() > 256 {
            let k = *self.open.keys().next().unwrap();
            self.open.remove(&k);
        }
    }

    fn get(&self, stream: StreamId, tx: u64) -> Option<Arc<[i16]>> {
        self.done.iter().rev().find(|(k, _)| *k == (stream, tx)).map(|(_, c)| c.clone())
    }
}

pub struct AudioHub {
    tx: broadcast::Sender<AudioEvent>,
    channels: Mutex<BTreeMap<u64, Arc<ChannelMeta>>>,
    status: Mutex<BTreeMap<u64, ChannelStatus>>,
    recent: Mutex<VecDeque<TxRecord>>,
    clips: Mutex<Clips>,
    /// The scanner behind the `scan` stream, when enabled (for pin/lockout).
    pub(crate) scan: Mutex<Option<ScanState>>,
    mix: std::sync::atomic::AtomicBool,
}

/// Scanner state shared with the dashboard controls.
pub struct ScanState {
    pub ctl: xng_mode_airband::scan::ScanController,
    pub selected: Option<u64>,
    pub locked_out: Vec<u64>,
}

static HUB: OnceLock<AudioHub> = OnceLock::new();

/// The process-wide hub.
pub fn hub() -> &'static AudioHub {
    HUB.get_or_init(|| AudioHub {
        tx: broadcast::channel(CAPACITY).0,
        channels: Mutex::new(BTreeMap::new()),
        status: Mutex::new(BTreeMap::new()),
        recent: Mutex::new(VecDeque::new()),
        clips: Mutex::new(Clips::default()),
        scan: Mutex::new(None),
        mix: std::sync::atomic::AtomicBool::new(false),
    })
}

impl AudioHub {
    /// Forget every channel, status, history row, mix flag and scanner left
    /// by an earlier run, so a new run in the same process (the desktop
    /// engine) starts clean. Called before any session registers channels.
    pub fn reset(&self) {
        self.channels.lock().unwrap().clear();
        self.status.lock().unwrap().clear();
        self.recent.lock().unwrap().clear();
        *self.clips.lock().unwrap() = Clips::default();
        *self.scan.lock().unwrap() = None;
        self.mix.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AudioEvent> {
        self.tx.subscribe()
    }

    /// Register a channel (done when a session builds its decoders).
    pub fn register(&self, meta: Arc<ChannelMeta>) {
        self.channels.lock().unwrap().insert(meta.freq_hz, meta);
    }

    /// Note that some session publishes the `mix` stream.
    pub fn enable_mix(&self) {
        self.mix.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn has_mix(&self) -> bool {
        self.mix.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn channels(&self) -> Vec<Arc<ChannelMeta>> {
        self.channels.lock().unwrap().values().cloned().collect()
    }

    pub fn channel(&self, freq_hz: u64) -> Option<Arc<ChannelMeta>> {
        self.channels.lock().unwrap().get(&freq_hz).cloned()
    }

    pub fn status(&self) -> Vec<ChannelStatus> {
        self.status.lock().unwrap().values().cloned().collect()
    }

    pub fn recent(&self) -> Vec<TxRecord> {
        let mut out: Vec<TxRecord> = self.recent.lock().unwrap().iter().cloned().collect();
        let held: std::collections::HashSet<(StreamId, u64)> =
            self.clips.lock().unwrap().done.iter().map(|(k, _)| *k).collect();
        for r in &mut out {
            r.audio = held.contains(&(r.stream, r.tx));
        }
        out
    }

    /// The recorded audio (16 kHz mono PCM) of a recent transmission, while
    /// it is still held.
    pub fn clip(&self, stream: StreamId, tx: u64) -> Option<Arc<[i16]>> {
        self.clips.lock().unwrap().get(stream, tx)
    }

    /// True once any airband channel exists (outputs use this to decide
    /// whether to show airband views).
    pub fn active(&self) -> bool {
        !self.channels.lock().unwrap().is_empty()
    }

    /// Publish an event, keeping the status/history views current. A send
    /// with no subscribers is fine (nobody is listening).
    pub fn publish(&self, ev: AudioEvent) {
        match &ev {
            AudioEvent::Status(s) => {
                self.status.lock().unwrap().insert(s.freq_hz, (**s).clone());
            }
            AudioEvent::Audio(f) if matches!(f.stream, StreamId::Channel(_)) => {
                self.clips.lock().unwrap().push(f.stream, f.tx, &f.samples);
            }
            AudioEvent::Close { stream, chan, tx, at, duration_s, peak_dbfs, noise_dbfs } => {
                if matches!(stream, StreamId::Channel(_)) {
                    self.clips.lock().unwrap().close(*stream, *tx);
                    let mut r = self.recent.lock().unwrap();
                    let start = *at - chrono::Duration::milliseconds((duration_s * 1_000.0) as i64);
                    r.push_back(TxRecord {
                        stream: *stream,
                        freq_hz: chan.freq_hz,
                        label: chan.label.clone(),
                        tx: *tx,
                        start,
                        duration_s: *duration_s,
                        peak_dbfs: *peak_dbfs,
                        noise_dbfs: *noise_dbfs,
                        transcript: None,
                        audio: false,
                    });
                    while r.len() > RECENT {
                        r.pop_front();
                    }
                }
            }
            AudioEvent::Transcript(t) if !t.no_speech => {
                let mut r = self.recent.lock().unwrap();
                if let Some(rec) = r.iter_mut().rev().find(|x| x.stream == t.stream && x.tx == t.tx) {
                    match &mut rec.transcript {
                        // A long transmission arrives in pieces.
                        Some(prev) => {
                            prev.push(' ');
                            prev.push_str(&t.text);
                        }
                        None => rec.transcript = Some(t.text.clone()),
                    }
                }
            }
            _ => {}
        }
        let _ = self.tx.send(ev);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_keep_audio_until_the_budget() {
        let mut c = Clips::default();
        let a = StreamId::Channel(118_300_000);
        c.push(a, 1, &[0.5; 160]);
        c.push(a, 1, &[-0.5; 160]);
        assert!(c.get(a, 1).is_none(), "an open transmission is not a clip yet");
        c.close(a, 1);
        let clip = c.get(a, 1).unwrap();
        assert_eq!(clip.len(), 320);
        assert_eq!(clip[0], 16_384);
        assert_eq!(clip[319], -16_384);
        // A close without audio keeps nothing.
        c.close(a, 2);
        assert!(c.get(a, 2).is_none());
        // Past the budget the oldest clips go.
        let big = vec![0.1f32; AUDIO_RATE as usize * 60];
        for tx in 10..30 {
            c.push(a, tx, &big);
            c.close(a, tx);
        }
        assert!(c.bytes <= CLIP_BUDGET_BYTES);
        assert!(c.get(a, 1).is_none());
        assert!(c.get(a, 29).is_some());
    }

    #[test]
    fn a_clip_is_capped() {
        let mut c = Clips::default();
        let a = StreamId::Channel(1);
        let min = vec![0.0f32; AUDIO_RATE as usize * 60];
        for _ in 0..7 {
            c.push(a, 1, &min);
        }
        c.close(a, 1);
        assert_eq!(c.get(a, 1).unwrap().len(), CLIP_MAX_S * AUDIO_RATE as usize);
    }
}
