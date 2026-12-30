//! The device on a computer, for working on the app without the hardware:
//!
//! `xng-mini-sdr-sim [--port 8080] [--mode acars] [RECORDING.cs16 RATE CHANNEL_HZ]`
//!
//! Plays the recording over and over in the mode it belongs to, and noise in
//! any other.

use std::sync::Arc;
use std::time::{Duration, Instant};
use xng_mini_sdr::device::{Device, Platform, Radio, Tuning};
use xng_mini_sdr::{http, outputs::Outputs, testkit};

struct Recording {
    iq: Vec<xng_mini_sdr::modes::Iq>,
    rate: f64,
    hz: u64,
}

struct Sim(Option<Arc<Recording>>);

struct SimRadio {
    rec: Option<Arc<Recording>>,
    data: Vec<u8>,
    pos: usize,
    rate: f64,
    sent: u64,
    since: Instant,
}

impl Radio for SimRadio {
    fn model(&self) -> String {
        "Simulated RTL-SDR".into()
    }
    fn tune(&mut self, t: &Tuning) -> Result<(), String> {
        let off = |r: &Recording| r.hz as f64 - t.center_hz as f64;
        self.data = match self.rec.as_deref().filter(|r| off(r).abs() < t.rate as f64 * 0.45) {
            Some(r) => testkit::as_dongle(&r.iq, r.rate, t.rate as f64, off(r), 60.0, 2.0),
            None => testkit::as_dongle(&vec![Default::default(); 10_000], 1e4, t.rate as f64, 0.0, 0.0, 2.0),
        };
        (self.pos, self.rate, self.sent, self.since) = (0, t.rate as f64, 0, Instant::now());
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        for b in buf.iter_mut() {
            *b = self.data[self.pos];
            self.pos = (self.pos + 1) % self.data.len();
        }
        self.sent += buf.len() as u64 / 2;
        let due = Duration::from_secs_f64(self.sent as f64 / self.rate);
        if let Some(early) = due.checked_sub(self.since.elapsed()) {
            std::thread::sleep(early);
        }
        Ok(buf.len())
    }
}

impl Platform for Sim {
    fn board(&self) -> String {
        "Simulator".into()
    }
    fn firmware(&self) -> String {
        env!("CARGO_PKG_VERSION").into()
    }
    fn device_id(&self) -> String {
        "02000000c0de".into()
    }
    fn open_radio(&self) -> Result<Box<dyn Radio>, String> {
        Ok(Box::new(SimRadio { rec: self.0.clone(), data: vec![127, 128], pos: 0, rate: 1e6, sent: 0, since: Instant::now() }))
    }
    fn save(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn random(&self, out: &mut [u8]) {
        std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, out)).expect("random numbers");
    }
    fn restart(&self) {
        println!("restart asked for");
    }
}

fn main() {
    let mut args = std::env::args().skip(1).peekable();
    let (mut port, mut mode) = (8080u16, "acars".to_string());
    while let Some(a) = args.next_if(|a| a.starts_with("--")) {
        let v = args.next().expect("a value");
        match a.as_str() {
            "--port" => port = v.parse().expect("a port"),
            "--mode" => mode = v,
            _ => panic!("unknown option {a}"),
        }
    }
    let rec = args.next().map(|file| {
        let rate: f64 = args.next().expect("sample rate").parse().expect("sample rate");
        let hz = args.next().expect("channel, Hz").parse().expect("channel, Hz");
        let mut iq = testkit::read(&file).expect("recording");
        // The first minute: enough to loop, and the upsampled copy stays small.
        iq.truncate(rate as usize * 60);
        Arc::new(Recording { iq, rate, hz })
    });
    let channels: Vec<u64> = rec.iter().map(|r| r.hz).collect();
    let d = Device::new(Arc::new(Sim(rec)), Some("{\"key\":\"ABCD-EFGH-JKMN\"}"));
    d.change(&serde_json::json!({ "jobs": [{ "mode": mode, "channels": channels }] })).expect("mode");
    d.start(Outputs::default()).expect("threads");
    let l = std::net::TcpListener::bind(("0.0.0.0", port)).expect("port");
    println!("http://127.0.0.1:{port}/api/v1/status, device password {}", d.key());
    http::serve(d, l);
}
