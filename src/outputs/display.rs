//! Display output: rotate live figures over a screen near the receiver
//! (`--display`), such as a Divoom Timebox-Evo or Pixoo 64. What to show and how it is
//! drawn is in the `xng-display` crate, shared with the other Airframes
//! apps; this file turns the message stream into cards and carries the
//! bytes to the screen.

#[cfg(target_os = "macos")]
mod mac;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use xng_display::{pixoo, Card, Icon, Link, Model, Rgb, TimedFrame};
use xng_types::{Message, MessageBody};

/// A target counts as heard for this long after its last message.
const HEARD: Duration = Duration::from_secs(60);
/// Vessels at anchor report every three minutes.
const VESSEL_HEARD: Duration = Duration::from_secs(600);
/// Longest wait for a screen to take a message or a connection.
const IO_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest wait for a display on the network. A Pixoo 64 takes 0.1 s.
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
/// Pause after each message: a Timebox-Evo disconnects when it gets more
/// than about 30 a second.
const PACE: Duration = Duration::from_millis(40);
/// An unchanged card is sent again after this long, in case the connection
/// died without a sign.
const RESEND: Duration = Duration::from_secs(60);

/// A display that is back within this time was not switched off: no logo.
const INTERRUPTION: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });

/// A display that could not be shown a card is tried again this soon, however
/// long a card stays. The screen's own thread spaces out the connections.
const RETRY: Duration = Duration::from_secs(5);

/// A display that answers late is gone when a picture had no answer this long.
const LOST: Duration = Duration::from_secs(10);

/// Longest wait for a display's answer. A Timebox-Evo takes 30 ms.
const ANSWER: Duration = Duration::from_secs(2);

/// Call first in `main`: on macOS, xng starts itself again to talk to a
/// Bluetooth display. Returns when this is not such a start.
pub fn relay_if_asked() {
    #[cfg(target_os = "macos")]
    mac::relay_if_asked();
}

/// One figure a display can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// Messages in the last minute.
    Messages,
    /// Aircraft heard in the last minute.
    Aircraft,
    /// The closest aircraft (needs the receiver's position).
    Nearest,
    /// Vessels heard in the last ten minutes.
    Vessels,
    /// Drones heard in the last minute.
    Drones,
    /// The flight of the latest ACARS message.
    Latest,
}

impl View {
    const ALL: [(&'static str, View); 6] = [
        ("messages", View::Messages),
        ("aircraft", View::Aircraft),
        ("nearest", View::Nearest),
        ("vessels", View::Vessels),
        ("drones", View::Drones),
        ("latest", View::Latest),
    ];
}

/// Where a display's bytes go.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Path {
    /// Bluetooth Classic, straight from this computer (Linux, macOS).
    Bluetooth { address: [u8; 6], channel: u8 },
    /// A serial port the system made for the paired display.
    Port(String),
    /// `host:port` of something that passes bytes on to the display.
    Tcp(String),
    /// Host or `host:port` of a display on the network that speaks HTTP.
    Http(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Screen {
    Model(&'static Model, Path),
    /// A picture of the screen on stderr, to see it without one.
    Terminal { width: u16, height: u16 },
}

/// A display and what to show on it, from `key=value,...`:
///
/// - `driver`: a model from `xng display models`, or `terminal`
/// - `address` (and `channel`), `port` or `tcp`: how to reach it; for one on
///   the network, `address` is its IP address or name
/// - `brightness`: 0 to 100
/// - `show`: figures to rotate, joined by `+` (all by default)
/// - `seconds`: how long each stays (8)
/// - `logo`: seconds the Airframes logo stays when it comes online (5), 0 for
///   none
/// - `size`: `WxH`, for `terminal` (16x16)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayTarget {
    screen: Screen,
    brightness: Option<u8>,
    show: Vec<View>,
    dwell: Duration,
    logo: Duration,
}

fn parse_address(s: &str) -> Option<[u8; 6]> {
    let mut out = [0; 6];
    let mut parts = s.split([':', '-']);
    for b in &mut out {
        let p = parts.next().filter(|p| p.len() == 2 && p.bytes().all(|c| c.is_ascii_hexdigit()))?;
        *b = u8::from_str_radix(p, 16).ok()?;
    }
    parts.next().is_none().then_some(out)
}

impl FromStr for DisplayTarget {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let mut keys: HashMap<&str, &str> = HashMap::new();
        for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (k, v) = part.split_once('=').ok_or_else(|| format!("display {s:?}: {part:?} is not key=value"))?;
            if keys.insert(k.trim(), v.trim()).is_some() {
                return Err(format!("display {s:?}: {} is given twice", k.trim()));
            }
        }
        let driver = keys.remove("driver").ok_or_else(|| format!("display {s:?}: driver=... is missing (see `xng display models`)"))?;
        let screen = if driver.eq_ignore_ascii_case("terminal") {
            let size = keys.remove("size").unwrap_or("16x16");
            let (width, height) = size
                .split_once('x')
                .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                .filter(|(w, h): &(u16, u16)| (5..=400).contains(w) && (5..=400).contains(h))
                .ok_or_else(|| format!("display size {size:?}: WIDTHxHEIGHT, 5 to 400 each"))?;
            Screen::Terminal { width, height }
        } else {
            let model = xng_display::model(driver)
                .ok_or_else(|| format!("unknown display {driver:?} (see `xng display models`)"))?;
            let paths = [keys.remove("address"), keys.remove("port"), keys.remove("tcp")];
            let channel = keys.remove("channel");
            let path = match paths {
                [Some(a), None, None] if model.link == Link::Network => {
                    let host = a.rsplit_once(':').map_or(Some(a), |(h, p)| p.parse::<u16>().ok().map(|_| h));
                    if !host.is_some_and(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c))) {
                        return Err(format!("display address {a:?}: an IP address or name, like 192.168.1.50"));
                    }
                    Path::Http(a.to_owned())
                }
                _ if model.link == Link::Network => return Err(format!("display {s:?}: give its address=, like 192.168.1.50")),
                [Some(a), None, None] => {
                    let default = match model.link {
                        Link::BluetoothSerial { channel } => channel,
                        _ => 1,
                    };
                    Path::Bluetooth {
                        address: parse_address(a).ok_or_else(|| format!("display address {a:?}: like 11:22:33:44:55:66"))?,
                        channel: match channel {
                            None => default,
                            Some(c) => c
                                .parse()
                                .ok()
                                .filter(|c| (1..=30).contains(c))
                                .ok_or_else(|| format!("display channel {c:?}: 1 to 30"))?,
                        },
                    }
                }
                [None, Some(p), None] => Path::Port(p.to_owned()),
                [None, None, Some(t)] if t.rsplit_once(':').is_some_and(|(h, p)| !h.is_empty() && p.parse::<u16>().is_ok()) => {
                    Path::Tcp(t.to_owned())
                }
                [None, None, Some(t)] => return Err(format!("display tcp {t:?}: host:port")),
                _ => return Err(format!("display {s:?}: give one of address=, port= or tcp=")),
            };
            if channel.is_some() && !matches!(path, Path::Bluetooth { .. }) {
                return Err(format!("display {s:?}: channel= goes with address="));
            }
            Screen::Model(model, path)
        };
        let brightness = match keys.remove("brightness") {
            None => None,
            Some(b) => {
                Some(b.parse().ok().filter(|b| *b <= 100).ok_or_else(|| format!("display brightness {b:?}: 0 to 100"))?)
            }
        };
        let show = match keys.remove("show") {
            None => View::ALL.iter().map(|(_, v)| *v).collect(),
            Some(list) => list
                .split('+')
                .map(|name| {
                    View::ALL.iter().find(|(n, _)| n.eq_ignore_ascii_case(name.trim())).map(|(_, v)| *v).ok_or_else(|| {
                        let names: Vec<_> = View::ALL.iter().map(|(n, _)| *n).collect();
                        format!("display show {name:?}: one of {}", names.join(", "))
                    })
                })
                .collect::<Result<_, _>>()?,
        };
        let seconds = keys.remove("seconds").unwrap_or("8");
        let dwell = seconds
            .parse()
            .ok()
            .filter(|s| (1..=3600).contains(s))
            .map(Duration::from_secs)
            .ok_or_else(|| format!("display seconds {seconds:?}: 1 to 3600"))?;
        let logo = keys.remove("logo").unwrap_or("5");
        let logo = logo
            .parse()
            .ok()
            .filter(|s| *s <= 60)
            .map(Duration::from_secs)
            .ok_or_else(|| format!("display logo {logo:?}: seconds, 0 (none) to 60"))?;
        if let Some(k) = keys.keys().min() {
            return Err(format!("display {s:?}: {k:?} is not a setting of {driver}"));
        }
        Ok(Self { screen, brightness, show, dwell, logo })
    }
}

