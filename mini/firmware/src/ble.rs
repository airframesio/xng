//! Remote ID over Bluetooth 4 and 5, with the chip's own radio.

use crate::state::{State, bump};
use alloc::format;
use embassy_time::{Duration, Instant};
use esp_hal::peripherals::BT;
use esp_println::println;
use esp_radio::ble::{Config, controller::BleConnector};
use xng_mini_core::modes::Radio;
use xng_mini_core::{Bluetooth, RidLine, Throttle, scan_commands};

const RETRY: Duration = Duration::from_secs(10);
/// The controller answers a command within a few milliseconds.
const PATIENCE: Duration = Duration::from_secs(1);
/// LE Set Extended Scan Enable: off.
const STOP: &[u8] = &[0x01, 0x42, 0x20, 6, 0, 0, 0, 0, 0, 0];

pub struct Receiver {
    /// Until Bluetooth is first wanted: starting it takes memory.
    device: Option<BT<'static>>,
    controller: Option<BleConnector<'static>>,
    wanted: bool,
    /// Wi-Fi listens too.
    shared: bool,
    step: Step,
    reports: Bluetooth,
    throttle: Throttle<64>,
}

enum Step {
    /// Send this command of [`scan_commands`] at this time.
    Send(usize, Instant),
    /// Its answer is due by then.
    Wait(usize, Instant),
    Listen,
}

impl Receiver {
    pub fn new(device: BT<'static>) -> Self {
        let step = Step::Send(0, Instant::now());
        Self {
            device: Some(device),
            controller: None,
            wanted: false,
            shared: false,
            step,
            reports: Default::default(),
            throttle: Default::default(),
        }
    }

    pub fn poll(&mut self, state: &State, drones: &mut crate::Drones) {
        let wanted = state.job(Radio::Bluetooth).is_some();
        let shared = state.job(Radio::Wifi).is_some();
        if (wanted, shared) != (self.wanted, self.shared) {
            // The first command, a reset, ends a scan with other timing.
            (self.wanted, self.shared) = (wanted, shared);
            self.step = Step::Send(0, Instant::now());
            state.set_trouble(Radio::Bluetooth, None);
            if let (false, Some(c)) = (wanted, &mut self.controller) {
                let _ = c.write(STOP);
            }
        }
        if let (true, Some(device)) = (wanted, self.device.take_if(|_| wanted)) {
            match BleConnector::new(device, Config::default()) {
                Ok(c) => self.controller = Some(c),
                Err(e) => println!("# bluetooth: {:?}", e),
            }
        }
        let Some(controller) = &mut self.controller else {
            if wanted {
                state.set_trouble(Radio::Bluetooth, Some("Bluetooth did not start.".into()));
            }
            return;
        };
        let commands = scan_commands(self.shared);
        let now = Instant::now();
        match self.step {
            Step::Send(i, at) if wanted && now >= at => {
                let command = commands[i];
                self.step = match controller.write(command) {
                    Ok(n) if n == command.len() => Step::Wait(i, now + PATIENCE),
                    _ => Self::failed(state, "a command was not taken"),
                };
            }
            Step::Wait(i, until) if now >= until => self.step = Self::failed(state, &format!("no answer to command {i}")),
            _ => {}
        }
        // The controller queues reports; a busy place has hundreds a second.
        // At most one line per call, as for Wi-Fi.
        let mut buf = [0; 300];
        for _ in 0..16 {
            let Ok(n @ 1..) = controller.next(&mut buf) else {
                return;
            };
            let packet = &buf[..n];
            if let Step::Wait(i, _) = self.step {
                match Bluetooth::answer(packet, commands[i]) {
                    Some(0) if i + 1 == commands.len() => {
                        println!("# bluetooth listening");
                        self.step = Step::Listen;
                        state.set_trouble(Radio::Bluetooth, None);
                    }
                    Some(0) => self.step = Step::Send(i + 1, now),
                    Some(status) => self.step = Self::failed(state, &format!("error {status:#04x} from command {i}")),
                    None => {}
                }
            }
            let (count, found) = self.reports.push(packet);
            bump(&state.counters.adverts, count);
            let mut printed = false;
            for (rid, rssi_dbm) in found.into_iter().filter(|_| wanted) {
                drones.heard(&rid, rssi_dbm, now.as_millis());
                let key: [&[u8]; 3] = [&rid.sender, rid.transport.as_str().as_bytes(), &rid.messages];
                if self.throttle.allow(&key, now.as_millis()) {
                    state.emit(xng_mini_core::modes::RID_BT, RidLine { rid: &rid, rssi_dbm, channel: 0 });
                    printed = true;
                }
            }
            if printed {
                return;
            }
        }
    }

    fn failed(state: &State, what: &str) -> Step {
        state.set_trouble(Radio::Bluetooth, Some(format!("Bluetooth failed: {what}")));
        Step::Send(0, Instant::now() + RETRY)
    }
}
