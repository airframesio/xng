//! WSPR as an xng channel: IQ in, decoded spots out.
//!
//! The channel frequency is the dial frequency (1500 Hz below the middle
//! of the 200 Hz WSPR sub-band). Each two-minute period is decoded on a
//! thread of its own when it ends.

use crate::decode::{Aid, Decode, Decoder, Options, Session};
use chrono::{DateTime, Utc};
use num_complex::Complex;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::thread::JoinHandle;
use xng_mode_ft8::slots::{Slot, SlotFeeder};
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

pub use xng_mode_ft8::slots::{AUDIO_RATE as CHANNEL_RATE, CHANNEL_PASSBAND_HZ};

/// A decode with the period it came from.
#[derive(Debug, Clone)]
pub struct WsprDecoded {
    pub decode: Decode,
    /// UTC start of the period; `None` for a recording of unknown date.
    pub period_start: Option<DateTime<Utc>>,
}

/// One dial frequency's WSPR decoder.
pub struct WsprChannelDecoder {
    feeder: SlotFeeder,
    jobs: Option<SyncSender<Slot>>,
    done: Receiver<Vec<WsprDecoded>>,
    worker: Option<JoinHandle<()>>,
    /// Periods dropped because the decoder was still busy (live input only).
    pub dropped: u64,
}

impl WsprChannelDecoder {
    /// `dial_offset_hz` is the dial frequency relative to the capture
    /// centre. `live` uses the lighter decoder settings.
    pub fn new(input_rate: f64, dial_offset_hz: f64, live: bool) -> Result<Self, String> {
        // A transmission lasts 110.6 s; with less than 90 s nothing decodes.
        let feeder = SlotFeeder::new(input_rate, dial_offset_hz, crate::protocol::PERIOD_S, 90.0)?;
        let options = if live {
            Options::live()
        } else {
            Options::max()
        };
        let (jobs, job_rx) = sync_channel::<Slot>(2);
        let (done_tx, done) = sync_channel::<Vec<WsprDecoded>>(256);
        let worker = std::thread::Builder::new()
            .name("wspr-decode".into())
            .spawn(move || {
                let decoder = Decoder::new(options);
                let mut session = Session::new();
                for slot in job_rx {
                    let period_start = slot.start_unix.and_then(|t| {
                        DateTime::<Utc>::from_timestamp(t.floor() as i64, (t.fract() * 1e9) as u32)
                    });
                    let out: Vec<WsprDecoded> = decoder
                        .decode_period(&slot.audio, Some(slot.index), &mut session)
                        .into_iter()
                        .map(|decode| WsprDecoded {
                            decode,
                            period_start,
                        })
                        .collect();
                    if done_tx.send(out).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| format!("cannot start the decode thread: {e}"))?;
        Ok(Self {
            feeder,
            jobs: Some(jobs),
            done,
            worker: Some(worker),
            dropped: 0,
        })
    }

    /// Treat the input as a recording that starts on a period boundary at
    /// an unknown time.
    pub fn undated_replay(&mut self) {
        self.feeder.undated_replay();
    }

    pub fn level_dbfs(&self) -> f32 {
        self.feeder.level_dbfs()
    }

    fn submit(&mut self, slot: Slot, out: &mut Vec<WsprDecoded>) {
        let Some(jobs) = &self.jobs else { return };
        if self.feeder.is_replay() {
            let mut slot = slot;
            loop {
                match jobs.try_send(slot) {
                    Ok(()) | Err(TrySendError::Disconnected(_)) => return,
                    Err(TrySendError::Full(s)) => {
                        slot = s;
                        match self.done.recv() {
                            Ok(d) => out.extend(d),
                            Err(_) => return,
                        }
                    }
                }
            }
        } else if jobs.try_send(slot).is_err() {
            self.dropped += 1;
        }
    }

    /// Feed IQ; returns whatever periods have finished decoding.
    pub fn process(&mut self, iq: &[Complex<f32>]) -> Vec<WsprDecoded> {
        let mut out = Vec::new();
        for slot in self.feeder.push(iq) {
            self.submit(slot, &mut out);
        }
        while let Ok(d) = self.done.try_recv() {
            out.extend(d);
        }
        out
    }

    /// End of input: decode the last period if enough of it arrived, and
    /// wait for every period still being decoded.
    pub fn finish(&mut self) -> Vec<WsprDecoded> {
        let mut out = Vec::new();
        if let Some(slot) = self.feeder.finish() {
            self.submit(slot, &mut out);
        }
        self.jobs = None;
        while let Ok(d) = self.done.recv() {
            out.extend(d);
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        out
    }
}

impl Drop for WsprChannelDecoder {
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

/// The decoded fields as JSON.
pub fn details(d: &WsprDecoded, dial_hz: u64) -> serde_json::Value {
    let x = &d.decode;
    let mut v = serde_json::to_value(&x.message).unwrap_or_default();
    let o = v.as_object_mut().expect("message serializes as a map");
    o.insert("snr_db".into(), (x.snr_db.round() as i32).into());
    o.insert(
        "dt_s".into(),
        ((x.dt_s as f64 * 10.0).round() / 10.0).into(),
    );
    o.insert(
        "audio_hz".into(),
        ((x.freq_hz * 10.0).round() / 10.0).into(),
    );
    o.insert("drift_hz".into(), (x.drift_hz.round() as i32).into());
    o.insert("dial_hz".into(), dial_hz.into());
    o.insert(
        "rf_hz".into(),
        (dial_hz + x.freq_hz.round().max(0.0) as u64).into(),
    );
    if let Some(t) = d.period_start {
        o.insert(
            "period_utc".into(),
            t.format("%Y-%m-%dT%H:%M:%SZ").to_string().into(),
        );
    }
    if x.aid == Aid::History {
        o.insert("aid".into(), "history".into());
    }
    v
}

/// Wrap a decode as an xng message. `dial_hz` is the channel (dial)
/// frequency; the transmission's own frequency is `rf_hz` in the details.
pub fn to_message(d: &WsprDecoded, dial_hz: u64, level_dbfs: f32, source: Provenance) -> Message {
    let x = &d.decode;
    Message {
        mode: Mode::Wspr,
        timestamp: d.period_start.unwrap_or_else(Utc::now),
        frequency_hz: dial_hz,
        signal: SignalQuality {
            rssi_db: Some(level_dbfs),
            snr_db: Some(x.snr_db),
            freq_skew_hz: Some(x.freq_hz as f32),
            ..Default::default()
        },
        // The code has no checksum: a decode stands on how well it fits.
        decode: DecodeQuality {
            crc_ok: true,
            fec_corrected: None,
            errors: None,
        },
        body: MessageBody::Wspr {
            kind: format!("type{}", x.message.message_type),
            details: details(d, dial_hz),
        },
        raw: Some((x.bits << 6).to_be_bytes()[1..].to_vec()),
        source,
    }
}
