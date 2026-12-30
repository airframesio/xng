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
//! settings last until it ends. It takes updates with the image for the LilyGo
//! T-Display S3 Long and then says it has that version; one whose version ends
//! in `-bad` "does not work", and the old one comes back.

mod simulated;

use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use xng_mini_core::api::Via;
use xng_mini_core::{auth::own_host, http};

const PAGE: &str = include_str!("../../../web/index.html");

fn main() {
    let mode = std::env::args().nth(1);
    let via = if mode.is_some() { Via::Setup } else { Via::Network };
    let mut board = simulated::Simulated::new(mode.as_deref());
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
        let (status, kind, proof, body) = if !own_host(r.host, [127, 0, 0, 1], "airframes-8ad404") || r.method != "GET" && !r.trusted {
            (403, "application/json", String::new(), json!({ "error": "Not from this board's page." }).to_string())
        } else if r.method == "GET" && r.path == "/" {
            (200, "text/html; charset=utf-8", String::new(), PAGE.into())
        } else {
            let reply = board.answer(via, r.method, r.path, r.authorization, r.body);
            (reply.status, "application/json", reply.proof, reply.body.to_string())
        };
        let _ = stream.write_all(http::head(status, kind, &proof, body.len()).as_bytes());
        let _ = stream.write_all(body.as_bytes());
    }
}
