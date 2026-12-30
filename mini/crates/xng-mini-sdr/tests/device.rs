//! The whole device on this computer: a made-up dongle that hears ACARS, the
//! web API over a real socket, and the ports messages come out of.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use xng_mini_sdr::device::{Device, Platform, Radio, Tuning};
use xng_mini_sdr::{http, outputs::Outputs, testkit};
use xng_mode_acars::modulate::{burst_iq, FrameSpec};

#[derive(Default)]
struct Board {
    saved: Mutex<Option<String>>,
    tuned: Arc<Mutex<Vec<Tuning>>>,
    restarted: Mutex<u32>,
}

struct Dongle {
    tuned: Arc<Mutex<Vec<Tuning>>>,
    data: Vec<u8>,
    pos: usize,
}

impl Radio for Dongle {
    fn model(&self) -> String {
        "Test dongle".into()
    }
    fn tune(&mut self, t: &Tuning) -> Result<(), String> {
        self.tuned.lock().unwrap().push(t.clone());
        let spec = FrameSpec { mode: '2', tail: "N12345", ack: None, label: "H1", block_id: '4', msg_num: Some("D12A"), flight: Some("XX1234"), text: "HELLO FROM A SMALL CHIP", etb: false };
        let mut iq = vec![Default::default(); 12_000];
        iq.extend(burst_iq(&spec, 48e3, 0.0, 0.5));
        iq.resize(iq.len() + 12_000, Default::default());
        self.data = testkit::as_dongle(&iq, 48e3, t.rate as f64, 131_550_000f64 - t.center_hz as f64, 50.0, 2.0);
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        for b in buf.iter_mut() {
            *b = self.data[self.pos % self.data.len()];
            self.pos += 1;
        }
        // Twice real time.
        std::thread::sleep(Duration::from_micros(buf.len() as u64 * 1_000_000 / 4_800_000));
        Ok(buf.len())
    }
}

impl Platform for Board {
    fn board(&self) -> String {
        "Test board".into()
    }
    fn firmware(&self) -> String {
        "1.2.3".into()
    }
    fn device_id(&self) -> String {
        "a0b1c2d3e4f5".into()
    }
    fn open_radio(&self) -> Result<Box<dyn Radio>, String> {
        Ok(Box::new(Dongle { tuned: self.tuned.clone(), data: vec![], pos: 0 }))
    }
    fn save(&self, c: &str) -> Result<(), String> {
        *self.saved.lock().unwrap() = Some(c.into());
        Ok(())
    }
    fn random(&self, out: &mut [u8]) {
        out.fill(1 + *self.restarted.lock().unwrap() as u8);
    }
    fn restart(&self) {
        *self.restarted.lock().unwrap() += 1;
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn ask(port: u16, method: &str, path: &str, headers: &str, body: &[u8]) -> (u16, Value) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(s, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}Content-Length: {}\r\n\r\n", body.len()).unwrap();
    // The answer may come before all of a refused body is read.
    let _ = s.write_all(body);
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    let status = out.split(' ').nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(out.split("\r\n\r\n").nth(1).unwrap()).unwrap())
}

/// As the app does it: signed with the device password.
fn change(d: &Device, port: u16, method: &str, path: &str, body: &[u8]) -> (u16, Value) {
    let nonce = ask(port, "GET", "/api/v1/nonce", "", b"").1["nonce"].as_str().unwrap().to_string();
    let signed = xng_mini_core::auth::authorization(d.key(), method, path, &nonce, body);
    ask(port, method, path, &format!("X-Airframes: 1\r\nAuthorization: {signed}\r\n"), body)
}

/// The reason reaches whoever sent too much, though the rest is not read.
#[test]
fn a_refused_request_is_answered_whole() {
    let d = Device::new(Arc::new(Board::default()), None);
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || http::serve(d, l));
    for _ in 0..300 {
        let (status, v) = ask(port, "PUT", "/api/v1/config", "", &[b' '; 20_000]);
        assert_eq!((status, v["error"].as_str()), (400, Some("That request makes no sense.")));
    }
}

