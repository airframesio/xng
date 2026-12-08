//! Email alerts for sonde events, like auto_rx's email notifications: a new
//! sonde heard, an encrypted sonde, launch, burst, landing, and a sonde
//! coming down near the station (its predicted or actual landing within
//! `nearby-km`).
//!
//! ```toml
//! [outputs.sonde.email]
//! server = "smtp.example.com"
//! port = 587                 # 465 = TLS, 587 = STARTTLS, 25 = plain
//! username = "me@example.com"
//! password = "app password"
//! from = "xng@example.com"
//! to = ["me@example.com"]
//! events = ["new", "encrypted", "nearby"]   # also launch, burst, landing, lost
//! nearby-km = 30
//! ```

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use chrono::Utc;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc};

use super::tracker::{look, Phase};
use super::{tracker_lock, Alert};

/// `[outputs.sonde.email]`.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct EmailToml {
    #[serde(default = "yes")]
    pub enabled: bool,
    pub server: String,
    pub port: Option<u16>,
    /// `tls` (port 465), `starttls` (587) or `none` (default from the port).
    pub security: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub from: String,
    pub to: Vec<String>,
    /// Default `["new", "encrypted", "nearby"]`.
    pub events: Option<Vec<String>>,
    /// "nearby" means a landing (predicted or actual) within this many km
    /// of the station (default 30).
    pub nearby_km: Option<f64>,
    /// Subject prefix (default "[xng]").
    pub subject_prefix: Option<String>,
}

fn yes() -> bool {
    true
}

const EVENTS: [&str; 7] = [
    "new",
    "encrypted",
    "launch",
    "burst",
    "landing",
    "lost",
    "nearby",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Tls,
    StartTls,
    None,
}

#[derive(Debug, Clone)]
pub struct EmailSettings {
    pub server: String,
    pub port: u16,
    pub security: Security,
    pub login: Option<(String, String)>,
    pub from: String,
    pub to: Vec<String>,
    pub events: HashSet<String>,
    pub nearby_m: f64,
    pub prefix: String,
    pub station: Option<[f64; 3]>,
}

impl EmailToml {
    pub fn settings(&self, station: Option<[f64; 3]>) -> Result<Option<EmailSettings>, String> {
        if !self.enabled {
            return Ok(None);
        }
        if self.server.trim().is_empty() || self.to.is_empty() || !self.from.contains('@') {
            return Err("[outputs.sonde.email] needs server, from and to".into());
        }
        let port = self.port.unwrap_or(587);
        let security = match self.security.as_deref() {
            Some("tls") => Security::Tls,
            Some("starttls") => Security::StartTls,
            Some("none") => Security::None,
            None if port == 465 => Security::Tls,
            None if port == 25 => Security::None,
            None => Security::StartTls,
            Some(o) => {
                return Err(format!(
                    "[outputs.sonde.email] security \"{o}\": use tls, starttls or none"
                ))
            }
        };
        let events: HashSet<String> = self
            .events
            .clone()
            .unwrap_or_else(|| vec!["new".into(), "encrypted".into(), "nearby".into()])
            .into_iter()
            .collect();
        if let Some(e) = events.iter().find(|e| !EVENTS.contains(&e.as_str())) {
            return Err(format!(
                "[outputs.sonde.email] unknown event \"{e}\" (use {})",
                EVENTS.join(", ")
            ));
        }
        if events.contains("nearby") && station.is_none() {
            return Err("[outputs.sonde.email] \"nearby\" needs the station position ([outputs.sonde] position)".into());
        }
        Ok(Some(EmailSettings {
            server: self.server.trim().into(),
            port,
            security,
            login: self
                .username
                .clone()
                .map(|u| (u, self.password.clone().unwrap_or_default())),
            from: self.from.clone(),
            to: self.to.clone(),
            events,
            nearby_m: self.nearby_km.unwrap_or(30.0) * 1000.0,
            prefix: self
                .subject_prefix
                .clone()
                .unwrap_or_else(|| "[xng]".into()),
            station,
        }))
    }
}

