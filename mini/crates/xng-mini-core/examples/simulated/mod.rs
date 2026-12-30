//! The board that is not there, for the examples here and in `xng-mini-ble`.

use serde_json::{json, Value};
use std::io::Read;
use std::time::Instant;
use xng_mini_core::api::{Api, Board, Info, Reply, Request, Via};
use xng_mini_core::join::{list, networks, Found, Join, Security, Why};
use xng_mini_core::{modes::Radio, Radios, Settings};

pub struct Simulated {
    api: Api,
    board: Fake,
    setup: bool,
}

fn info(version: &'static str, setup: bool) -> Info {
    Info {
        version,
        board: "Simulated board",
        image: "lilygo-t-display-s3-long",
        id: "e4b0638ad404".into(),
        radios: Radios { wifi: true, wifi_5ghz: false, bluetooth: true, sx1262: true, screen: true },
        mode: if setup { "setup" } else { "network" },
    }
}

impl Simulated {
    /// `mode`: `setup`, `failed` or nothing, as in `board.rs`.
    pub fn new(mode: Option<&str>) -> Self {
        let join = match mode {
            None => Join::Joined,
            Some("failed") => Join::Failed(Why::Password),
            Some(_) => Join::Off,
        };
        let api = Api::new(info(env!("CARGO_PKG_VERSION"), mode.is_some()), Settings { key: "ABCD-EFGH-JKMN".into(), ..Default::default() });
        let board = Fake { start: Instant::now(), join, tried: None, firmware: Vec::new(), trial: None, rolled_back: false };
        Self { api, board, setup: mode.is_some() }
    }

    pub fn answer(&mut self, via: Via, method: &str, path: &str, authorization: &str, body: &[u8]) -> Reply {
        let reply = self.api.handle(&Request { via, method, path, authorization, body }, &mut self.board);
        if self.setup && method == "PUT" && path.ends_with("/config") && reply.status == 200 {
            let wifi = &self.api.settings().wifi;
            self.board.join = match (wifi.join, wifi.password.as_str()) {
                (false, _) => Join::Off,
                (_, "wrongwrong") => Join::Failed(Why::Password),
                _ => Join::Joined,
            };
            self.board.tried = Some(Instant::now());
        }
        println!("{method} {path} {}", reply.status);
        if reply.body["restarting"] == true {
            self.start_new_version();
        }
        reply
    }

    fn start_new_version(&mut self) {
        let new = self.board.firmware[48..80].split(|b| *b == 0).next().unwrap_or_default();
        let new: &'static str = String::from_utf8_lossy(new).into_owned().leak();
        self.board.rolled_back = new.ends_with("-bad");
        self.board.trial = (!self.board.rolled_back).then(Instant::now);
        self.board.start = Instant::now();
        let version = if self.board.rolled_back { self.api.info.version } else { new };
        self.api = Api::new(info(version, self.setup), self.api.settings().clone());
    }
}

struct Fake {
    start: Instant,
    join: Join,
    tried: Option<Instant>,
    firmware: Vec<u8>,
    /// Since when an update has been on trial.
    trial: Option<Instant>,
    rolled_back: bool,
}

impl Fake {
    /// A try to join takes two seconds.
    fn join(&self) -> Join {
        if self.tried.is_some_and(|t| t.elapsed().as_secs() < 2) { Join::Joining } else { self.join }
    }
}

impl Board for Fake {
    fn status(&self) -> Value {
        json!({
            "boot": 1,
            "messages": { "total": 2, "by_mode": { "rid-wifi": 1, "fanet": 1 } },
            "wifi_frames": self.now_ms() / 4,
            "wifi_dropped": 0,
            "bluetooth_adverts": self.now_ms() / 20,
            "sx1262_packets": 1,
            "sx1262_bad_packets": 0,
            "address": (self.join() == Join::Joined).then_some("127.0.0.1"),
            "memory_free": 60_000,
            "network": self.join().view(),
        })
    }
    fn trouble(&self, radio: Radio) -> Option<String> {
        (radio == Radio::Sx1262).then(|| "No answer from the SX1262. Is it connected?".into())
    }
    fn lines(&self) -> Value {
        let lines = include_str!("../../../../testdata/lines.txt").lines().filter(|l| l.starts_with("wifi_beacon") || l.starts_with("fanet"));
        (1..).zip(lines).map(|(n, l)| json!({ "seq": n, "mode": "rid-wifi", "line": l })).collect()
    }
    fn networks(&mut self) -> Value {
        let one = |ssid: &str, rssi_dbm, security| Found { ssid: ssid.into(), rssi_dbm, channel: 6, security };
        let found = vec![
            one("Home", -48, Security::Password),
            one("Café <guest>", -71, Security::Open),
            one("Office", -77, Security::Unsupported),
        ];
        list(false, &networks(found))
    }
    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
    fn random(&mut self, out: &mut [u8]) {
        std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(out)).expect("random numbers");
    }
    fn save(&mut self, _: &Settings) -> bool {
        true
    }
    fn write_firmware(&mut self, offset: u32, block: &[u8]) -> bool {
        self.firmware.truncate(offset as usize);
        self.firmware.extend(block);
        // About what flash takes.
        std::thread::sleep(std::time::Duration::from_millis(40));
        true
    }
    fn use_firmware(&mut self) -> bool {
        true
    }
    fn on_trial(&self) -> bool {
        self.trial.is_some_and(|t| t.elapsed().as_secs() < 5)
    }
    fn rolled_back(&self) -> bool {
        self.rolled_back
    }
}
