//! The SX1262: one of FANET, ADS-L, Meshtastic and MeshCore at a time.

use crate::state::{bump, State};
use embassy_time::{Duration, Instant};
use esp_println::println;
use xng_mini_core::modes::{ads_l_packet, Mode, Radio};
use xng_mini_core::LoraLine;
use xng_mini_sx1262::Config;

/// Wait this long before another attempt at a radio that does not answer.
const RETRY: Duration = Duration::from_secs(10);

pub struct Receiver {
    radio: crate::board::Sx1262,
    job: Option<(&'static Mode, Option<u32>)>,
    /// What it is set to.
    now: Option<(&'static Mode, Config)>,
    /// When to (re)start the radio; `None` while it is listening.
    start_at: Option<Instant>,
}

impl Receiver {
    pub fn new(radio: crate::board::Sx1262) -> Self {
        Self { radio, job: None, now: None, start_at: None }
    }

    pub fn poll(&mut self, state: &State) {
        let job = state.job(Radio::Sx1262);
        if job.map(|(m, hz)| (m.id, hz)) != self.job.map(|(m, hz)| (m.id, hz)) {
            self.job = job;
            self.now = job.and_then(|(m, hz)| Some((m, m.config(hz)?)));
            self.start_at = Some(Instant::now());
            state.set_trouble(Radio::Sx1262, None);
        }
        // Left as it was when nothing is asked of it: it only listens.
        let Some((mode, config)) = self.now else { return };
        if let Some(at) = self.start_at {
            if Instant::now() < at {
                return;
            }
            match self.radio.listen(&config) {
                Ok(()) => {
                    println!("# sx1262 listening for {} on {} Hz", mode.label, config.frequency_hz());
                    self.start_at = None;
                    state.set_trouble(Radio::Sx1262, None);
                }
                Err(e) => return self.failed(state, e),
            }
        }
        let mut buf = [0; 255];
        match self.radio.poll(&mut buf) {
            Ok(None) => {}
            Ok(Some(p)) => {
                let received = &buf[..p.len];
                let packet;
                let payload = match config {
                    Config::Lora(_) => received,
                    // Noise passes for the sync word now and then.
                    Config::Fsk(_) => {
                        packet = ads_l_packet(received);
                        match &packet {
                            Some(p) => p,
                            None => return bump(&state.counters.bad_packets, 1),
                        }
                    }
                };
                bump(&state.counters.packets, 1);
                let line = LoraLine { mode, config: &config, rssi_dbm: p.rssi_dbm, snr_db: p.snr_db, payload };
                state.emit(mode.id, line);
            }
            Err(e) => self.failed(state, e),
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
        let (mode, _) = self.now.filter(|_| self.start_at.is_none())?;
        Some((mode.label.split(' ').next().unwrap_or(mode.label), state.counters.packets.get()))
    }
}