/// A finished email.
#[derive(Debug, Clone, PartialEq)]
pub struct Mail {
    pub subject: String,
    pub body: String,
}

fn link(serial: &str) -> String {
    format!("https://sondehub.org/{serial}")
}

fn where_from(station: Option<[f64; 3]>, lat: f64, lon: f64, alt: f64) -> String {
    match station {
        Some(s) => {
            let (d, b, _) = look(s, lat, lon, alt);
            format!(
                "{:.1} km from the station, bearing {:.0} degrees",
                d / 1000.0,
                b
            )
        }
        None => String::new(),
    }
}

/// The email for an alert, if the settings want it.
pub fn mail_for(s: &EmailSettings, a: &Alert) -> Option<Mail> {
    let e = &a.event;
    let (what, key) = match e.kind.as_str() {
        "first_heard" if a.encrypted => ("Encrypted sonde heard", "encrypted"),
        "first_heard" => ("New sonde heard", "new"),
        "launch" => ("Sonde launched", "launch"),
        "burst" => ("Sonde burst", "burst"),
        "landing" => ("Sonde landed", "landing"),
        "signal_lost" => ("Sonde signal lost", "lost"),
        _ => return None,
    };
    let near = e.kind == "landing"
        && s.station
            .is_some_and(|st| look(st, e.lat, e.lon, e.alt).0 <= s.nearby_m)
        && s.events.contains("nearby");
    if !s.events.contains(key) && !near {
        return None;
    }
    let what = if near { "Sonde landed nearby" } else { what };
    let place = where_from(s.station, e.lat, e.lon, e.alt);
    Some(Mail {
        subject: format!("{} {what}: {} {} on {:.3} MHz", s.prefix, a.model, a.serial, a.freq_mhz),
        body: format!(
            "{what}.\n\nSonde: {} {}\nFrequency: {:.3} MHz\nTime: {}\nPosition: {:.5}, {:.5}, {:.0} m\n{place}\nMap: https://www.google.com/maps/search/?api=1&query={:.5},{:.5}\nTrack: {}\n",
            a.model,
            a.serial,
            a.freq_mhz,
            e.t.format("%Y-%m-%d %H:%M:%S UTC"),
            e.lat,
            e.lon,
            e.alt,
            e.lat,
            e.lon,
            link(&a.serial),
        ),
    })
}

/// Descending flights whose predicted landing is within range, not yet sent,
/// with their flight ids. The caller marks a flight sent once its mail is
/// queued; the sender unmarks it if delivery fails, so a later check retries.
fn nearby_predictions(s: &EmailSettings, sent: &HashSet<String>) -> Vec<(String, Mail)> {
    let Some(st) = s.station else {
        return Vec::new();
    };
    let t = tracker_lock();
    let mut out = Vec::new();
    for fl in t.flights() {
        if fl.phase != Phase::Descent || sent.contains(&fl.id) {
            continue;
        }
        let Some(p) = fl.prediction.as_ref().or(fl.sondehub_prediction.as_ref()) else {
            continue;
        };
        let (d, b, _) = look(st, p.landing_lat, p.landing_lon, p.landing_alt);
        if d > s.nearby_m {
            continue;
        }
        let when = p
            .landing_time
            .map(|t| t.format("%H:%M UTC").to_string())
            .unwrap_or_else(|| "soon".into());
        out.push((fl.id.clone(), Mail {
            subject: format!("{} Sonde coming down nearby: {} {} on {:.3} MHz", s.prefix, fl.model, fl.serial, fl.freq_mhz),
            body: format!(
                "A descending sonde is predicted to land {:.1} km from the station (bearing {:.0} degrees), at {when}.\n\nSonde: {} {}\nFrequency: {:.3} MHz\nPredicted landing: {:.5}, {:.5}\nMap: https://www.google.com/maps/search/?api=1&query={:.5},{:.5}\nTrack: {}\n",
                d / 1000.0,
                b,
                fl.model,
                fl.serial,
                fl.freq_mhz,
                p.landing_lat,
                p.landing_lon,
                p.landing_lat,
                p.landing_lon,
                link(&fl.serial),
            ),
        }));
    }
    out
}

