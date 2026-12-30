//! Bluetooth LE with the chip's own radio: advertisements with Remote ID, or
//! all of them, and the interface for an app that connects.

use crate::state::{State, bump};
use alloc::{boxed::Box, format, string::{String, ToString}};
use embassy_executor::Spawner;
use embassy_time::Instant;
use esp_hal::peripherals::BT;
use esp_println::println;
use esp_radio::ble::{Config, controller::BleConnector};
use xng_mini_ble::{Radio as Link, Scan};
use xng_mini_core::api::{Request, Via};
use xng_mini_core::modes::{Radio, BLE};
use xng_mini_core::{AdvertLine, RidLine, Throttle};

/// How often an advertisement without Remote ID goes out again.
const REPEAT_MS: u64 = 10_000;

pub struct Receiver {
    /// Until Bluetooth is first wanted: starting it takes memory.
    device: Option<BT<'static>>,
    spawner: Spawner,
    link: &'static Link,
    listening: bool,
    /// It did not start.
    failed: Option<String>,
    throttle: Throttle<128>,
}

impl Receiver {
    pub fn new(device: BT<'static>, spawner: Spawner) -> Self {
        let link = Box::leak(Box::default());
        Self { device: Some(device), spawner, link, listening: false, failed: None, throttle: Default::default() }
    }

    pub fn poll(&mut self, state: &'static State, drones: &mut crate::Drones) {
        let job = state.job(Radio::Bluetooth);
        let all = job.is_some_and(|t| t.mode.id == BLE);
        let connectable = state.api.borrow().settings().bluetooth.connect;
        self.link.connectable.set(connectable);
        self.link.scan.set(match job {
            None => Scan::Off,
            Some(_) if state.job(Radio::Wifi).is_some() => Scan::Shared,
            Some(_) => Scan::Full,
        });
        if let Some(device) = self.device.take_if(|_| connectable || job.is_some()) {
            self.failed = match BleConnector::new(device, Config::default()) {
                Ok(c) => match run(c, self.link, state) {
                    Ok(task) => {
                        self.spawner.spawn(task);
                        None
                    }
                    Err(_) => Some("no room for its task".into()),
                },
                Err(e) => Some(format!("{e:?}")),
            };
        }
        let listening = self.link.listening();
        if listening && !self.listening {
            println!("# bluetooth listening");
        }
        self.listening = listening;
        state.set_trouble(Radio::Bluetooth, self.failed.clone().or_else(|| self.link.trouble()).filter(|_| job.is_some()).map(|t| format!("Bluetooth failed: {t}")));

        // At most one line per call, as for Wi-Fi.
        while let (Some(job), Some(a)) = (job, self.link.take()) {
            bump(&state.counters.adverts, 1);
            let (rssi_dbm, now_ms) = (a.rssi_dbm, Instant::now().as_millis());
            if let Some(rid) = a.remote_id() {
                drones.heard(&rid, rssi_dbm, now_ms);
                let key: [&[u8]; 3] = [&rid.sender, rid.transport.as_str().as_bytes(), &rid.messages];
                if self.throttle.allow(&key, now_ms) {
                    state.emit(job.mode.id, RidLine { rid: &rid, rssi_dbm, channel: 0 });
                    return;
                }
            } else if all && self.throttle.allow_every(REPEAT_MS, &[&a.sender, &a.data], now_ms) {
                state.emit(BLE, AdvertLine(&a));
                return;
            }
        }
    }
}

#[embassy_executor::task]
async fn run(controller: BleConnector<'static>, link: &'static Link, state: &'static State) {
    let name = state.api.borrow().info.hostname();
    xng_mini_ble::run(controller, link, &name, |r| {
        let reply = state.answer(&Request { via: Via::Bluetooth, method: r.method, path: r.path, authorization: r.authorization, body: r.body });
        (reply.status, reply.proof, reply.body.to_string())
    })
    .await
}