/// Parse a list of targets, as given on the command line or in a station
/// file.
pub fn targets(specs: &[String]) -> anyhow::Result<Vec<DisplayTarget>> {
    specs.iter().map(|s| s.parse().map_err(|e: String| anyhow::anyhow!(e))).collect()
}

impl DisplayTarget {
    fn size(&self) -> (u16, u16) {
        match &self.screen {
            Screen::Model(m, _) => (m.width, m.height),
            Screen::Terminal { width, height } => (*width, *height),
        }
    }

    fn frames(&self, card: &Card) -> Vec<TimedFrame> {
        let (w, h) = self.size();
        xng_display::frames(card, w, h)
    }

    fn name(&self) -> String {
        match &self.screen {
            Screen::Terminal { .. } => "terminal".into(),
            Screen::Model(m, Path::Bluetooth { address: a, .. }) => {
                format!("{} {:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", m.name, a[0], a[1], a[2], a[3], a[4], a[5])
            }
            Screen::Model(m, Path::Http(a)) => format!("{} {a}", m.name),
            Screen::Model(m, Path::Port(p) | Path::Tcp(p)) => format!("{} on {p}", m.name),
        }
    }

    /// Put one card up and leave it there.
    pub fn show_once(&self, card: &Card) -> anyhow::Result<()> {
        let mut screen = OpenScreen::open(self)?;
        screen.show(&self.frames(card))?;
        anyhow::ensure!(screen.heard || matches!(screen.link, Conn::Terminal), "{}", NO_ANSWER);
        // Closing at once can cut off what is still on its way.
        if !matches!(screen.link, Conn::Terminal) {
            std::thread::sleep(Duration::from_millis(500));
        }
        Ok(())
    }
}

/// An aircraft as last heard.
#[derive(Default)]
struct Aircraft {
    callsign: Option<String>,
    position: Option<(f64, f64, Instant)>,
    altitude_ft: Option<i32>,
}

/// What the message stream adds up to.
struct Figures {
    receiver: Option<(f64, f64)>,
    start: Instant,
    /// Messages per second of the last minute: (second since start, count).
    rate: [(u64, u32); 60],
    aircraft: HashMap<String, (Instant, Aircraft)>,
    vessels: HashMap<u32, Instant>,
    drones: HashMap<String, Instant>,
    latest: Option<(Instant, String, String)>,
    /// Emergencies by aircraft or drone.
    alerts: HashMap<String, (Instant, Card)>,
}

/// Up to four characters.
fn short(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{}K", n / 1000),
        _ => format!("{}M", (n / 1_000_000).min(999)),
    }
}

fn distance_nm(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la, lb) = (a.0.to_radians(), b.0.to_radians());
    let (dlat, dlon) = (lb - la, (b.1 - a.1).to_radians());
    let h = (dlat / 2.0).sin().powi(2) + la.cos() * lb.cos() * (dlon / 2.0).sin().powi(2);
    2.0 * 3440.065 * h.sqrt().min(1.0).asin()
}

impl Figures {
    fn new(receiver: Option<(f64, f64)>, now: Instant) -> Self {
        Self {
            receiver,
            start: now,
            rate: [(0, 0); 60],
            aircraft: HashMap::new(),
            vessels: HashMap::new(),
            drones: HashMap::new(),
            latest: None,
            alerts: HashMap::new(),
        }
    }

    /// Count a message. True when it reports an emergency not known yet.
    fn add(&mut self, msg: &Message, now: Instant) -> bool {
        if !msg.decode.crc_ok {
            return false;
        }
        let second = now.duration_since(self.start).as_secs();
        let slot = &mut self.rate[(second % 60) as usize];
        if slot.0 != second {
            *slot = (second, 0);
        }
        slot.1 += 1;

        let mut alert = None;
        if let Some(fix) = super::aircraft::aircraft_fix(msg) {
            let squawk = match &msg.body {
                MessageBody::ModeS { squawk, .. } => squawk.as_deref(),
                _ => None,
            };
            let (heard, a) = self.aircraft.entry(fix.icao.clone()).or_insert_with(|| (now, Aircraft::default()));
            *heard = now;
            if let Some(c) = fix.callsign.map(|c| c.trim().to_owned()).filter(|c| !c.is_empty()) {
                a.callsign = Some(c);
            }
            if let (Some(lat), Some(lon)) = (fix.lat, fix.lon) {
                a.position = Some((lat, lon, now));
            }
            a.altitude_ft = fix.altitude_ft.or(a.altitude_ft);
            let who = a.callsign.clone().unwrap_or_else(|| fix.icao.clone());
            let meaning = match squawk {
                Some("7500") => Some("Hijack"),
                Some("7600") => Some("Radio failure"),
                Some("7700") => Some("Emergency"),
                _ => None,
            };
            if let (Some(title), Some(code)) = (meaning, squawk) {
                alert = Some((fix.icao, code.to_owned(), title, who));
            }
        }
        match &msg.body {
            // Ships only: not base stations, buoys, aircraft or beacons.
            MessageBody::Ais { mmsi: Some(m), .. } if (200_000_000..800_000_000).contains(m) => {
                self.vessels.insert(*m, now);
            }
            MessageBody::Drone { protocol, details, .. } => {
                if let Some(id) = details.get(xng_types::drone::ID).and_then(|v| v.as_str()) {
                    let key = format!("{protocol}:{id}");
                    self.drones.insert(key.clone(), now);
                    if details.get(xng_types::drone::EMERGENCY).and_then(|v| v.as_bool()) == Some(true) {
                        alert = Some((key, "UAS".into(), "Drone emergency", id.to_owned()));
                    }
                }
            }
            MessageBody::Acars(a) => {
                let who = [&a.flight, &a.tail].into_iter().flatten().map(|s| s.trim()).find(|s| !s.is_empty());
                if let Some(who) = who {
                    self.latest = Some((now, who.to_owned(), format!("{} label {}", msg.mode, a.label)));
                }
            }
            _ => {}
        }
        let Some((key, value, title, detail)) = alert else { return false };
        let card = Card { icon: Icon::Alert, value, title: title.into(), detail, color: Rgb::RED };
        !self.alerts.insert(key, (now, card)).is_some_and(|(t, _)| now.duration_since(t) < HEARD)
    }

    fn forget(&mut self, now: Instant) {
        let fresh = |t: &Instant, limit| now.duration_since(*t) < limit;
        self.aircraft.retain(|_, (t, _)| fresh(t, HEARD));
        self.vessels.retain(|_, t| fresh(t, VESSEL_HEARD));
        self.drones.retain(|_, t| fresh(t, HEARD));
        self.alerts.retain(|_, (t, _)| fresh(t, HEARD));
        self.latest.take_if(|(t, ..)| !fresh(t, VESSEL_HEARD));
    }

    /// The emergency heard last.
    fn alert(&self) -> Option<Card> {
        self.alerts.values().max_by_key(|(t, _)| *t).map(|(_, c)| c.clone())
    }