/// Mail alerts from `alerts` (subscribed before the tracker starts, so the
/// first sonde's alert is not missed) until `bus`'s session ends; queued mail
/// then gets up to a minute to go out.
pub async fn run<T: Clone>(
    s: EmailSettings,
    mut alerts: broadcast::Receiver<Alert>,
    mut bus: broadcast::Receiver<T>,
) {
    tracing::info!(
        "sonde email: alerts to {} via {}:{}",
        s.to.join(", "),
        s.server,
        s.port
    );
    // Each mail carries the flight id of a nearby-landing alert, if it is one.
    let (tx, mut outbox) = mpsc::channel::<(Option<String>, Mail)>(64);
    let sent_nearby = Arc::new(std::sync::Mutex::new(HashSet::<String>::new()));
    let sender = s.clone();
    let unmark = sent_nearby.clone();
    let worker = tokio::spawn(async move {
        while let Some((nearby, m)) = outbox.recv().await {
            let mut delivered = false;
            for attempt in 0..3 {
                match send(&sender, &m).await {
                    Ok(()) => {
                        tracing::info!("sonde email: sent \"{}\"", m.subject);
                        delivered = true;
                        break;
                    }
                    Err(e) => {
                        tracing::warn!("sonde email: {}:{}: {e}", sender.server, sender.port);
                        tokio::time::sleep(Duration::from_secs(30 << attempt)).await;
                    }
                }
            }
            if let (false, Some(id)) = (delivered, nearby) {
                if let Ok(mut set) = unmark.lock() {
                    set.remove(&id);
                }
            }
        }
    });
    let mut check = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
            a = alerts.recv() => match a {
                Ok(a) => {
                    if let Some(m) = mail_for(&s, &a) {
                        let _ = tx.try_send((None, m));
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = super::gps_nav::bus_closed(&mut bus) => break,
            _ = check.tick(), if s.events.contains("nearby") => {
                let due = match sent_nearby.lock() {
                    Ok(sent) => nearby_predictions(&s, &sent),
                    Err(_) => Vec::new(),
                };
                for (id, m) in due {
                    if tx.try_send((Some(id.clone()), m)).is_ok() {
                        if let Ok(mut sent) = sent_nearby.lock() {
                            sent.insert(id);
                        }
                    }
                }
            }
        }
    }
    drop(tx);
    if tokio::time::timeout(Duration::from_secs(60), worker)
        .await
        .is_err()
    {
        tracing::warn!("sonde email: gave up on queued mail at shutdown");
    }
}

// --- SMTP -------------------------------------------------------------------

async fn reply<R: AsyncBufReadExt + Unpin>(r: &mut R) -> std::io::Result<(u16, String)> {
    let mut text = String::new();
    loop {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(30), r.read_line(&mut line))
            .await
            .map_err(std::io::Error::other)??;
        if n == 0 || line.len() < 3 {
            return Err(std::io::Error::other("connection closed"));
        }
        text.push_str(line.trim_end());
        text.push('\n');
        // "250-..." continues, "250 ..." ends.
        if line.as_bytes().get(3) != Some(&b'-') {
            let code = line[..3]
                .parse()
                .map_err(|_| std::io::Error::other(format!("bad reply: {line}")))?;
            return Ok((code, text));
        }
    }
}

async fn cmd<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut BufReader<S>,
    line: &str,
    ok: u16,
) -> std::io::Result<String> {
    let shown = if line.starts_with("AUTH") {
        "AUTH"
    } else {
        line
    };
    send_line(s, line, shown, ok).await
}

