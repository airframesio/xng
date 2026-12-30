//! Where messages go. The JSON writers are xng's own (`src/outputs/` there),
//! copied because xng's binary crate cannot be a dependency on a chip.

pub mod acarsdec_json;
pub mod dumphfdl_json;
pub mod dumpvdl2_json;
pub mod jaero_json;

use crate::config::Config;
use std::io::Write;
use std::net::{TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};
use xng_types::{Message, MessageBody, Mode};

/// JSON lines for anything that connects, such as the Airframes app's Receiver.
pub const JSON_PORT: u16 = 15550;
/// Mode S in Beast format, the usual port for it.
pub const BEAST_PORT: u16 = 30005;
const MAX_CLIENTS: usize = 4;

/// A message in the JSON of the decoder everyone's software knows for its
/// mode, else in xng's own.
pub fn compatible_json(m: &Message, station: Option<&str>) -> Option<String> {
    known_json(m, station).map(|v| v.to_string()).or_else(|| serde_json::to_string(m).ok())
}

fn known_json(m: &Message, station: Option<&str>) -> Option<serde_json::Value> {
    match m.mode {
        Mode::AcarsPoa => acarsdec_json::format_acarsdec_with_station(m, station),
        Mode::Vdl2 => dumpvdl2_json::format_dumpvdl2(m, station),
        Mode::Hfdl => dumphfdl_json::format_dumphfdl(m, station),
        Mode::AeroL => jaero_json::format_jaero(m, station),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Proto {
    Udp,
    Tcp,
}

/// Where Airframes takes each mode. Modes it has no simple port for are not
/// fed (xng sends those through its QUIC gateway).
fn airframes(m: Mode) -> Option<(&'static str, Proto)> {
    Some(match m {
        Mode::AcarsPoa => ("feed.airframes.io:5550", Proto::Udp),
        Mode::Vdl2 => ("feed.airframes.io:5552", Proto::Udp),
        Mode::Hfdl => ("feed.airframes.io:5556", Proto::Tcp),
        Mode::AeroL => ("feed.airframes.io:5571", Proto::Udp),
        _ => return None,
    })
}


/// A Mode S frame as Beast sends it.
pub fn beast(m: &Message) -> Option<Vec<u8>> {
    if m.mode != Mode::Adsb || !matches!(m.body, MessageBody::ModeS { .. }) {
        return None;
    }
    let raw = m.raw.as_ref()?;
    let kind = match raw.len() {
        7 => b'2',
        14 => b'3',
        _ => return None,
    };
    let ticks = m.signal.rx_ticks_12mhz.unwrap_or(0) & 0xFFFF_FFFF_FFFF;
    let level = m.signal.rssi_db.map_or(0x80, |db| ((db + 50.0) / 50.0 * 255.0).clamp(0.0, 255.0) as u8);
    let mut out = vec![0x1a, kind];
    let body = ticks.to_be_bytes()[2..].iter().copied().chain([level]).chain(raw.iter().copied()).collect::<Vec<_>>();
    for b in body {
        out.push(b);
        if b == 0x1a {
            out.push(b);
        }
    }
    Some(out)
}

/// A port that sends the same bytes to everyone connected.
struct Broadcast {
    listener: Option<TcpListener>,
    clients: Vec<TcpStream>,
}

impl Broadcast {
    fn new(port: u16) -> Self {
        let listener = TcpListener::bind(("0.0.0.0", port))
            .and_then(|l| l.set_nonblocking(true).map(|_| l))
            .map_err(|e| log::warn!("port {port}: {e}"))
            .ok();
        Self { listener, clients: Vec::new() }
    }

    fn accept(&mut self) {
        while let Some(Ok((s, _))) = self.listener.as_ref().map(|l| l.accept()) {
            // A client that stops reading must not hold up the rest.
            let ok = s.set_nonblocking(true).is_ok();
            if ok && self.clients.len() < MAX_CLIENTS {
                self.clients.push(s);
            }
        }
    }

    fn send(&mut self, b: &[u8]) {
        self.clients.retain_mut(|c| match c.write(b) {
            Ok(n) => n == b.len(),
            // Full: it misses this one.
            Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
        });
    }
}

pub struct Outputs {
    json: Broadcast,
    beast: Broadcast,
    udp: Option<UdpSocket>,
    tcp: Option<(TcpStream, &'static str)>,
    /// When a host that did not resolve or connect may be tried again.
    retry_at: Option<Instant>,
}

impl Default for Outputs {
    fn default() -> Self {
        Self::on_ports(JSON_PORT, BEAST_PORT)
    }
}

impl Outputs {
    pub fn on_ports(json: u16, beast: u16) -> Self {
        Self {
            json: Broadcast::new(json),
            beast: Broadcast::new(beast),
            udp: UdpSocket::bind("0.0.0.0:0").ok(),
            tcp: None,
            retry_at: None,
        }
    }

    pub fn poll(&mut self) {
        self.json.accept();
        self.beast.accept();
    }

    /// Sends a message everywhere it goes. True when Airframes got it.
    pub fn send(&mut self, m: &Message, c: &Config, clock_set: bool) -> bool {
        self.poll();
        if let Some(b) = beast(m) {
            self.beast.send(&b);
        }
        let station = (!c.station.is_empty()).then_some(c.station.as_str());
        if !self.json.clients.is_empty() || !c.udp.is_empty() {
            if let Some(mut j) = compatible_json(m, station) {
                if let Some(s) = &self.udp {
                    for t in &c.udp {
                        let _ = s.send_to(j.as_bytes(), t);
                    }
                }
                j.push('\n');
                self.json.send(j.as_bytes());
            }
        }
        // Airframes files messages by their time, so none go out until the
        // clock is right.
        if !c.feed_airframes || station.is_none() || !clock_set {
            return false;
        }
        let (Some((host, proto)), Some(v)) = (airframes(m.mode), known_json(m, station)) else {
            return false;
        };
        if self.retry_at.is_some_and(|t| Instant::now() < t) {
            return false;
        }
        let ok = match proto {
            Proto::Udp => self.udp.as_ref().is_some_and(|s| s.send_to(v.to_string().as_bytes(), host).is_ok()),
            Proto::Tcp => self.send_tcp(host, format!("{v}\n").as_bytes()),
        };
        self.retry_at = (!ok).then(|| Instant::now() + Duration::from_secs(15));
        ok
    }

    fn send_tcp(&mut self, host: &'static str, b: &[u8]) -> bool {
        if self.tcp.as_ref().is_none_or(|(_, h)| *h != host) {
            self.tcp = host
                .to_socket_addrs()
                .ok()
                .and_then(|mut a| a.next())
                .and_then(|a| TcpStream::connect_timeout(&a, Duration::from_secs(5)).ok())
                .and_then(|s| s.set_write_timeout(Some(Duration::from_secs(5))).ok().map(|_| (s, host)));
        }
        let ok = self.tcp.as_mut().is_some_and(|(s, _)| s.write_all(b).is_ok());
        if !ok {
            self.tcp = None;
        }
        ok
    }
}