/// Nobody on the way can ask for something else in the app's name.
#[test]
fn the_query_is_signed_too() {
    let d = Device::new(Arc::new(Board::default()), None);
    let get = |signed: &str, query: &str| {
        let nonce = d.nonce();
        let authorization = xng_mini_core::auth::authorization(d.key(), "GET", signed, &nonce, b"");
        let r = http::Request { via: xng_mini_core::api::Via::Network, method: "GET", path: "/api/v1/messages", query, authorization: &authorization, body: b"" };
        http::handle(&d, &r).proof
    };
    assert!(!get("/api/v1/messages?since=5", "since=5").is_empty() && !get("/api/v1/messages", "").is_empty());
    assert!(get("/api/v1/messages?since=5", "since=9").is_empty() && get("/api/v1/messages", "since=9").is_empty());
}

fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(x) = f() {
            return x;
        }
        assert!(Instant::now() < end, "no {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_device_from_dongle_to_network() {
    let board = Arc::new(Board::default());
    let d = Device::new(board.clone(), None);
    let (json_port, beast_port) = (free_port(), free_port());
    d.start(Outputs::on_ports(json_port, beast_port)).unwrap();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let server = d.clone();
    std::thread::spawn(move || http::serve(server, l));
    const APP: &str = "X-Airframes: 1\r\n";

    let (_, info) = ask(port, "GET", "/api/v1/system/info", "", b"");
    assert_eq!(info["product"], "Airframes Decoder");
    assert_eq!(info["device_name"], "Test board E4F5");
    assert_eq!(info["hostname"], "airframes-d3e4f5");
    // Not for a web page elsewhere whose name leads here, to read or to write.
    for method in ["GET", "PUT"] {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(s, "{method} /api/v1/config HTTP/1.1\r\nHost: evil.example\r\nX-Airframes: 1\r\n\r\n").unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        assert!(out.starts_with("HTTP/1.1 403 "), "{out}");
    }

    // Someone listening on the JSON port and over UDP before the first message.
    let feed = TcpStream::connect(("127.0.0.1", json_port)).unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let target = udp.local_addr().unwrap().to_string();
    let (status, c) = change(&d, port, "PUT", "/api/v1/config", json!({ "name": "Roof", "station": "KE-TEST1", "udp": [target] }).to_string().as_bytes());
    assert_eq!((status, c["name"].as_str()), (200, Some("Roof")));
    assert!(board.saved.lock().unwrap().as_ref().unwrap().contains("KE-TEST1"));

    let first = wait_for("message", || ask(port, "GET", "/api/v1/messages", "", b"").1.get(0).cloned());
    assert_eq!(first["message"]["mode"], "acars_poa");
    assert_eq!(first["message"]["body"]["text"], "HELLO FROM A SMALL CHIP");
    assert_eq!(first["message"]["frequency_hz"], 131_550_000);

    let mut line = String::new();
    BufReader::new(feed).read_line(&mut line).unwrap();
    let mut packet = [0u8; 4096];
    let n = udp.recv(&mut packet).unwrap();
    for j in [line.as_bytes(), &packet[..n]] {
        // What acarsdec sends, which everything reads.
        let v: Value = serde_json::from_slice(j).unwrap();
        assert_eq!((v["label"].as_str(), v["freq"].as_f64()), (Some("H1"), Some(131.55)), "{v}");
        assert_eq!(v["station_id"], "KE-TEST1");
    }

    let (_, s) = ask(port, "GET", "/api/v1/status", "", b"");
    assert_eq!(s["radio"]["state"], "listening");
    assert_eq!(s["radio"]["model"], "Test dongle");
    assert!(s["messages"]["total"].as_u64().unwrap() >= 1);
    assert_eq!(s["feed"]["sent"], 0, "feeding is off until someone turns it on");

    // Another mode, gain and amplifier power take effect at once.
    let new = json!({ "jobs": [{ "mode": "adsb" }], "gain_tenths_db": 402, "bias_tee": true });
    assert_eq!(change(&d, port, "PUT", "/api/v1/config", new.to_string().as_bytes()).0, 200);
    let t = wait_for("new tuning", || board.tuned.lock().unwrap().iter().find(|t| t.center_hz == 1_090_000_000).cloned());
    assert_eq!((t.rate, t.gain_tenths_db, t.bias_tee), (2_000_000, Some(402), true));

    // What is refused, and that it changes nothing.
    let before = ask(port, "GET", "/api/v1/config", "", b"").1;
    let put = |v: Value| change(&d, port, "PUT", "/api/v1/config", v.to_string().as_bytes());
    for (method, path) in [("PUT", "/api/v1/config"), ("POST", "/api/v1/system/reboot"), ("POST", "/api/v1/system/reset")] {
        assert_eq!(ask(port, method, path, APP, b"{}").0, 401, "{method} {path} unsigned");
    }
    assert_eq!(change(&d, port, "POST", "/api/v1/system/reset", b"").0, 403);
    assert_eq!(ask(port, "GET", "/api/v1/key", "", b"").0, 403);
    assert_eq!(ask(port, "PUT", "/api/v1/config", "", b"{\"name\":\"x\"}").0, 403);
    assert_eq!(ask(port, "POST", "/api/v1/system/reboot", "", b"").0, 403);
    for bad in [
        json!({ "jobs": [] }),
        json!({ "jobs": [{ "mode": "telepathy" }] }),
        json!({ "jobs": [{ "mode": "acars", "channels": [131_550_000, 136_975_000] }] }),
        json!({ "station": "", "feed_airframes": true }),
        json!({ "station": "a b" }),
        json!({ "udp": ["nowhere"] }),
        json!({ "gain_tenths_db": 9000 }),
        json!({ "volume": 11 }),
        json!([]),
    ] {
        let (status, v) = put(bad.clone());
        assert_eq!(status, 422, "{bad} {v}");
        assert!(v["error"].as_str().is_some_and(|e| e.len() > 5));
    }
    assert_eq!(ask(port, "PUT", "/api/v1/config", APP, &vec![b' '; 20_000]).0, 400);
    assert_eq!(ask(port, "GET", "/api/v1/config", "", b"").1, before);
    assert_eq!(ask(port, "GET", "/nothing", "", b"").0, 404);

    assert_eq!(*board.restarted.lock().unwrap(), 0);
    assert_eq!(change(&d, port, "POST", "/api/v1/system/reboot", b"").0, 200);
    wait_for("restart", || (*board.restarted.lock().unwrap() == 1).then_some(()));
    d.stop();
}

