//! FANET with an SX1262.

use embassy_time::{Duration, Instant};
use esp_println::println;
use xng_mini_core::FanetLine;
use xng_mini_sx1262::LoraConfig;

const CONFIG: LoraConfig = if cfg!(feature = "fanet-us") { LoraConfig::FANET_US } else { LoraConfig::FANET_EU };
/// Wait this long before another attempt at a radio that does not answer.
const RETRY: Duration = Duration::from_secs(10);

pub struct Receiver {
    radio: crate::board::Sx1262,
    /// When to (re)start the radio; `None` while it is listening.
    start_at: Option<Instant>,
    packets: u32,
}

impl Receiver {
    pub fn new(radio: crate::board::Sx1262) -> Self {
        Self { radio, start_at: Some(Instant::now()), packets: 0 }
    }

    pub fn poll(&mut self) {
        if let Some(at) = self.start_at {
            if Instant::now() < at {
                return;
            }
            match self.radio.listen(&CONFIG) {
                Ok(()) => {
                    println!("# sx1262 listening for FANET on {} Hz", CONFIG.frequency_hz);
                    self.start_at = None;
                }
                Err(e) => return self.failed(e),
            }
        }
        let mut buf = [0; 255];
        match self.radio.poll(&mut buf) {
            Ok(None) => {}
            Ok(Some(p)) => {
                self.packets = self.packets.wrapping_add(1);
                let payload = &buf[..p.len];
                println!("{}", FanetLine { rssi_dbm: p.rssi_dbm, snr_db: p.snr_db, frequency_hz: CONFIG.frequency_hz, payload });
            }
            Err(e) => self.failed(e),
        }
    }

    fn failed(&mut self, e: impl core::fmt::Debug) {
        println!("# sx1262 error: {:?}; trying again in {} s", e, RETRY.as_secs());
        self.start_at = Some(Instant::now() + RETRY);
    }

    /// Packets received so far; `None` while the radio is not listening.
    #[cfg(feature = "axs15231b")]
    pub fn packets(&self) -> Option<u32> {
        self.start_at.is_none().then_some(self.packets)
    }

    pub fn status(&self) {
        println!("# sx1262 packets={} bad={} listening={}", self.packets, self.radio.bad_packets, self.start_at.is_none());
    }
}