/// Send one command and expect reply code `ok`; an error names the command
/// as `shown`, so credentials never reach the logs.
async fn send_line<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut BufReader<S>,
    line: &str,
    shown: &str,
    ok: u16,
) -> std::io::Result<String> {
    s.get_mut().write_all(line.as_bytes()).await?;
    s.get_mut().write_all(b"\r\n").await?;
    s.get_mut().flush().await?;
    let (code, text) = reply(s).await?;
    if code != ok {
        return Err(std::io::Error::other(format!("{shown}: {}", text.trim())));
    }
    Ok(text)
}

/// The message text: headers, then the body with lines dot-stuffed.
pub fn message(s: &EmailSettings, m: &Mail) -> String {
    let id = format!(
        "<{}.{}@xng>",
        Utc::now().timestamp_millis(),
        std::process::id()
    );
    let mut out = format!(
        "Date: {}\r\nFrom: {}\r\nTo: {}\r\nSubject: {}\r\nMessage-ID: {id}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n",
        Utc::now().to_rfc2822(),
        s.from,
        s.to.join(", "),
        m.subject.replace(['\r', '\n'], " "),
    );
    for line in m.body.lines() {
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out
}

async fn deliver<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut BufReader<S>,
    set: &EmailSettings,
    m: &Mail,
) -> std::io::Result<()> {
    let ehlo = cmd(s, "EHLO xng", 250).await?;
    if let Some((user, pass)) = &set.login {
        if ehlo.contains("AUTH") && ehlo.contains("PLAIN") {
            let token =
                base64::engine::general_purpose::STANDARD.encode(format!("\0{user}\0{pass}"));
            cmd(s, &format!("AUTH PLAIN {token}"), 235).await?;
        } else {
            let b = &base64::engine::general_purpose::STANDARD;
            cmd(s, "AUTH LOGIN", 334).await?;
            send_line(s, &b.encode(user), "AUTH LOGIN user", 334).await?;
            send_line(s, &b.encode(pass), "AUTH LOGIN password", 235).await?;
        }
    }
    cmd(s, &format!("MAIL FROM:<{}>", set.from), 250).await?;
    for to in &set.to {
        cmd(s, &format!("RCPT TO:<{to}>"), 250).await?;
    }
    cmd(s, "DATA", 354).await?;
    s.get_mut().write_all(message(set, m).as_bytes()).await?;
    cmd(s, ".", 250).await?;
    let _ = cmd(s, "QUIT", 221).await;
    Ok(())
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Arc::new(
        rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth(),
    )
}

async fn tls(
    tcp: TcpStream,
    host: &str,
) -> std::io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
    let name =
        rustls::pki_types::ServerName::try_from(host.to_string()).map_err(std::io::Error::other)?;
    tokio::time::timeout(
        Duration::from_secs(30),
        tokio_rustls::TlsConnector::from(tls_config()).connect(name, tcp),
    )
    .await
    .map_err(std::io::Error::other)?
}