#[test]
fn every_mode_has_a_plan_that_works() {
    let (_, modes) = {
        let d = Device::new(Arc::new(Board::default()), None);
        let r = http::handle_line(&d, "GET /api/v1/modes").unwrap();
        (r.status, serde_json::from_str::<Value>(r.body.strip_prefix("@ 200 ").unwrap()).unwrap())
    };
    for m in modes.as_array().unwrap() {
        let c = xng_mini_sdr::config::Config::default().patched(&json!({ "jobs": [{ "mode": m["id"] }] })).unwrap();
        let p = &c.plans().unwrap()[0];
        // The two ranges an RTL-SDR runs at.
        assert!((225_001..=300_000).contains(&p.rate) || (900_001..=3_200_000).contains(&p.rate), "{p:?}");
        // The dongle hears its own oscillator at the center.
        let clear = p.channels.iter().all(|&f| f.abs_diff(p.center_hz) >= 12_500);
        assert!(clear || matches!(p.id, "adsb" | "uat"), "{p:?}");
    }
}

#[test]
fn settings_that_no_longer_make_sense_give_way_to_the_defaults() {
    let d = Device::new(Arc::new(Board::default()), Some("{\"jobs\":[{\"mode\":\"gone\"}]}"));
    assert_eq!(d.config(), Default::default());
    let d = Device::new(Arc::new(Board::default()), Some("{\"name\":\"Attic\"}"));
    assert_eq!(d.name(), "Attic");
}

#[test]
fn the_password_stays_until_a_reset_over_usb() {
    let board = Arc::new(Board::default());
    let d = Device::new(board.clone(), None);
    let key = d.key().to_string();
    assert_eq!(http::handle_line(&d, "GET /api/v1/key").unwrap().body, format!("@ 200 {{\"key\":\"{key}\"}}"));
    let r = http::handle_line(&d, "PUT /api/v1/config {\"name\": \"Attic\"}").unwrap();
    assert!(r.status == 200 && !r.body.contains(&key), "{}", r.body);
    let start = || {
        let saved = board.saved.lock().unwrap().clone();
        Device::new(board.clone(), saved.as_deref())
    };
    *board.restarted.lock().unwrap() += 1;
    let d = start();
    assert_eq!((d.key(), d.name().as_str()), (key.as_str(), "Attic"));
    assert!(http::handle_line(&d, "POST /api/v1/system/reset").unwrap().restart);
    let d = start();
    assert!(d.key() != key && d.config() == Default::default());
    assert!(http::handle_line(&d, "hello there").is_none() && http::handle_line(&d, "").is_none());
}
