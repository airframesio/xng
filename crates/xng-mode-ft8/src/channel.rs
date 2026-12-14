//! FT8 / FT4 as an xng channel: IQ in, decoded messages out.
//!
//! Decoding a period takes a good fraction of a second, so it runs on a
//! thread of its own; results come back on a later `process` call.

use crate::decode::{Aid, Decode, Options, Session, SlotDecoder};
use crate::protocol::Protocol;
use crate::slots::{Slot, SlotFeeder};
use chrono::{DateTime, Utc};
use num_complex::Complex;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::thread::JoinHandle;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

pub use crate::slots::{AUDIO_RATE as CHANNEL_RATE, CHANNEL_PASSBAND_HZ};

/// A decode with the period it came from.
#[derive(Debug, Clone)]
pub struct Ft8Decoded {
    pub protocol: Protocol,
    pub decode: Decode,
    /// UTC start of the period; `None` for a recording of unknown date.
    pub period_start: Option<DateTime<Utc>>,
}

/// One dial frequency's FT8 or FT4 decoder.
pub struct Ft8ChannelDecoder {
    protocol: Protocol,
    feeder: SlotFeeder,
    jobs: Option<SyncSender<Slot>>,
    done: Receiver<Vec<Ft8Decoded>>,
    worker: Option<JoinHandle<()>>,
    /// Periods dropped because the decoder was still busy (live input only).
    pub dropped: u64,
}

impl Ft8ChannelDecoder {
    /// `dial_offset_hz` is the dial (suppressed-carrier) frequency relative
    /// to the capture centre. `live` trades a few percent of decodes for
    /// about half the CPU time.
    pub fn new(
        protocol: Protocol,
        input_rate: f64,
        dial_offset_hz: f64,
        live: bool,
    ) -> Result<Self, String> {
        let period = protocol.period_s();
        // Less than half a period cannot hold a whole transmission.
        let feeder = SlotFeeder::new(input_rate, dial_offset_hz, period, 0.5 * period)?;
        let options = if live {
            Options::live()
        } else {
            Options::max_for(protocol)
        };
        let (jobs, job_rx) = sync_channel::<Slot>(4);
        let (done_tx, done) = sync_channel::<Vec<Ft8Decoded>>(1024);
        let worker = std::thread::Builder::new()
            .name(format!("{}-decode", protocol.name().to_ascii_lowercase()))
            .spawn(move || {
                let decoder = SlotDecoder::new(protocol, options);
                let mut session = Session::new();
                for slot in job_rx {
                    let period_start = slot.start_unix.and_then(|t| {
                        DateTime::<Utc>::from_timestamp(t.floor() as i64, (t.fract() * 1e9) as u32)
                    });
                    let out: Vec<Ft8Decoded> = decoder
                        .decode_slot(&slot.audio, Some(slot.index), &mut session)
                        .into_iter()
                        .map(|decode| Ft8Decoded {
                            protocol,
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
            protocol,
            feeder,
            jobs: Some(jobs),
            done,
            worker: Some(worker),
            dropped: 0,
        })
    }

    /// Treat the input as a recording that starts on a period boundary at
    /// an unknown time, whatever [`crate::slots::set_replay`] said.
    pub fn undated_replay(&mut self) {
        self.feeder.undated_replay();
    }

    pub fn protocol(&self) -> Protocol {
        self.protocol
    }

    pub fn level_dbfs(&self) -> f32 {
        self.feeder.level_dbfs()
    }

    fn submit(&mut self, slot: Slot, out: &mut Vec<Ft8Decoded>) {
        let Some(jobs) = &self.jobs else { return };
        if self.feeder.is_replay() {
            // A recording is read faster than it is decoded: wait for room,
            // taking finished periods meanwhile.
            let mut slot = slot;
            loop {
                match jobs.try_send(slot) {
                    Ok(()) => return,
                    Err(TrySendError::Disconnected(_)) => return,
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
    pub fn process(&mut self, iq: &[Complex<f32>]) -> Vec<Ft8Decoded> {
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
    pub fn finish(&mut self) -> Vec<Ft8Decoded> {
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

impl Drop for Ft8ChannelDecoder {
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

/// The decoded fields as JSON.
pub fn details(d: &Ft8Decoded, dial_hz: u64) -> serde_json::Value {
    let x = &d.decode;
    let mut v = serde_json::to_value(&x.message).unwrap_or_default();
    let o = v.as_object_mut().expect("message serializes as a map");
    for (from, to) in [("kind", "message_type"), ("kind_name", "message_type_name")] {
        if let Some(x) = o.remove(from) {
            o.insert(to.into(), x);
        }
    }
    o.insert("protocol".into(), d.protocol.name().into());
    o.insert("snr_db".into(), (x.snr_db.round() as i32).into());
    o.insert(
        "dt_s".into(),
        ((x.dt_s as f64 * 100.0).round() / 100.0).into(),
    );
    o.insert(
        "audio_hz".into(),
        ((x.freq_hz as f64 * 10.0).round() / 10.0).into(),
    );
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
    match x.aid {
        Aid::None => {}
        Aid::Cq => {
            o.insert("aid".into(), "cq".into());
        }
        Aid::History => {
            o.insert("aid".into(), "history".into());
        }
    }
    v
}

/// Wrap a decode as an xng message. `dial_hz` is the channel (dial)
/// frequency; the transmission's own frequency is `rf_hz` in the details.
pub fn to_message(d: &Ft8Decoded, dial_hz: u64, level_dbfs: f32, source: Provenance) -> Message {
    let x = &d.decode;
    let (mode, kind) = (
        match d.protocol {
            Protocol::Ft8 => Mode::Ft8,
            Protocol::Ft4 => Mode::Ft4,
        },
        if x.message.text.starts_with("CQ ") {
            "cq".to_string()
        } else {
            x.message.kind_name.to_string()
        },
    );
    Message {
        mode,
        timestamp: d.period_start.unwrap_or_else(Utc::now),
        frequency_hz: dial_hz,
        signal: SignalQuality {
            rssi_db: Some(level_dbfs),
            snr_db: Some(x.snr_db),
            freq_skew_hz: Some(x.freq_hz),
            ..Default::default()
        },
        decode: DecodeQuality {
            crc_ok: true,
            fec_corrected: Some(x.hard_errors),
            errors: None,
        },
        body: MessageBody::Ft8 {
            kind,
            details: details(d, dial_hz),
        },
        raw: Some((x.bits77 << 3).to_be_bytes()[6..].to_vec()),
        source,
    }
}
