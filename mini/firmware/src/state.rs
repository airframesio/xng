//! What the parts of the firmware share. Everything here runs on one
//! executor, so plain cells do; the Wi-Fi driver's own task has its inbox in
//! `wifi.rs`.

use crate::store::Store;
use alloc::{collections::VecDeque, string::{String, ToString}, vec::Vec};
use core::cell::{Cell, RefCell};
use core::fmt::Display;
use embassy_time::Instant;
use esp_println::println;
use serde_json::{json, Value};
use xng_mini_core::api::{Api, Board, Start};
use xng_mini_core::join::{self, Found, Join};
use xng_mini_core::modes::{Radio, Task};
use xng_mini_core::Settings;

/// Lines kept for the settings page and for whoever reads them over the
/// network.
const KEPT: usize = 24;

/// A list of networks is not made again for this long.
const FRESH: embassy_time::Duration = embassy_time::Duration::from_secs(10);

/// Counters since the start.
#[derive(Default)]
pub struct Counters {
    pub wifi_frames: Cell<u32>,
    pub wifi_dropped: Cell<u32>,
    pub adverts: Cell<u32>,
    pub packets: Cell<u32>,
    pub bad_packets: Cell<u32>,
}

/// Lines sent.
#[derive(Default)]
pub struct Log {
    pub count: u32,
    kept: VecDeque<(&'static str, String)>,
    by_mode: alloc::collections::BTreeMap<&'static str, u32>,
}

impl Log {
    /// The first line after number `seen`, and its number.
    #[cfg(feature = "wifi")]
    pub fn after(&self, seen: u32) -> Option<(u32, &str)> {
        let first = self.count - self.kept.len() as u32;
        let i = seen.max(first) - first;
        self.kept.get(i as usize).map(|(_, l)| (first + i + 1, l.as_str()))
    }
}

pub struct State {
    /// Different after every start: the counters began again.
    boot: u32,
    setup: bool,
    pub api: RefCell<Api>,
    store: RefCell<Store>,
    pub log: RefCell<Log>,
    pub counters: Counters,
    /// Per radio, by `Radio as usize`: why it is not listening.
    trouble: [RefCell<Option<String>>; 3],
    /// Per radio: what it should listen for.
    jobs: Cell<[Option<Task>; 3]>,
    /// New firmware is coming in.
    updating: Cell<bool>,
    /// The address on a joined network.
    pub address: Cell<Option<[u8; 4]>>,
    pub join: Cell<Join>,
    /// Goes up when settings come in during setup, for `net.rs` to try them.
    #[cfg(feature = "wifi")]
    pub settings_number: Cell<u32>,
    /// Wi-Fi networks near the board, and when they were looked for.
    pub networks: RefCell<Vec<Found>>,
    pub scanned: Cell<Option<Instant>>,
    /// Somebody wants to see them.
    pub scan: Cell<bool>,
    /// Restart when this time has come.
    restart: Cell<Option<(Instant, Start)>>,
    /// The last request to the settings page or the interface.
    #[cfg(feature = "wifi")]
    pub used: Cell<Instant>,
}

impl State {
    pub fn new(api: Api, store: Store) -> Self {
        let state = Self {
            setup: api.info.mode == "setup",
            boot: esp_hal::rng::Rng::new().random(),
            api: RefCell::new(api),
            store: RefCell::new(store),
            log: Default::default(),
            counters: Default::default(),
            trouble: Default::default(),
            updating: Cell::new(false),
            address: Cell::new(None),
            jobs: Default::default(),
            join: Default::default(),
            #[cfg(feature = "wifi")]
            settings_number: Cell::new(0),
            networks: Default::default(),
            scanned: Cell::new(None),
            scan: Cell::new(false),
            restart: Cell::new(None),
            #[cfg(feature = "wifi")]
            used: Cell::new(Instant::now()),
        };
        state.after(None);
        state
    }

    /// Send a line to xng.
    pub fn emit(&self, mode: &'static str, line: impl Display) {
        let line = line.to_string();
        println!("{}", line);
        let mut log = self.log.borrow_mut();
        log.count = log.count.wrapping_add(1);
        *log.by_mode.entry(mode).or_default() += 1;
        if log.kept.len() == KEPT {
            log.kept.pop_front();
        }
        log.kept.push_back((mode, line));
    }

    /// The radio listens, or why it does not. News go out on a status line.
    pub fn set_trouble(&self, radio: Radio, trouble: Option<String>) {
        let mut now = self.trouble[radio as usize].borrow_mut();
        if *now != trouble {
            if let Some(t) = &trouble {
                println!("# {:?}: {}", radio, t);
            }
            *now = trouble;
        }
    }

    pub fn job(&self, radio: Radio) -> Option<Task> {
        // An update has the chip's own radio to itself.
        let busy = self.updating.get() && radio != Radio::Sx1262;
        self.jobs.get()[radio as usize].filter(|_| !busy)
    }

