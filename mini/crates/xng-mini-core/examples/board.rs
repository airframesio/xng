//! A board without the board: the settings page and the interface of
//! `mini/API.md` on this computer, for work on the page and on apps.
//!
//! ```text
//! cargo run -p xng-mini-core --example board            on a joined network
//! cargo run -p xng-mini-core --example board -- setup   in setup mode
//! ```
//!
//! It listens on 127.0.0.1:8088, the device password is `ABCD-EFGH-JKMN`, and
//! settings last until it ends.

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Instant;
use xng_mini_core::api::{Api, Board, Info, Request, Via};
use xng_mini_core::{auth::own_host, http, modes::Radio, Radios, Settings};

const PAGE: &str = include_str!("../../../web/index.html");

struct Fake(Instant);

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
            "address": "127.0.0.1",
            "memory_free": 60_000,
        })
    }
    fn trouble(&self, radio: Radio) -> Option<String> {
        (radio == Radio::Sx1262).then(|| "No answer from the SX1262. Is it connected?".into())
    }
    fn lines(&self) -> Value {
        let lines = include_str!("../../../testdata/lines.txt").lines().filter(|l| l.starts_with("wifi_beacon") || l.starts_with("fanet"));
        (1..).zip(lines).map(|(n, l)| json!({ "seq": n, "mode": "rid-wifi", "line": l })).collect()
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
    let setup = std::env::args().nth(1).as_deref() == Some("setup");
    let via = if setup { Via::Setup } else { Via::Network };
    let info = Info {
        version: env!("CARGO_PKG_VERSION"),
        board: "Simulated board",
        id: "e4b0638ad404".into(),
        radios: Radios { wifi: true, wifi_5ghz: false, bluetooth: true, sx1262: true },
        mode: if setup { "setup" } else { "network" },
    };
    let mut api = Api::new(info, Settings { key: "ABCD-EFGH-JKMN".into(), ..Default::default() });
    let mut board = Fake(Instant::now());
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
            println!("{} {} {}", r.method, r.path, reply.status);
            (reply.status, "application/json", reply.body.to_string())
        };
        let _ = stream.write_all(http::head(status, kind, "", body.len()).as_bytes());
        let _ = stream.write_all(body.as_bytes());
    }
}