    /// The card for a view; `None` when there is nothing to say.
    fn card(&self, view: View, now: Instant) -> Option<Card> {
        let count = |icon, n: usize, title: &str, detail: &str, color| {
            (n > 0).then(|| Card { icon, value: short(n as u64), title: title.into(), detail: detail.into(), color })
        };
        match view {
            View::Messages => {
                let second = now.duration_since(self.start).as_secs();
                let n = self.rate.iter().filter(|(s, _)| s + 60 > second).map(|(_, n)| *n as u64).sum();
                Some(Card {
                    icon: Icon::Signal,
                    value: short(n),
                    title: "Messages".into(),
                    detail: "last minute".into(),
                    color: Rgb::GREEN,
                })
            }
            View::Aircraft => count(Icon::Aircraft, self.aircraft.len(), "Aircraft", "last minute", Rgb::BLUE),
            View::Vessels => count(Icon::Vessel, self.vessels.len(), "Vessels", "last 10 minutes", Rgb(0, 200, 200)),
            View::Drones => count(Icon::Drone, self.drones.len(), "Drones", "last minute", Rgb::VIOLET),
            View::Latest => {
                let (_, who, detail) = self.latest.as_ref()?;
                Some(Card {
                    icon: Icon::Message,
                    value: who.clone(),
                    title: "Latest".into(),
                    detail: detail.clone(),
                    color: Rgb::AMBER,
                })
            }
            View::Nearest => {
                let receiver = self.receiver?;
                let (nm, icao, a) = self
                    .aircraft
                    .iter()
                    .filter_map(|(icao, (_, a))| {
                        let (lat, lon, t) = a.position?;
                        (now.duration_since(t) < HEARD).then(|| (distance_nm(receiver, (lat, lon)), icao, a))
                    })
                    .min_by(|x, y| x.0.total_cmp(&y.0))?;
                let altitude = a.altitude_ft.map(|ft| format!(" {ft} ft")).unwrap_or_default();
                Some(Card {
                    icon: Icon::Aircraft,
                    value: a.callsign.clone().unwrap_or_else(|| icao.clone()),
                    title: "Nearest".into(),
                    detail: format!("{nm:.0} NM{altitude}"),
                    color: Rgb::AMBER,
                })
            }
        }
    }
}

/// Takes turns between the views that have something to show, with an
/// active emergency as every other card.
#[derive(Clone)]
struct Rotation {
    show: Vec<View>,
    next: usize,
    alert_last: bool,
}

impl Rotation {
    fn card(&mut self, figures: &Figures, now: Instant) -> Card {
        let alert = figures.alert();
        if let (Some(card), false) = (alert, self.alert_last) {
            self.alert_last = true;
            return card;
        }
        self.alert_last = false;
        for _ in 0..self.show.len() {
            let view = self.show[self.next % self.show.len()];
            self.next += 1;
            if let Some(card) = figures.card(view, now) {
                return card;
            }
        }
        // None of the chosen figures has anything yet.
        figures.card(View::Messages, now).unwrap_or_default()
    }
}

/// Show live figures until the bus closes, then hand the screen back.
pub async fn run(
    mut rx: broadcast::Receiver<Arc<Message>>,
    target: DisplayTarget,
    receiver: Option<(f64, f64)>,
) -> std::io::Result<()> {
    let screen = target.clone();
    play(&mut rx, target, receiver, move |queue, given_up, up| drive(&screen, queue, given_up, up)).await
}

/// Decide what `screen` shows and for how long. It runs on its own thread and
/// reports after each card whether that card is up.
async fn play(
    rx: &mut broadcast::Receiver<Arc<Message>>,
    target: DisplayTarget,
    receiver: Option<(f64, f64)>,
    screen: impl FnOnce(mpsc::Receiver<Vec<TimedFrame>>, &AtomicBool, &dyn Fn(bool)) + Send + 'static,
) -> std::io::Result<()> {
    let mut figures = Figures::new(receiver, Instant::now());
    let mut rotation = Rotation { show: target.show.clone(), next: 0, alert_last: false };
    // The screen gets its own thread: Bluetooth can take seconds, and must
    // not hold up decoding. It has one card at a time, and says when that
    // card is up (or could not be shown), so that a card's time starts then.
    let (cards, queue) = mpsc::channel::<Vec<TimedFrame>>();
    let (shown_tx, mut shown) = tokio::sync::mpsc::unbounded_channel::<bool>();
    let given_up = Arc::new(AtomicBool::new(false));
    let stop = given_up.clone();
    std::thread::Builder::new().name("display".into()).spawn(move || {
        screen(queue, &stop, &|ok| {
            let _ = shown_tx.send(ok);
        });
    })?;
    // The card the screen has now: the rotation before it, and its time.
    let mut busy: Option<(Rotation, Duration)> = None;
    // An emergency that began while the screen was busy.
    let mut urgent = false;
    let mut change = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                Ok(msg) => {
                    if figures.add(&msg, Instant::now()) {
                        rotation.alert_last = false;
                        change = tokio::time::Instant::now();
                        urgent = busy.is_some();
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => tracing::warn!("display output lagged, dropped {n} messages"),
                Err(broadcast::error::RecvError::Closed) => break,
            },
            up = shown.recv() => {
                let (Some(up), Some((before, mut time))) = (up, busy.take()) else { break };
                if !up {
                    // Nobody saw that card: the same turn again.
                    rotation = before;
                    time = time.min(RETRY);
                }
                change = tokio::time::Instant::now() + time;
                if std::mem::take(&mut urgent) {
                    rotation.alert_last = false;
                    change = tokio::time::Instant::now();
                }
            }
            _ = tokio::time::sleep_until(change), if busy.is_none() => {
                let now = Instant::now();
                figures.forget(now);
                let before = rotation.clone();
                let frames = target.frames(&rotation.card(&figures, now));
                // Let a scrolling text finish.
                let scroll = if frames.len() > 1 { frames.iter().map(|f| f.ms as u64).sum() } else { 0 };
                busy = Some((before, target.dwell.max(Duration::from_millis(scroll + 500))));
                if cards.send(frames).is_err() {
                    break;
                }
            }
        }
    }
    drop(cards);
    // The clock comes back unless the screen is stuck; then stopping matters
    // more than the clock.
    if tokio::time::timeout(Duration::from_secs(5), async { while shown.recv().await.is_some() {} }).await.is_err() {
        given_up.store(true, Ordering::Relaxed);
    }
    Ok(())
}

/// The picture for a screen without motion: of a scrolling text, the moment it
/// reaches the left edge.
fn start(frames: &[TimedFrame]) -> &TimedFrame {
    let height = xng_display::Canvas::size(&frames[0].frame).1;
    let at_edge = |f: &&TimedFrame| (0..height).any(|y| f.frame.get(0, y) == Rgb::WHITE);
    frames.iter().find(at_edge).unwrap_or(&frames[0])
}

