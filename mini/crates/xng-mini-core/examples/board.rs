//! A board without the board: the settings page and the interface of
//! `mini/API.md` on this computer, for work on the page and on apps.
//!
//! ```text
//! cargo run -p xng-mini-core --example board            on a joined network
//! cargo run -p xng-mini-core --example board -- setup   in setup mode
//! cargo run -p xng-mini-core --example board -- failed  the same, after a wrong Wi-Fi password
//! ```
//!
//! In setup mode it "joins" any network but one with the password `wrongwrong`.
//!
//! It listens on 127.0.0.1:8088, the device password is `ABCD-EFGH-JKMN`, and
//! settings last until it ends.

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Instant;
use xng_mini_core::api::{Api, Board, Info, Request, Via};
use xng_mini_core::join::{list, networks, Found, Join, Security, Why};
use xng_mini_core::{auth::own_host, http, modes::Radio, Radios, Settings};

const PAGE: &str = include_str!("../../../web/index.html");

struct Fake(Instant, Join, Option<Instant>);

impl Fake {
    /// A try to join takes two seconds.
    fn join(&self) -> Join {
        if self.2.is_some_and(|t| t.elapsed().as_secs() < 2) { Join::Joining } else { self.1 }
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
        let lines = include_str!("../../../testdata/lines.txt").lines().filter(|l| l.starts_with("wifi_beacon") || l.starts_with("fanet"));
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
        self.0.elapsed().as_millis() as u64
    }
    fn random(&mut self, out: &mut [u8]) {
        std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(out)).expect("random numbers");
    }
    fn save(&mut self, _: &Settings) -> bool {
        true
    }
}

fn main() {
    let mode = std::env::args().nth(1);
    let setup = mode.is_some();
    let join = match mode.as_deref() {
        None => Join::Joined,
        Some("failed") => Join::Failed(Why::Password),
        Some(_) => Join::Off,
    };
    let via = if setup { Via::Setup } else { Via::Network };
    let info = Info {
        version: env!("CARGO_PKG_VERSION"),
        board: "Simulated board",
        id: "e4b0638ad404".into(),
        radios: Radios { wifi: true, wifi_5ghz: false, bluetooth: true, sx1262: true },
        mode: if setup { "setup" } else { "network" },
    };
    let mut api = Api::new(info, Settings { key: "ABCD-EFGH-JKMN".into(), ..Default::default() });
    let mut board = Fake(Instant::now(), join, None);
    let listener = TcpListener::bind("127.0.0.1:8088").expect("port 8088");
    println!("http://127.0.0.1:8088/");
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let (mut received, mut buf) = (Vec::new(), [0; 1024]);
        while matches!(http::parse(&received), Ok(None)) {
            match stream.read(&mut buf) {
                Ok(n @ 1..) => received.extend(&buf[..n]),
                _ => break,
            }
        }
        let Ok(Some(r)) = http::parse(&received) else { continue };
        let (status, kind, body) = if !own_host(r.host, [127, 0, 0, 1], "airframes-8ad404") || r.method != "GET" && !r.trusted {
            (403, "application/json", json!({ "error": "Not from this board's page." }).to_string())
        } else if r.method == "GET" && r.path == "/" {
            (200, "text/html; charset=utf-8", PAGE.into())
        } else {
            let r = Request { via, method: r.method, path: r.path, authorization: r.authorization, body: r.body };
            let reply = api.handle(&r, &mut board);
            if setup && r.method == "PUT" && reply.status == 200 {
                let wifi = &api.settings().wifi;
                board.1 = match (wifi.join, wifi.password.as_str()) {
                    (false, _) => Join::Off,
                    (_, "wrongwrong") => Join::Failed(Why::Password),
                    _ => Join::Joined,
                };
                board.2 = Some(Instant::now());
            }
            println!("{} {} {}", r.method, r.path, reply.status);
            (reply.status, "application/json", reply.body.to_string())
        };
        let _ = stream.write_all(http::head(status, kind, "", body.len()).as_bytes());
        let _ = stream.write_all(body.as_bytes());
    }
}
