//! The SX1262: one of its modes at a time.

use crate::state::{bump, State};
use embassy_time::{Duration, Instant};
use esp_println::println;
use xng_mini_core::modes::{Radio, Task};
use xng_mini_core::{LoraLine, Taken, Unpacker};
use xng_mini_sx1262::Config;

/// Wait this long before another attempt at a radio that does not answer.
const RETRY: Duration = Duration::from_secs(10);

pub struct Receiver {
    radio: crate::board::Sx1262,
    job: Option<Task>,
    /// What it is set to.
    now: Option<(Task, Config)>,
    unpacker: Unpacker,
    /// Of what the unpacker keeps.
    rssi_dbm: i16,
    /// When to (re)start the radio; `None` while it is listening.
    start_at: Option<Instant>,
}

impl Receiver {
    pub fn new(radio: crate::board::Sx1262) -> Self {
        Self { radio, job: None, now: None, unpacker: Default::default(), rssi_dbm: 0, start_at: None }
    }

    pub fn poll(&mut self, state: &State) {
        let job = state.job(Radio::Sx1262);
        if job != self.job {
            self.job = job;
            self.now = job.and_then(|t| Some((t, t.config()?)));
            self.unpacker = Default::default();
            self.start_at = Some(Instant::now());
            state.set_trouble(Radio::Sx1262, None);
        }
        // Left as it was when nothing is asked of it: it only listens.
        let Some((task, config)) = self.now else { return };
        if let Some(at) = self.start_at {
            if Instant::now() < at {
                return;
            }
            match self.radio.listen(&config) {
                Ok(()) => {
                    println!("# sx1262 listening for {} on {} Hz", task.mode.label, config.frequency_hz());
                    self.start_at = None;
                    state.set_trouble(Radio::Sx1262, None);
                }
                Err(e) => return self.failed(state, e),
            }
        }
        let mut buf = [0; 255];
        let now_ms = Instant::now().as_millis();
        let send = |payload: &[u8], rssi_dbm, snr_db| {
            bump(&state.counters.packets, 1);
            state.emit(task.mode.id, LoraLine { task, config: &config, rssi_dbm, snr_db, payload });
        };
        match self.radio.poll(&mut buf) {
            Ok(None) => {}
            Ok(Some(p)) => match self.unpacker.push(&task, &buf[..p.len], now_ms) {
                Taken::Packet(payload) => send(&payload, p.rssi_dbm, p.snr_db),
                Taken::Kept => self.rssi_dbm = p.rssi_dbm,
                Taken::Noise => bump(&state.counters.bad_packets, 1),
            },
            Err(e) => self.failed(state, e),
        }
        if let Some(payload) = self.unpacker.waiting(&config, now_ms) {
            send(&payload, self.rssi_dbm, None);
        }
        bump(&state.counters.bad_packets, core::mem::take(&mut self.radio.bad_packets));
    }

    fn failed(&mut self, state: &State, e: impl core::fmt::Debug) {
        let trouble = match alloc::format!("{e:?}") {
            e if e == "Busy" || e == "NotFound" => "No answer from the SX1262. Is it connected?".into(),
            e => alloc::format!("The SX1262 failed: {e}"),
        };
        state.set_trouble(Radio::Sx1262, Some(trouble));
        self.start_at = Some(Instant::now() + RETRY);
    }

    /// What it listens for and packets so far; `None` while it does not.
    #[cfg(feature = "axs15231b")]
    pub fn packets(&self, state: &State) -> Option<(&'static str, u32)> {
        let mode = self.now.filter(|_| self.start_at.is_none())?.0.mode;
        Some((mode.label.split(' ').next().unwrap_or(mode.label), state.counters.packets.get()))
    }
}