/// Keep the screen connected and show what comes in, telling `up` after each
/// card whether it is on the screen. Once `given_up`, a connection that only
/// now comes about is closed unused: the display may have a new owner.
fn drive(target: &DisplayTarget, queue: mpsc::Receiver<Vec<TimedFrame>>, given_up: &AtomicBool, up: &dyn Fn(bool)) {
    let name = target.name();
    let mut screen: Option<OpenScreen> = None;
    // A display on the network that stopped answering, maybe with our picture.
    let mut left: Option<OpenScreen> = None;
    let mut shown: Vec<TimedFrame> = Vec::new();
    let mut sent = Instant::now();
    let mut retry = (Instant::now(), Duration::from_secs(5));
    // Whether this connection has shown anything, and when one that had was
    // lost. After a short interruption there is no logo.
    let mut worked = false;
    let mut lost: Option<Instant> = None;
    while let Ok(mut frames) = queue.recv() {
        if screen.is_none() {
            if Instant::now() < retry.0 {
                up(false);
                continue;
            }
            match OpenScreen::open_unless(given_up, target) {
                _ if given_up.load(Ordering::Relaxed) => return,
                Ok(s) => {
                    tracing::info!("display: showing on {name}");
                    screen = Some(s);
                    left = None;
                    retry.1 = Duration::from_secs(5);
                    shown.clear();
                    if !target.logo.is_zero() && lost.is_none_or(|at| at.elapsed() > INTERRUPTION) {
                        let (w, h) = target.size();
                        // A failure comes up again with the card.
                        if let Some(Ok(silent)) = screen.as_mut().map(|s| s.show(&xng_display::logo(w, h)).map(|()| s.silent)) {
                            worked = true;
                            if silent {
                                tracing::warn!("display {name}: {NO_ANSWER}");
                            }
                            match queue.recv_timeout(target.logo) {
                                Ok(newer) => frames = newer,
                                Err(mpsc::RecvTimeoutError::Timeout) => {}
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("display {name}: {e:#}; trying again in {}s", retry.1.as_secs());
                    retry = (Instant::now() + retry.1, (retry.1 * 2).min(Duration::from_secs(300)));
                    up(false);
                    continue;
                }
            }
        }
        if let Some(s) = screen.as_mut() {
            // An unchanged card is not sent again at once, but a screen that
            // went away must still be noticed.
            let same = shown == frames && sent.elapsed() < RESEND;
            let silent = s.silent;
            match if same { s.check() } else { s.show(&frames) } {
                Ok(()) if same => {}
                Ok(()) => {
                    worked = true;
                    shown = frames;
                    sent = Instant::now();
                    if s.silent && !silent {
                        tracing::warn!("display {name}: {NO_ANSWER}");
                    }
                }
                Err(e) => {
                    tracing::warn!("display {name}: {e:#}; reconnecting");
                    left = screen.take().filter(|s| matches!(s.link, Conn::Http(_)));
                    retry.0 = Instant::now();
                    if std::mem::take(&mut worked) {
                        lost = Some(retry.0);
                    }
                }
            }
            up(screen.is_some());
        }
    }
    if let Some(mut s) = screen.or(left) {
        let _ = s.release();
    }
}

enum Conn {
    Terminal,
    Tcp(TcpStream),
    Http(Http),
    #[cfg(unix)]
    Fd(unix::Fd),
}

const NO_ANSWER: &str = if cfg!(target_os = "macos") {
    "the display took the picture but does not answer, so it may not show it; on a Mac use address= rather than port="
} else {
    "the display took the picture but does not answer, so it may not show it"
};

struct OpenScreen {
    model: Option<&'static Model>,
    link: Conn,
    /// It has answered since the last look.
    answer: bool,
    /// It has answered a picture on this connection.
    heard: bool,
    /// It did not answer the first picture in time: no use waiting for the
    /// next answer.
    silent: bool,
    /// When the oldest picture without an answer was sent.
    unanswered: Option<Instant>,
}

impl OpenScreen {
    fn open(target: &DisplayTarget) -> anyhow::Result<Self> {
        Self::open_unless(&AtomicBool::new(false), target)
    }

    /// Sends nothing when `given_up` by the time it is connected.
    fn open_unless(given_up: &AtomicBool, target: &DisplayTarget) -> anyhow::Result<Self> {
        let (model, link) = match &target.screen {
            Screen::Terminal { .. } => (None, Conn::Terminal),
            Screen::Model(m, path) => (Some(*m), connect(path)?),
        };
        anyhow::ensure!(!given_up.load(Ordering::Relaxed), "no longer needed");
        let mut open = Self { model, link, answer: false, heard: false, silent: false, unanswered: None };
        if let (Some(m), Some(b)) = (model, target.brightness) {
            open.send(&m.protocol.brightness(b))?;
            // So that this answer is not taken for the first picture's.
            let _ = open.wait_for_answer();
        }
        Ok(open)
    }

    fn show(&mut self, frames: &[TimedFrame]) -> anyhow::Result<()> {
        let Some(model) = self.model else {
            let still = &start(frames).frame;
            std::io::stderr().write_all(terminal_picture(still).as_bytes())?;
            return Ok(());
        };
        self.check()?;
        // A late answer counts, one from before the first picture does not.
        if self.answer && self.unanswered.take().is_some() {
            self.heard = true;
        }
        if self.heard && self.unanswered.is_some_and(|sent| sent.elapsed() > LOST) {
            anyhow::bail!("no answer any more");
        }
        self.answer = false;
        for m in model.protocol.show(frames)? {
            self.send(&m)?;
        }
        self.unanswered.get_or_insert_with(Instant::now);
        // A link can take every byte and pass on none. The display answers
        // each picture it gets.
        if !self.silent {
            self.wait_for_answer()?;
        }
        if self.answer {
            self.heard = true;
            self.unanswered = None;
        } else if self.heard && !self.silent {
            anyhow::bail!("no answer any more");
        } else {
            self.silent = true;
        }
        Ok(())
    }

    fn wait_for_answer(&mut self) -> anyhow::Result<()> {
        let sent = Instant::now();
        while !self.answer && sent.elapsed() < ANSWER {
            std::thread::sleep(Duration::from_millis(10));
            self.check()?;
        }
        Ok(())
    }

    /// Hand the screen back to its own content.
    fn release(&mut self) -> anyhow::Result<()> {
        if let Some(m) = self.model {
            let own = match &self.link {
                Conn::Http(h) => pixoo::channel(h.channel),
                _ => m.protocol.release(),
            };
            self.send(&own)?;
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    /// Send one message.
    fn send(&mut self, message: &[u8]) -> anyhow::Result<()> {
        match &mut self.link {
            Conn::Terminal => return Ok(()),
            Conn::Tcp(s) => s.write_all(message)?,
            Conn::Http(h) => {
                h.post(message)?;
                self.answer = true;
                return Ok(());
            }
            #[cfg(unix)]
            Conn::Fd(f) => f.write_all(message)?,
        }
        self.check()?;
        std::thread::sleep(PACE);
        Ok(())
    }

    /// Fails when the connection is gone. Notes that the display answered, and
    /// drops what it said: one that is never read from stops listening when
    /// its buffer is full.
    fn check(&mut self) -> anyhow::Result<()> {
        let closed = || std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        let mut buf = [0u8; 512];
        match &mut self.link {
            // Over HTTP, each message brings its own answer.
            Conn::Terminal | Conn::Http(_) => return Ok(()),
            Conn::Tcp(s) => {
                s.set_nonblocking(true)?;
                let end = loop {
                    match s.read(&mut buf) {
                        Ok(0) => break Err(closed()),
                        Ok(_) => self.answer = true,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break Ok(()),
                        Err(e) => break Err(e),
                    }
                };
                s.set_nonblocking(false)?;
                end?;
            }
            #[cfg(unix)]
            Conn::Fd(f) => self.answer |= f.discard_input(&mut buf)?,
        }
        Ok(())
    }
}

/// A display that takes JSON over HTTP (see [`pixoo`]).
struct Http {
    agent: ureq::Agent,
    url: String,
    /// What it showed before; it goes back to that.
    channel: u8,
}

impl Http {
    fn open(host: &str) -> anyhow::Result<Self> {
        // A new connection each time: the display closes idle ones.
        let agent = ureq::AgentBuilder::new().timeout_connect(HTTP_TIMEOUT).timeout(HTTP_TIMEOUT).max_idle_connections(0).build();
        let mut http = Self { agent, url: format!("http://{host}/post"), channel: 0 };
        let answer = http.post(pixoo::GET_CHANNEL.as_bytes())?;
        // It keeps giving this channel while a picture covers it.
        http.channel = answer["SelectIndex"].as_u64().filter(|c| *c <= 4).unwrap_or(0) as u8;
        Ok(http)
    }

    fn post(&self, message: &[u8]) -> anyhow::Result<serde_json::Value> {
        let answer = self.agent.post(&self.url).set("Content-Type", "application/json").send_bytes(message)?.into_string()?;
        let answer: serde_json::Value =
            serde_json::from_str(&answer).map_err(|_| anyhow::anyhow!("this is not a Divoom display"))?;
        anyhow::ensure!(answer["error_code"] == 0, "the display refused: {}", answer["error_code"]);
        Ok(answer)
    }
}

fn connect(path: &Path) -> anyhow::Result<Conn> {
    match path {
        Path::Tcp(addr) => {
            let mut last = anyhow::anyhow!("{addr}: no address found");
            for a in addr.to_socket_addrs()? {
                match TcpStream::connect_timeout(&a, IO_TIMEOUT) {
                    Ok(s) => {
                        s.set_nodelay(true)?;
                        s.set_write_timeout(Some(IO_TIMEOUT))?;
                        return Ok(Conn::Tcp(s));
                    }
                    Err(e) => last = e.into(),
                }
            }
            Err(last)
        }
        Path::Http(host) => Ok(Conn::Http(Http::open(host)?)),
        #[cfg(unix)]
        Path::Port(p) => Ok(Conn::Fd(unix::Fd::open_port(p)?)),
        #[cfg(target_os = "linux")]
        Path::Bluetooth { address, channel } => Ok(Conn::Fd(unix::Fd::connect_rfcomm(*address, *channel)?)),
        #[cfg(target_os = "macos")]
        Path::Bluetooth { address, channel } => Ok(Conn::Fd(mac::connect(*address, *channel)?)),
        #[allow(unreachable_patterns)]
        _ => anyhow::bail!(
            "address= works on Linux and macOS, port= not on Windows; elsewhere use tcp=host:port"
        ),
    }
}

/// Two rows of pixels per line of text, in colour.
fn terminal_picture(frame: &xng_display::Frame) -> String {
    use std::fmt::Write as _;
    let (w, h) = xng_display::Canvas::size(frame);
    let mut out = String::new();
    for y in (0..h).step_by(2) {
        for x in 0..w {
            let (a, b) = (frame.get(x, y), frame.get(x, y + 1));
            let _ = write!(out, "\x1b[38;2;{};{};{}m\x1b[48;2;{};{};{}m▀", a.0, a.1, a.2, b.0, b.1, b.2);
        }
        out.push_str("\x1b[0m\n");
    }
    out
}

#[cfg(unix)]
mod unix {
    use super::IO_TIMEOUT;
    use std::fs::File;
    use std::io::{Error, ErrorKind, Read, Result, Write};
    use std::os::fd::AsRawFd;
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

    /// The first byte a relay sends, once it is connected. Anything else is
    /// the reason why it is not.
    pub const READY: u8 = 6;

    /// Longest wait for a relay to connect. The system gives up on a display
    /// much sooner, but may first ask the user for permission.
    const RELAY_TIMEOUT: Duration = Duration::from_secs(120);

    /// A non-blocking serial port or socket, and the relay behind it.
    pub struct Fd(File, #[allow(dead_code)] Option<Relay>);

    /// A process that passes bytes on. It ends when its input does.
    struct Relay(Child);

    impl Drop for Relay {
        fn drop(&mut self) {
            for _ in 0..200 {
                if !matches!(self.0.try_wait(), Ok(None)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Fd {
        /// Start `relay` with a socket as its input and output, and wait
        /// until it is connected.
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        pub fn through(mut relay: Command) -> anyhow::Result<Self> {
            let (ours, theirs) = UnixStream::pair()?;
            ours.set_nonblocking(true)?;
            relay.stdin(OwnedFd::from(theirs.try_clone()?)).stdout(OwnedFd::from(theirs));
            // Ctrl-C is for xng, which then still says goodbye to the display.
            let child = relay.process_group(0).spawn()?;
            // It holds this process's copies of the relay's end.
            drop(relay);
            let mut link = Self(File::from(OwnedFd::from(ours)), Some(Relay(child)));
            let deadline = Instant::now() + RELAY_TIMEOUT;
            let mut said = Vec::new();
            loop {
                // One byte: what follows READY is the display's.
                let mut byte = [0];
                match link.0.read(&mut byte) {
                    Ok(0) => break,
                    Ok(_) if said.is_empty() && byte[0] == READY => return Ok(link),
                    Ok(_) => said.extend(byte),
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        anyhow::ensure!(Instant::now() < deadline, "no connection: the display does not react");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            anyhow::ensure!(
                !said.is_empty(),
                "macOS refused access to Bluetooth, which depends on the program that started xng: start it from Terminal, and allow Terminal under Privacy & Security, Bluetooth"
            );
            anyhow::bail!("{}", String::from_utf8_lossy(&said))
        }

        /// Open a serial port and take it out of terminal mode, which would
        /// change and echo bytes.
        pub fn open_port(path: &str) -> anyhow::Result<Self> {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
                .open(path)
                .map_err(|e| anyhow::anyhow!("{path}: {e}"))?;
            // SAFETY: the descriptor is open for the whole block, and
            // `tcgetattr` fills `t` before it is used.
            unsafe {
                let mut t: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(file.as_raw_fd(), &mut t) != 0 {
                    anyhow::bail!("{path} is not a serial port");
                }
                libc::cfmakeraw(&mut t);
                if libc::tcsetattr(file.as_raw_fd(), libc::TCSANOW, &t) != 0 {
                    return Err(Error::last_os_error().into());
                }
            }
            Ok(Self(file, None))
        }

        /// Connect to a Bluetooth Classic serial port with the kernel's own
        /// sockets, so no Bluetooth library is needed.
        #[cfg(target_os = "linux")]
        pub fn connect_rfcomm(address: [u8; 6], channel: u8) -> anyhow::Result<Self> {
            use std::os::fd::FromRawFd;
            const BTPROTO_RFCOMM: i32 = 3;
            /// `struct sockaddr_rc` of the kernel's `net/bluetooth/rfcomm.h`.
            #[repr(C)]
            struct SockaddrRc {
                family: libc::sa_family_t,
                address: [u8; 6],
                channel: u8,
            }
            // SAFETY: plain socket call; the result is checked, and owned by
            // the `File` from then on.
            let mut fd = unsafe {
                let fd = libc::socket(
                    libc::AF_BLUETOOTH,
                    libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                    BTPROTO_RFCOMM,
                );
                if fd < 0 {
                    anyhow::bail!(
                        "no Bluetooth here ({}); in a container, Bluetooth needs host networking",
                        Error::last_os_error()
                    );
                }
                Self(File::from_raw_fd(fd), None)
            };
            // The kernel keeps addresses last byte first.
            let mut reversed = address;
            reversed.reverse();
            let to = SockaddrRc { family: libc::AF_BLUETOOTH as libc::sa_family_t, address: reversed, channel };
            // SAFETY: `to` is a sockaddr_rc and its size is passed with it.
            let r = unsafe {
                libc::connect(fd.0.as_raw_fd(), (&raw const to).cast(), std::mem::size_of::<SockaddrRc>() as libc::socklen_t)
            };
            let result = if r == 0 {
                Ok(())
            } else {
                match Error::last_os_error() {
                    e if e.raw_os_error() == Some(libc::EINPROGRESS) => fd.finish_connect(),
                    e => Err(e),
                }
            };
            result.map_err(|e| {
                anyhow::anyhow!("no connection on channel {channel}: {e} (is it on, paired with this computer, and not in use by a phone? `sdptool browse` lists its channels)")
            })?;
            Ok(fd)
        }

        #[cfg(target_os = "linux")]
        fn finish_connect(&mut self) -> Result<()> {
            let mut p = libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
            // SAFETY: one valid pollfd.
            match unsafe { libc::poll(&mut p, 1, IO_TIMEOUT.as_millis() as i32) } {
                0 => return Err(ErrorKind::TimedOut.into()),
                n if n < 0 => return Err(Error::last_os_error()),
                _ => {}
            }
            let mut error: libc::c_int = 0;
            let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            // SAFETY: `error` and `len` are valid for the size given.
            let r = unsafe {
                libc::getsockopt(self.0.as_raw_fd(), libc::SOL_SOCKET, libc::SO_ERROR, (&raw mut error).cast(), &mut len)
            };
            match (r, error) {
                (0, 0) => Ok(()),
                (0, e) => Err(Error::from_raw_os_error(e)),
                _ => Err(Error::last_os_error()),
            }
        }

        /// Write everything. Waits by trying again: `poll` does not work on
        /// serial ports on macOS.
        pub fn write_all(&mut self, mut data: &[u8]) -> Result<()> {
            let mut deadline = Instant::now() + IO_TIMEOUT;
            while !data.is_empty() {
                match self.0.write(data) {
                    Ok(0) => return Err(ErrorKind::WriteZero.into()),
                    Ok(n) => {
                        data = &data[n..];
                        deadline = Instant::now() + IO_TIMEOUT;
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        if Instant::now() > deadline {
                            return Err(ErrorKind::TimedOut.into());
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }

        /// Read and drop whatever has arrived, and say if that was anything.
        pub fn discard_input(&mut self, buf: &mut [u8]) -> Result<bool> {
            let mut any = false;
            loop {
                match self.0.read(buf) {
                    Ok(0) => return Err(ErrorKind::ConnectionReset.into()),
                    Ok(_) => any = true,
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(any),
                    Err(e) => return Err(e),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use xng_types::{AcarsCore, AppInfo, DecodeQuality, Mode, Provenance, StationIdentity};

    fn message(mode: Mode, body: MessageBody) -> Message {
        Message {
            mode,
            timestamp: chrono::Utc::now(),
            frequency_hz: 1_090_000_000,
            signal: Default::default(),
            decode: DecodeQuality { crc_ok: true, fec_corrected: None, errors: None },
            body,
            raw: None,
            source: Provenance { station: StationIdentity::new("T"), app: AppInfo::xng(), sdr: None, channel: None },
        }
    }

    fn aircraft(icao: &str, callsign: Option<&str>, at: Option<(f64, f64)>, squawk: Option<&str>) -> Message {
        message(
            Mode::Adsb,
            MessageBody::ModeS {
                df: 17,
                icao: Some(icao.into()),
                callsign: callsign.map(Into::into),
                altitude_ft: at.map(|_| 35_000),
                squawk: squawk.map(Into::into),
                lat: at.map(|p| p.0),
                lon: at.map(|p| p.1),
                speed_kt: None,
                speed_type: None,
                track_deg: None,
                vertical_rate_fpm: None,
                comm_b: None,
                adsb_status: None,
            },
        )
    }

    #[test]
    fn selectors() {
        let t: DisplayTarget = "driver=timebox-evo, address=11:22:33:aa:BB:cc, brightness=40, show=aircraft+latest, seconds=5".parse().unwrap();
        assert_eq!(t.show, [View::Aircraft, View::Latest]);
        assert_eq!((t.brightness, t.dwell), (Some(40), Duration::from_secs(5)));
        assert_eq!(t.logo, Duration::from_secs(5));
        assert_eq!("driver=terminal,logo=0".parse::<DisplayTarget>().unwrap().logo, Duration::ZERO);
        assert_eq!(t.name(), "Divoom Timebox-Evo 11:22:33:AA:BB:CC");
        let Screen::Model(_, Path::Bluetooth { address, channel: 1 }) = t.screen else { panic!("{t:?}") };
        assert_eq!(address, [0x11, 0x22, 0x33, 0xaa, 0xbb, 0xcc]);
        for good in [
            "driver=timebox-evo,port=/dev/cu.TimeBox-Evo-audio",
            "driver=timebox-evo,tcp=pi.local:7000",
            "driver=timebox-evo,address=11-22-33-44-55-66,channel=2",
            "driver=pixoo-64,address=192.168.1.50",
            "driver=pixoo-64,address=pixoo.lan:8080,brightness=60",
            "driver=terminal",
            "driver=terminal,size=64x32",
        ] {
            good.parse::<DisplayTarget>().unwrap_or_else(|e| panic!("{good}: {e}"));
        }
        for bad in [
            "",
            "timebox-evo",
            "driver=pixoo-9000,address=11:22:33:44:55:66",
            "driver=timebox-evo",
            "driver=pixoo-64",
            "driver=pixoo-64,tcp=192.168.1.50:80",
            "driver=pixoo-64,address=11:22:33:44:55:66",
            "driver=pixoo-64,address=http://192.168.1.50/",
            "driver=pixoo-64,address=192.168.1.50,channel=1",
            "driver=timebox-evo,address=11:22:33:44:55",
            "driver=timebox-evo,address=11:22:33:44:55:66:77",
            "driver=timebox-evo,address=11:22:33:44:55:+6",
            "driver=timebox-evo,address=11:22:33:44:55:66,port=/dev/x",
            "driver=timebox-evo,address=11:22:33:44:55:66,channel=0",
            "driver=timebox-evo,port=/dev/x,channel=1",
            "driver=timebox-evo,tcp=nohost",
            "driver=timebox-evo,tcp=h:1,brightness=101",
            "driver=timebox-evo,tcp=h:1,show=weather",
            "driver=timebox-evo,tcp=h:1,seconds=0",
            "driver=timebox-evo,tcp=h:1,logo=61",
            "driver=timebox-evo,tcp=h:1,size=16x16",
            "driver=timebox-evo,tcp=h:1,tcp=h:2",
            "driver=terminal,size=0x9",
        ] {
            assert!(bad.parse::<DisplayTarget>().is_err(), "{bad}");
        }
    }

    #[test]
    fn figures_count_what_was_heard_and_forget_it() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut f = Figures::new(Some((47.0, -122.0)), t0);
        assert_eq!(f.card(View::Aircraft, t0), None);
        assert_eq!(f.card(View::Messages, t0).unwrap().value, "0");
        f.add(&aircraft("A00001", Some("FAR1 "), Some((49.0, -122.0)), None), at(1));
        f.add(&aircraft("A00002", None, Some((47.1, -122.0)), None), at(2));
        f.add(&aircraft("A00002", Some("NEAR2"), None, None), at(2));
        let mut noise = aircraft("A00003", None, None, None);
        noise.decode.crc_ok = false;
        f.add(&noise, at(2));
        assert_eq!(f.card(View::Aircraft, at(3)).unwrap().value, "2");
        assert_eq!(f.card(View::Messages, at(3)).unwrap().value, "3");
        let near = f.card(View::Nearest, at(3)).unwrap();
        assert_eq!((near.value.as_str(), near.detail.as_str()), ("NEAR2", "6 NM 35000 ft"));

        let ais = |mmsi| message(Mode::Ais, MessageBody::Ais { nmea: vec![], msg_type: Some(1), mmsi: Some(mmsi), details: None });
        f.add(&ais(366_000_001), at(3));
        f.add(&ais(3_669_999), at(3)); // a base station
        assert_eq!(f.card(View::Vessels, at(4)).unwrap().value, "1");

        let acars = AcarsCore { flight: Some("BA0117".into()), label: "H1".into(), ..Default::default() };
        f.add(&message(Mode::AcarsPoa, MessageBody::Acars(acars)), at(4));
        assert_eq!(f.card(View::Latest, at(5)).unwrap().value, "BA0117");

        f.forget(at(70));
        assert_eq!(f.card(View::Aircraft, at(70)), None);
        assert_eq!(f.card(View::Nearest, at(70)), None);
        assert_eq!(f.card(View::Messages, at(70)).unwrap().value, "0");
        assert_eq!(f.card(View::Vessels, at(70)).unwrap().value, "1");
        f.forget(at(700));
        assert_eq!(f.card(View::Vessels, at(700)), None);
        assert_eq!(f.card(View::Latest, at(700)), None);
    }

    #[test]
    fn an_emergency_takes_every_other_turn_while_it_lasts() {
        let t0 = Instant::now();
        let mut f = Figures::new(None, t0);
        let mut r = Rotation { show: vec![View::Messages, View::Aircraft], next: 0, alert_last: false };
        assert!(!f.add(&aircraft("A00001", Some("DAL9"), None, Some("1200")), t0));
        assert!(f.add(&aircraft("A00001", None, None, Some("7700")), t0));
        assert!(!f.add(&aircraft("A00001", None, None, Some("7700")), t0), "already known");
        let icons: Vec<_> = (0..4).map(|_| r.card(&f, t0).icon).collect();
        assert_eq!(icons, [Icon::Alert, Icon::Signal, Icon::Alert, Icon::Aircraft]);
        let c = f.alert().unwrap();
        assert_eq!((c.value.as_str(), c.title.as_str(), c.detail.as_str()), ("7700", "Emergency", "DAL9"));
        f.forget(t0 + HEARD);
        assert_eq!(f.alert(), None);
    }

    #[test]
    fn counts_stay_within_four_characters() {
        for (n, s) in [(0, "0"), (9_999, "9999"), (10_500, "10K"), (999_999, "999K"), (2_000_000, "2M")] {
            assert_eq!(short(n), s);
        }
    }

    /// Split a byte stream into Divoom messages, checking each one.
    fn payloads(mut bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while !bytes.is_empty() {
            assert_eq!(bytes[0], 1);
            let len = u16::from_le_bytes([bytes[1], bytes[2]]) as usize;
            let (payload, rest) = bytes[3..].split_at(len - 2);
            let sum = bytes[1..len + 1].iter().map(|b| *b as u32).sum::<u32>() as u16;
            assert_eq!(rest[..2], sum.to_le_bytes());
            assert_eq!(rest[2], 2);
            out.push(payload.to_vec());
            bytes = &rest[3..];
        }
        out
    }

    /// The whole output against a stand-in display that answers every read,
    /// drops the first connection, and records the second.
    #[tokio::test]
    async fn a_display_gets_brightness_cards_and_its_clock_back_after_a_dropped_connection() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let screen = std::thread::spawn(move || {
            let (mut first, _) = server.accept().unwrap();
            let mut buf = [0u8; 64];
            first.read(&mut buf).unwrap();
            drop(first);
            let (mut second, _) = server.accept().unwrap();
            let mut all = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = second.read(&mut buf) {
                all.extend_from_slice(&buf[..n]);
                let _ = second.write_all(&[1, 6, 0, 4, 0x44, 0x55, 0, 0xa3, 0, 2]);
            }
            all
        });
        let (tx, rx) = broadcast::channel(16);
        let target = format!("driver=timebox-evo,tcp={addr},brightness=30,seconds=1,logo=0").parse().unwrap();
        let output = tokio::spawn(run(rx, target, None));
        for _ in 0..12 {
            let _ = tx.send(Arc::new(aircraft("A00001", Some("N1"), None, None)));
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        drop(tx);
        tokio::time::timeout(Duration::from_secs(10), output).await.expect("the output ends with the bus").unwrap().unwrap();
        let got = payloads(&screen.join().unwrap());
        assert_eq!(got[0], [0x74, 30]);
        assert!(got[1..got.len() - 1].iter().all(|p| p[0] == 0x44), "{got:x?}");
        assert!(got.len() >= 4, "{got:x?}");
        assert_eq!(got.last().unwrap()[..2], [0x45, 0x00]);
    }

    #[tokio::test]
    async fn a_lost_display_is_noticed_while_the_card_stays_the_same() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let screen = std::thread::spawn(move || {
            let (mut first, _) = server.accept().unwrap();
            let mut buf = [0u8; 4096];
            // Takes the first card whole, then goes away.
            first.read(&mut buf).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            drop(first);
            // Give up rather than hang when nobody comes back.
            server.set_nonblocking(true).unwrap();
            for _ in 0..80 {
                if server.accept().is_ok() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            false
        });
        // No messages at all: the count stays at 0.
        let (tx, rx) = broadcast::channel(16);
        let target = format!("driver=timebox-evo,tcp={addr},show=messages,seconds=1,logo=0").parse().unwrap();
        let output = tokio::spawn(run(rx, target, None));
        let back = tokio::task::spawn_blocking(move || screen.join().unwrap()).await.unwrap();
        assert!(back, "no new connection");
        drop(tx);
        output.await.unwrap().unwrap();
    }

    /// A stand-in for a display on the network: its answer to each message.
    fn pixoo(answer: impl Fn(&serde_json::Value) -> String + Send + 'static) -> (String, mpsc::Receiver<serde_json::Value>) {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap().to_string();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in server.incoming() {
                let mut s = std::io::BufReader::new(stream.unwrap());
                let (mut line, mut length) = (String::new(), 0);
                while s.read_line(&mut line).unwrap() > 2 {
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                    line.clear();
                }
                let mut body = vec![0; length];
                s.read_exact(&mut body).unwrap();
                let body = serde_json::from_slice(&body).unwrap();
                let text = answer(&body);
                // As the real one answers.
                let _ = write!(s.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{text}\r\n0\r\n\r\n", text.len());
                if tx.send(body).is_err() {
                    return;
                }
            }
        });
        (addr, rx)
    }

    #[tokio::test]
    async fn a_display_on_the_network_gets_pictures_and_its_channel_back() {
        let (addr, got) = pixoo(|m| match m["Command"].as_str() {
            Some("Channel/GetIndex") => r#"{"error_code": 0, "SelectIndex":1}"#.into(),
            _ => r#"{"error_code": 0}"#.into(),
        });
        let (tx, rx) = broadcast::channel(16);
        let target = format!("driver=pixoo-64,address={addr},brightness=30,show=messages,logo=0").parse().unwrap();
        let output = tokio::spawn(run(rx, target, None));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        drop(tx);
        output.await.unwrap().unwrap();
        let got: Vec<_> = got.try_iter().collect();
        let commands: Vec<_> = got.iter().map(|m| m["Command"].as_str().unwrap()).collect();
        assert_eq!(
            commands,
            ["Channel/GetIndex", "Channel/SetBrightness", "Draw/ResetHttpGifId", "Draw/SendHttpGif", "Channel/SetIndex"]
        );
        assert_eq!(got[1]["Brightness"], 30);
        assert_eq!(got[3]["PicData"].as_str().unwrap().len(), 64 * 64 * 4);
        assert_eq!(got[4]["SelectIndex"], 1);
    }

    #[tokio::test]
    async fn a_display_that_failed_gets_its_channel_back_too() {
        let (addr, got) = pixoo(|m| match m["Command"].as_str() {
            Some("Channel/GetIndex") => r#"{"error_code": 0, "SelectIndex":4}"#.into(),
            Some("Draw/SendHttpGif") => r#"{"error_code": 7}"#.into(),
            _ => r#"{"error_code": 0}"#.into(),
        });
        let (tx, rx) = broadcast::channel(16);
        let target = format!("driver=pixoo-64,address={addr},show=messages,logo=0").parse().unwrap();
        let output = tokio::spawn(run(rx, target, None));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        drop(tx);
        output.await.unwrap().unwrap();
        let last = got.try_iter().last().unwrap();
        assert_eq!((&last["Command"], &last["SelectIndex"]), (&"Channel/SetIndex".into(), &4.into()));
    }

    #[tokio::test]
    async fn the_logo_comes_first_and_not_again_after_a_short_interruption() {
        let sent = std::sync::atomic::AtomicUsize::new(0);
        let (addr, got) = pixoo(move |m| match m["Command"].as_str() {
            // The first card fails once, after a logo that was up for longer
            // than what counts as a short interruption.
            Some("Draw/SendHttpGif") if sent.fetch_add(1, Ordering::Relaxed) == 1 => r#"{"error_code": 7}"#.into(),
            _ => r#"{"error_code": 0, "SelectIndex":1}"#.into(),
        });
        let (tx, rx) = broadcast::channel(16);
        let target = format!("driver=pixoo-64,address={addr},show=messages,seconds=1,logo=3").parse().unwrap();
        let output = tokio::spawn(run(rx, target, None));
        tokio::time::sleep(Duration::from_millis(6500)).await;
        drop(tx);
        output.await.unwrap().unwrap();
        let logo: serde_json::Value = serde_json::from_slice(&pixoo::show(&xng_display::logo(64, 64)).unwrap()[1]).unwrap();
        let pictures: Vec<bool> = got.try_iter().filter(|m| m["Command"] == "Draw/SendHttpGif").map(|m| m == logo).collect();
        assert!(pictures.len() >= 3, "{pictures:?}");
        assert!(pictures[0] && !pictures[1..].contains(&true), "{pictures:?}");
    }

    #[tokio::test]
    async fn ending_during_the_logo_does_not_wait_for_it() {
        let (addr, got) = pixoo(|_| r#"{"error_code": 0, "SelectIndex":1}"#.into());
        let (tx, rx) = broadcast::channel(16);
        let target = format!("driver=pixoo-64,address={addr},logo=60").parse().unwrap();
        let output = tokio::spawn(run(rx, target, None));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        drop(tx);
        let end = Instant::now();
        output.await.unwrap().unwrap();
        assert!(end.elapsed() < Duration::from_secs(2));
        assert_eq!(got.try_iter().last().unwrap()["Command"], "Channel/SetIndex");
    }

    #[test]
    fn a_display_on_the_network_that_refuses_is_an_error() {
        let (addr, _got) = pixoo(|m| match m["Command"].as_str() {
            Some("Draw/SendHttpGif") => r#"{"error_code": 7}"#.into(),
            _ => r#"{"error_code": 0}"#.into(),
        });
        let target: DisplayTarget = format!("driver=pixoo-64,address={addr}").parse().unwrap();
        let e = target.show_once(&Card::default()).unwrap_err().to_string();
        assert!(e.contains("refused: 7"), "{e}");
        let (addr, _got) = pixoo(|_| "<html>a router</html>".into());
        let target: DisplayTarget = format!("driver=pixoo-64,address={addr}").parse().unwrap();
        let e = target.show_once(&Card::default()).unwrap_err().to_string();
        assert!(e.contains("not a Divoom"), "{e}");
    }

    /// A screen that is slow with every card and refuses the third.
    #[tokio::test]
    async fn a_slow_screen_loses_no_emergency_and_every_card_keeps_its_time() {
        let (tx, mut rx) = broadcast::channel(16);
        let target: DisplayTarget = "driver=timebox-evo,tcp=unused:1,show=messages,seconds=1".parse().unwrap();
        let (log_tx, log) = mpsc::channel();
        play(&mut rx, target, None, move |queue, _, up| {
            for (n, frames) in queue.into_iter().take(5).enumerate() {
                let taken = Instant::now();
                if n == 0 {
                    // The emergency begins while the first card is sent.
                    tx.send(Arc::new(aircraft("A00001", None, None, Some("7700")))).unwrap();
                }
                std::thread::sleep(Duration::from_millis(300));
                let red = frames[0].frame.pixels().contains(&Rgb::RED);
                log_tx.send((taken, Instant::now(), red)).unwrap();
                up(n != 2);
            }
        })
        .await
        .unwrap();
        let log: Vec<_> = log.into_iter().collect();
        let red: Vec<_> = log.iter().map(|c| c.2).collect();
        // The refused third card, a count, comes again before the next alert.
        assert_eq!(red, [false, true, false, false, true], "{red:?}");
        assert!(log[1].0 - log[0].1 < Duration::from_millis(500), "the emergency waited");
        for pair in log[1..].windows(2) {
            assert!(pair[1].0 - pair[0].1 >= Duration::from_secs(1), "a card was cut short");
        }
    }

    #[test]
    fn the_terminal_shows_a_scrolling_text_from_its_start() {
        // Two pixels per step on the second one; on the third the icon is at
        // the edge as well.
        for size in ["16x16", "35x31", "8x15"] {
            let target: DisplayTarget = format!("driver=terminal,size={size}").parse().unwrap();
            let frames = target.frames(&Card { value: "HELLO KEVIN AND MORE".into(), ..Default::default() });
            let white = |f: &TimedFrame, x| (0..xng_display::Canvas::size(&f.frame).1).any(|y| f.frame.get(x, y) == Rgb::WHITE);
            let n = frames.iter().position(|f| std::ptr::eq(f, start(&frames))).unwrap();
            assert!(white(&frames[n], 0) && !white(&frames[n - 1], 0), "{size}: {n}");
        }
    }

    #[test]
    fn a_display_that_stops_answering_is_an_error_and_a_silent_one_is_known() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let target: DisplayTarget = format!("driver=timebox-evo,tcp={}", server.local_addr().unwrap()).parse().unwrap();
        let frames = target.frames(&Card::default());

        let mut open = OpenScreen::open(&target).unwrap();
        let (mut screen, _) = server.accept().unwrap();
        screen.write_all(&[1, 6, 0]).unwrap(); // an old answer does not count
        std::thread::sleep(Duration::from_millis(50));
        open.show(&frames).unwrap();
        assert!(open.silent && !open.heard);
        let again = Instant::now();
        open.show(&frames).unwrap();
        assert!(again.elapsed() < ANSWER, "waited for a display known to be silent");
        assert!(target.show_once(&Card::default()).is_err(), "nobody answered");

        let mut open = OpenScreen::open(&target).unwrap();
        drop(server.accept().unwrap()); // show_once's
        let (mut screen, _) = server.accept().unwrap();
        let answers = std::thread::spawn(move || {
            screen.read(&mut [0; 4096]).unwrap();
            screen.write_all(&[1, 6, 0]).unwrap();
            screen // open, but silent from now on
        });
        open.show(&frames).unwrap();
        assert!(open.heard);
        let _screen = answers.join().unwrap();
        assert!(open.show(&frames).is_err());
    }

    #[test]
    fn a_display_that_answers_late_is_still_noticed_when_it_stops() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let target: DisplayTarget = format!("driver=timebox-evo,tcp={}", server.local_addr().unwrap()).parse().unwrap();
        let frames = target.frames(&Card::default());
        let mut open = OpenScreen::open(&target).unwrap();
        let (mut screen, _) = server.accept().unwrap();
        open.show(&frames).unwrap();
        assert!(open.silent && !open.heard);
        screen.write_all(&[1, 6, 0]).unwrap(); // only now
        std::thread::sleep(Duration::from_millis(50));
        open.show(&frames).unwrap();
        assert!(open.heard);
        // The next answer may be late as well, but not this late.
        open.show(&frames).unwrap();
        open.unanswered = Instant::now().checked_sub(LOST + Duration::from_secs(1));
        assert!(open.show(&frames).is_err());
    }

    /// A card that stays an hour does not make a display that was off wait
    /// for an hour.
    #[tokio::test]
    async fn a_display_that_was_off_is_tried_again_soon() {
        let (_tx, mut rx) = broadcast::channel(16);
        let target: DisplayTarget = "driver=timebox-evo,tcp=unused:1,seconds=3600".parse().unwrap();
        let played = play(&mut rx, target, None, |queue, _, up| queue.into_iter().take(2).for_each(|_| up(false)));
        tokio::time::timeout(Duration::from_secs(20), played).await.expect("no second try").unwrap();
    }

    #[test]
    fn a_connection_that_comes_after_the_end_is_left_unused() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let target: DisplayTarget = format!("driver=timebox-evo,brightness=5,tcp={}", server.local_addr().unwrap()).parse().unwrap();
        let (cards, queue) = mpsc::channel();
        cards.send(target.frames(&Card::default())).unwrap();
        drop(cards);
        drive(&target, queue, &AtomicBool::new(true), &|_| ());
        let mut got = Vec::new();
        server.accept().unwrap().0.read_to_end(&mut got).unwrap();
        assert!(got.is_empty(), "{got:x?}");
    }

    #[test]
    fn a_late_answer_to_the_brightness_is_not_the_pictures() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let screen = std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            s.read(&mut [0; 4096]).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            s.write_all(&[1, 6, 0]).unwrap();
            s
        });
        let target: DisplayTarget = format!("driver=timebox-evo,tcp={addr},brightness=5").parse().unwrap();
        let mut open = OpenScreen::open(&target).unwrap();
        let _screen = screen.join().unwrap();
        open.show(&target.frames(&Card::default())).unwrap();
        assert!(!open.heard);
    }

    /// The macOS way, with a shell as the relay.
    #[cfg(unix)]
    #[test]
    fn a_relay_passes_bytes_says_why_not_and_ends_with_the_connection() {
        let sh = |script: &str| {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", script]);
            unix::Fd::through(c)
        };
        let mut link = sh(r"printf '\006'; cat").unwrap();
        link.write_all(b"hello").unwrap();
        let start = Instant::now();
        while !link.discard_input(&mut [0; 64]).unwrap() {
            assert!(start.elapsed() < Duration::from_secs(5), "no echo");
            std::thread::sleep(Duration::from_millis(10));
        }
        let start = Instant::now();
        drop(link);
        assert!(start.elapsed() < Duration::from_secs(1), "cat was not told to end");

        let mut link = sh(r"printf '\006'").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(link.discard_input(&mut [0; 64]).is_err(), "the relay ended");
        let reason = |script| sh(script).err().unwrap().to_string();
        assert_eq!(reason("printf 'it is off'; exit 1"), "it is off");
        assert!(reason("kill -9 $$").contains("Privacy"));
    }

    /// A pseudo-terminal stands in for the serial port of a paired display:
    /// the bytes must come out as they went in.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_serial_port_passes_every_byte_unchanged() {
        use std::os::fd::{AsRawFd, FromRawFd};
        // SAFETY: plain libc calls on a descriptor owned by `master`.
        let (mut master, path) = unsafe {
            let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(fd >= 0 && libc::grantpt(fd) == 0 && libc::unlockpt(fd) == 0);
            let mut name = [0 as libc::c_char; 64];
            assert_eq!(libc::ptsname_r(fd, name.as_mut_ptr(), name.len()), 0);
            (std::fs::File::from_raw_fd(fd), std::ffi::CStr::from_ptr(name.as_ptr()).to_str().unwrap().to_owned())
        };
        assert!(master.as_raw_fd() >= 0);
        let target: DisplayTarget = format!("driver=timebox-evo,port={path}").parse().unwrap();
        // Colours that a terminal would translate: newline, return, ^C, ^D.
        let card = Card { value: "42".into(), color: Rgb(0x0a, 0x0d, 0x03), ..Default::default() };
        let mut open = OpenScreen::open(&target).unwrap();
        open.show(&target.frames(&card)).unwrap();
        let want: Vec<u8> = xng_display::divoom::show(&target.frames(&card)).unwrap().concat();
        let mut got = vec![0; want.len()];
        master.read_exact(&mut got).unwrap();
        assert_eq!(got, want);
    }
}