/// Send one email.
pub async fn send(set: &EmailSettings, m: &Mail) -> std::io::Result<()> {
    let tcp = tokio::time::timeout(
        Duration::from_secs(15),
        TcpStream::connect((set.server.as_str(), set.port)),
    )
    .await
    .map_err(std::io::Error::other)??;
    match set.security {
        Security::Tls => {
            let mut s = BufReader::new(tls(tcp, &set.server).await?);
            reply(&mut s).await?;
            deliver(&mut s, set, m).await
        }
        Security::None => {
            let mut s = BufReader::new(tcp);
            reply(&mut s).await?;
            deliver(&mut s, set, m).await
        }
        Security::StartTls => {
            let mut s = BufReader::new(tcp);
            reply(&mut s).await?;
            cmd(&mut s, "EHLO xng", 250).await?;
            cmd(&mut s, "STARTTLS", 220).await?;
            let mut s = BufReader::new(tls(s.into_inner(), &set.server).await?);
            deliver(&mut s, set, m).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outputs::sonde::tracker::FlightEvent;

    fn settings() -> EmailSettings {
        let t: EmailToml = toml::from_str(
            r#"
server = "127.0.0.1"
port = 25
username = "u"
password = "p"
from = "xng@example.com"
to = ["a@example.com"]
events = ["new", "nearby"]
nearby-km = 10
"#,
        )
        .unwrap();
        t.settings(Some([47.0, 8.0, 400.0])).unwrap().unwrap()
    }

    fn alert(kind: &str, lat: f64) -> Alert {
        Alert {
            serial: "T1234567".into(),
            model: "RS41-SGP".into(),
            freq_mhz: 403.0,
            encrypted: false,
            event: FlightEvent {
                kind: kind.into(),
                t: Utc::now(),
                lat,
                lon: 8.0,
                alt: 500.0,
            },
        }
    }

    #[test]
    fn picks_the_wanted_events() {
        let s = settings();
        assert_eq!(s.security, Security::None);
        assert!(mail_for(&s, &alert("first_heard", 47.0))
            .unwrap()
            .subject
            .contains("New sonde heard"));
        assert!(mail_for(&s, &alert("launch", 47.0)).is_none());
        // A landing 5 km away is "nearby"; 50 km away is not wanted.
        assert!(mail_for(&s, &alert("landing", 47.045))
            .unwrap()
            .subject
            .contains("landed nearby"));
        assert!(mail_for(&s, &alert("landing", 47.45)).is_none());
    }

    #[test]
    fn rejects_unknown_events() {
        let t: EmailToml =
            toml::from_str("server = \"x\"\nfrom = \"a@b\"\nto = [\"c@d\"]\nevents = [\"bogus\"]")
                .unwrap();
        assert!(t.settings(None).is_err());
    }

    #[tokio::test]
    async fn speaks_smtp() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (c, _) = l.accept().await.unwrap();
            let mut c = BufReader::new(c);
            let mut log = Vec::new();
            c.get_mut().write_all(b"220 test\r\n").await.unwrap();
            let mut data = false;
            loop {
                let mut line = String::new();
                if c.read_line(&mut line).await.unwrap() == 0 {
                    break;
                }
                let l = line.trim_end().to_string();
                if data {
                    if l == "." {
                        data = false;
                        c.get_mut().write_all(b"250 queued\r\n").await.unwrap();
                    }
                    log.push(l);
                    continue;
                }
                let r: &[u8] = match l.split(' ').next().unwrap() {
                    "EHLO" => b"250-test\r\n250 AUTH PLAIN LOGIN\r\n",
                    "AUTH" => b"235 ok\r\n",
                    "MAIL" | "RCPT" => b"250 ok\r\n",
                    "DATA" => {
                        data = true;
                        b"354 go\r\n"
                    }
                    "QUIT" => {
                        log.push(l);
                        c.get_mut().write_all(b"221 bye\r\n").await.unwrap();
                        break;
                    }
                    _ => b"500 what\r\n",
                };
                log.push(l);
                c.get_mut().write_all(r).await.unwrap();
            }
            log
        });
        let mut s = settings();
        s.port = port;
        let m = Mail {
            subject: "Hi".into(),
            body: "line\n.dot\n".into(),
        };
        send(&s, &m).await.unwrap();
        let log = server.await.unwrap();
        assert!(log.iter().any(|l| l == "AUTH PLAIN AHUAcA=="));
        assert!(log.iter().any(|l| l == "RCPT TO:<a@example.com>"));
        assert!(log.iter().any(|l| l == "Subject: Hi"));
        assert!(log.iter().any(|l| l == "..dot"));
        assert_eq!(log.last().unwrap(), "QUIT");
    }
}