    #[cfg(feature = "wifi")]
    pub fn answer(&self, r: &xng_mini_core::api::Request) -> xng_mini_core::api::Reply {
        let reply = self.api.borrow_mut().handle(r, &mut Hardware(self));
        self.after(reply.restart);
        self.updating.set(self.api.borrow_mut().updating(&Hardware(self)));
        self.try_network(r.method, r.path, reply.status);
        reply
    }

    pub fn answer_line(&self, line: &str) -> Option<String> {
        let answer = self.api.borrow_mut().handle_line(line, &mut Hardware(self));
        let (text, restart) = answer?;
        self.after(restart);
        #[cfg(feature = "wifi")]
        {
            let mut words = line.split_whitespace();
            let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
            self.try_network(method, path, if text.starts_with("@ 200 ") { 200 } else { 0 });
        }
        Some(text)
    }

    /// In setup mode new settings are tried at once, while the setup network
    /// stays: whoever sent them learns if the password is right.
    #[cfg(feature = "wifi")]
    fn try_network(&self, method: &str, path: &str, status: u16) {
        // The blocks of an update are sent with PUT too.
        if self.setup && method == "PUT" && path == "/api/v1/config" && status == 200 {
            let join = self.api.borrow().settings().wifi.join;
            bump(&self.settings_number, 1);
            self.address.set(None);
            self.join.set(if join { Join::Joining } else { Join::Off });
        }
    }

    /// Take up what a request changed. A restart leaves time for the reply to
    /// go out.
    fn after(&self, restart: Option<Start>) {
        let api = self.api.borrow();
        self.jobs.set([Radio::Wifi, Radio::Bluetooth, Radio::Sx1262].map(|r| api.settings().task(crate::board::RADIOS, r)));
        if let Some(start) = restart {
            self.restart.set(Some((Instant::now() + embassy_time::Duration::from_millis(700), start)));
        }
    }

    /// An update that stopped coming ends by itself.
    pub fn check_update(&self) {
        if self.updating.get() {
            self.updating.set(self.api.borrow_mut().updating(&Hardware(self)));
        }
    }

    /// The restart is into new firmware.
    #[cfg(feature = "wifi")]
    pub fn updated(&self) -> bool {
        self.api.borrow().updated()
    }

    pub fn on_trial(&self) -> bool {
        self.store.borrow().on_trial()
    }

    /// The new firmware works, so it stays, if that can be stored.
    pub fn confirm(&self) -> bool {
        self.store.borrow_mut().confirm()
    }

    pub fn restart_due(&self) -> Option<Start> {
        self.restart.get().filter(|(at, _)| Instant::now() >= *at).map(|(_, start)| start)
    }
}

/// The board, as the interface sees it while `State::api` is borrowed.
struct Hardware<'a>(&'a State);

impl Board for Hardware<'_> {
    fn status(&self) -> Value {
        let (c, log) = (&self.0.counters, self.0.log.borrow());
        json!({
            "boot": self.0.boot,
            "messages": { "total": log.count, "by_mode": log.by_mode },
            "wifi_frames": c.wifi_frames.get(),
            "wifi_dropped": c.wifi_dropped.get(),
            "bluetooth_adverts": c.adverts.get(),
            "sx1262_packets": c.packets.get(),
            "sx1262_bad_packets": c.bad_packets.get(),
            "address": self.0.address.get().map(|[a, b, c, d]| alloc::format!("{a}.{b}.{c}.{d}")),
            "network": self.0.join.get().view(),
            "memory_free": esp_alloc::HEAP.free(),
        })
    }

    fn trouble(&self, radio: Radio) -> Option<String> {
        self.0.trouble[radio as usize].borrow().clone()
    }

    fn lines(&self) -> Value {
        let log = self.0.log.borrow();
        let first = log.count - log.kept.len() as u32 + 1;
        (first..).zip(&log.kept).map(|(seq, (mode, line))| json!({ "seq": seq, "mode": mode, "line": line })).collect()
    }

    fn networks(&mut self) -> Value {
        let s = self.0;
        // The setup network would suffer from a search, so it has the list
        // from before it opened.
        let old = s.scanned.get().is_none_or(|t| t.elapsed() > FRESH);
        if old && !s.setup {
            s.scan.set(true);
        }
        join::list(s.scan.get(), &s.networks.borrow())
    }

    fn now_ms(&self) -> u64 {
        Instant::now().as_millis()
    }

    fn random(&mut self, out: &mut [u8]) {
        esp_hal::rng::Rng::new().read(out);
    }

    fn save(&mut self, settings: &Settings) -> bool {
        self.0.store.borrow_mut().save(settings)
    }

    fn write_firmware(&mut self, offset: u32, block: &[u8]) -> bool {
        self.0.store.borrow_mut().write_firmware(offset, block)
    }

    fn use_firmware(&mut self) -> bool {
        self.0.store.borrow_mut().use_firmware()
    }

    fn on_trial(&self) -> bool {
        self.0.store.borrow().on_trial()
    }

    fn rolled_back(&self) -> bool {
        self.0.store.borrow().rolled_back()
    }
}

pub fn bump(counter: &Cell<u32>, by: u32) {
    counter.set(counter.get().wrapping_add(by));
}
