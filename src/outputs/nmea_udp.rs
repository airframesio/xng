//! NMEA-over-UDP output: AIVDM sentences pushed as datagrams to one target
//! per task — the fire-and-forget transport AIS aggregators/plotters expect
//! alongside the pull-style TCP server. Several targets (`--nmea-udp a,b`,
//! `nmea-udp = [..]`) each get their own task and every sentence. Names
//! are looked up when the output starts and every few minutes, not per
//! sentence (later lookups run in the background while sentences keep
//! going to the known address), and a target that keeps failing warns once
//! a minute.
//! Optionally prefixes each sentence with an NMEA tag-block
//! (`\s:<station>,c:<unix_ts>*HH\`).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::broadcast;
use xng_types::{Message, MessageBody};

/// How long a looked-up address is used before the name is looked up again
/// (aggregators move hosts now and then).
const RESOLVE_EVERY: Duration = Duration::from_secs(600);
/// After a failed lookup or send, wait this long before looking up again.
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// At most one warning per target this often; the rest are counted.
const WARN_EVERY: Duration = Duration::from_secs(60);

pub async fn run(
    mut rx: broadcast::Receiver<Arc<Message>>,
    target: String,
    tag_blocks: bool,
) -> std::io::Result<()> {
    tracing::info!("NMEA UDP output to {target}");
    let mut dest = Target::new(target);
    dest.refresh().await;
    let mut sent: u64 = 0;
    loop {
        match rx.recv().await {
            Ok(msg) => {
                let MessageBody::Ais { nmea, .. } = &msg.body else { continue };
                if !msg.decode.crc_ok {
                    continue;
                }
                let prefix = tag_blocks
                    .then(|| {
                        xng_mode_ais::nmea::tag_block(
                            msg.source.station.ident.as_str(),
                            msg.timestamp.timestamp(),
                        )
                    })
                    .unwrap_or_default();
                for sentence in nmea {
                    let line = format!("{prefix}{sentence}\r\n");
                    if dest.send(line.as_bytes()).await {
                        sent += 1;
                    }
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => break,
        }
    }
    tracing::info!("nmea udp output to {}: {sent} sentences sent", dest.name);
    Ok(())
}

/// One target: its name is looked up when the output starts, every
/// [`RESOLVE_EVERY`] and after a failed send, never per sentence. The
/// socket is bound in the address's family, so IPv6 targets work too.
struct Target {
    name: String,
    socket: Option<(UdpSocket, SocketAddr)>,
    resolved_at: Option<Instant>,
    retry_at: Option<Instant>,
    /// A lookup running in the background; sentences keep going to the
    /// address already known until it ends.
    lookup: Option<tokio::task::JoinHandle<std::io::Result<SocketAddr>>>,
    /// Lookups and sends warn separately: a send that works on the address
    /// already known doesn't mean the lookup works again.
    lookup_warn: Quiet,
    send_warn: Quiet,
}

impl Target {
    fn new(name: String) -> Self {
        Self {
            name,
            socket: None,
            resolved_at: None,
            retry_at: None,
            lookup: None,
            lookup_warn: Quiet::default(),
            send_warn: Quiet::default(),
        }
    }

    /// Whether to look the name up again at `now`.
    fn due(&self, now: Instant) -> bool {
        if self.retry_at.is_some_and(|t| now < t) {
            return false;
        }
        self.socket.is_none()
            || self.retry_at.is_some()
            || self.resolved_at.is_none_or(|t| now.duration_since(t) >= RESOLVE_EVERY)
    }

    /// Look the name up and wait for it (when the output starts).
    async fn refresh(&mut self) {
        let found = resolve(&self.name).await;
        self.apply(found).await;
    }

    /// Use a lookup's answer. Times are taken after the lookup ended, so a
    /// slow lookup still waits [`RETRY_AFTER`] before the next one.
    async fn apply(&mut self, found: std::io::Result<SocketAddr>) {
        let addr = match found {
            Ok(addr) => addr,
            // A failed lookup keeps the address it had, if any.
            Err(e) => {
                let msg = format!("nmea udp to {}: lookup failed: {e}", self.name);
                self.backoff(Instant::now());
                if let Some(line) = self.lookup_warn.note(Instant::now(), msg) {
                    tracing::warn!("{line}");
                }
                return;
            }
        };
        let same_family = self.socket.as_ref().is_some_and(|(_, a)| a.is_ipv6() == addr.is_ipv6());
        if same_family {
            if let Some((_, a)) = self.socket.as_mut() {
                *a = addr;
            }
        } else {
            match UdpSocket::bind(bind_addr(&addr)).await {
                Ok(sock) => self.socket = Some((sock, addr)),
                Err(e) => {
                    let msg = format!("nmea udp to {}: no socket for {addr}: {e}", self.name);
                    self.backoff(Instant::now());
                    if let Some(line) = self.lookup_warn.note(Instant::now(), msg) {
                        tracing::warn!("{line}");
                    }
                    return;
                }
            }
        }
        if self.lookup_warn.recover() {
            tracing::info!("nmea udp to {}: found {addr} again", self.name);
        }
        self.resolved_at = Some(Instant::now());
        self.retry_at = None;
    }

    /// Start a lookup in the background when one is due, and use the answer
    /// of one that has ended. A system lookup can take many seconds to
    /// fail, and waiting for it would leave this target's receiver behind.
    async fn poll_lookup(&mut self) {
        if let Some(task) = self.lookup.take_if(|t| t.is_finished()) {
            let found = task.await.unwrap_or_else(|e| Err(std::io::Error::other(e)));
            self.apply(found).await;
        } else if self.lookup.is_none() && self.due(Instant::now()) {
            let name = self.name.clone();
            self.lookup = Some(tokio::spawn(async move { resolve(&name).await }));
        }
    }

    /// Wait [`RETRY_AFTER`] from `now` before the next lookup. Failures
    /// while waiting don't push it further out.
    fn backoff(&mut self, now: Instant) {
        if self.retry_at.is_none_or(|t| now >= t) {
            self.retry_at = Some(now + RETRY_AFTER);
        }
    }

    async fn send(&mut self, line: &[u8]) -> bool {
        self.poll_lookup().await;
        let Some((sock, addr)) = &self.socket else { return false };
        let addr = *addr;
        match sock.send_to(line, addr).await {
            Ok(_) => {
                if self.send_warn.recover() {
                    tracing::info!("nmea udp to {} ({addr}) is sending again", self.name);
                }
                true
            }
            Err(e) => {
                let now = Instant::now();
                self.backoff(now);
                let msg = format!("nmea udp send to {} ({addr}) failed: {e}", self.name);
                if let Some(line) = self.send_warn.note(now, msg) {
                    tracing::warn!("{line}");
                }
                false
            }
        }
    }
}

async fn resolve(name: &str) -> std::io::Result<SocketAddr> {
    tokio::net::lookup_host(name)
        .await?
        .next()
        .ok_or_else(|| std::io::Error::other("no address"))
}

/// The local address to bind for sending to `to`.
fn bind_addr(to: &SocketAddr) -> &'static str {
    if to.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" }
}

/// Rate limit for one target's warnings: the first one is logged, then at
/// most one per [`WARN_EVERY`] with the count of those left out.
#[derive(Default)]
struct Quiet {
    last: Option<Instant>,
    skipped: u64,
    failing: bool,
}

impl Quiet {
    fn note(&mut self, now: Instant, msg: String) -> Option<String> {
        self.failing = true;
        if self.last.is_some_and(|t| now.duration_since(t) < WARN_EVERY) {
            self.skipped += 1;
            return None;
        }
        self.last = Some(now);
        let skipped = std::mem::take(&mut self.skipped);
        Some(if skipped > 0 { format!("{msg} ({skipped} more since the last warning)") } else { msg })
    }

    /// A success after failures: true once, so the recovery is logged.
    fn recover(&mut self) -> bool {
        let was = self.failing;
        *self = Self::default();
        was
    }
}

/// `HOST:PORT` for `--nmea-udp` and `nmea-udp`, checked without resolving the
/// name. Blank entries (`a:1,`) are allowed and dropped by [`targets`].
pub fn check_target(t: &str) -> Result<String, String> {
    let t = t.trim();
    if t.is_empty() {
        return Ok(String::new());
    }
    crate::outputs::beast_in::check_addr(t)
}

/// A comma-separated target list as typed in the desktop app: each target
/// checked like `--nmea-udp`, blanks dropped.
pub fn parse_list(text: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for t in text.split(',') {
        let t = check_target(t)?;
        if !t.is_empty() {
            out.push(t);
        }
    }
    Ok(out)
}

/// The targets to send to: trimmed (`--nmea-udp "a, b"` leaves a space
/// before `b`), blanks dropped, and each target once, so no network gets
/// every sentence twice.
pub fn targets(list: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in list.iter().map(|t| t.trim()).filter(|t| !t.is_empty()) {
        if !out.iter().any(|o| o == t) {
            out.push(t.to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_types::{
        AppInfo, DecodeQuality, Mode, Provenance, SignalQuality, StationIdentity,
    };

    fn ais_msg(sentence: &str) -> Message {
        Message {
            mode: Mode::Ais,
            timestamp: chrono::DateTime::from_timestamp(1_577_836_800, 0).unwrap(),
            frequency_hz: 161_975_000,
            signal: SignalQuality::default(),
            decode: DecodeQuality { crc_ok: true, fec_corrected: None, errors: None },
            body: MessageBody::Ais {
                nmea: vec![sentence.to_string()],
                msg_type: Some(1),
                mmsi: Some(123_456_789),
                details: None,
            },
            raw: None,
            source: Provenance {
                station: StationIdentity::new("XX-TEST"),
                app: AppInfo::xng(),
                sdr: None,
                channel: None,
            },
        }
    }

    // The sink pushes each AIVDM sentence as a datagram; with tag_blocks on,
    // the published station id + timestamp prefix it. Round-trips over a real
    // loopback socket so the transport + prefixing are both exercised.
    #[tokio::test]
    async fn pushes_sentence_with_tag_block() {
        let listener = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = listener.local_addr().unwrap().to_string();
        let (tx, rx) = broadcast::channel(8);
        tokio::spawn(super::run(rx, target, true));
        // Give the sink a moment to subscribe before publishing.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        tx.send(Arc::new(ais_msg("!AIVDM,1,1,,A,15M,0*7B"))).unwrap();

        let mut buf = [0u8; 256];
        let n = tokio::time::timeout(std::time::Duration::from_secs(2), listener.recv(&mut buf))
            .await
            .expect("datagram within 2s")
            .unwrap();
        let got = std::str::from_utf8(&buf[..n]).unwrap();
        assert!(got.starts_with("\\s:XX-TEST,c:1577836800*"), "{got:?}");
        assert!(got.contains("!AIVDM,1,1,,A,15M,0*7B"), "{got:?}");
        assert!(got.ends_with("\r\n"), "{got:?}");
    }

    #[test]
    fn warnings_are_rate_limited_and_recovery_is_logged_once() {
        let t0 = Instant::now();
        let mut q = Quiet::default();
        assert_eq!(q.note(t0, "x".into()).as_deref(), Some("x"));
        assert_eq!(q.note(t0 + Duration::from_secs(1), "x".into()), None);
        assert_eq!(q.note(t0 + Duration::from_secs(2), "x".into()), None);
        assert_eq!(
            q.note(t0 + WARN_EVERY, "x".into()).as_deref(),
            Some("x (2 more since the last warning)")
        );
        assert!(q.recover(), "first success after failures");
        assert!(!q.recover(), "only once");
    }

    #[test]
    fn names_are_looked_up_again_only_when_due() {
        let t0 = Instant::now();
        let mut t = Target::new("h:1".into());
        assert!(t.due(t0), "never looked up");
        t.resolved_at = Some(t0);
        t.retry_at = Some(t0 + RETRY_AFTER);
        assert!(!t.due(t0 + Duration::from_secs(1)), "waits after a failure");
        t.backoff(t0 + Duration::from_secs(5));
        assert!(t.due(t0 + RETRY_AFTER), "then tries again, however many sends failed meanwhile");
    }

    #[tokio::test]
    async fn a_good_target_is_looked_up_once_and_kept() {
        let listener = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut t = Target::new(listener.local_addr().unwrap().to_string());
        t.refresh().await;
        let t0 = t.resolved_at.expect("looked up");
        assert_eq!(t.socket.as_ref().map(|(_, a)| *a), Some(listener.local_addr().unwrap()));
        assert!(!t.due(t0 + Duration::from_secs(1)), "no lookup per sentence");
        assert!(t.due(t0 + RESOLVE_EVERY), "looked up again later");
        assert!(t.send(b"!AIVDM\r\n").await);
    }

    #[tokio::test]
    async fn a_failed_lookup_waits_from_when_it_ended_and_keeps_the_address() {
        let listener = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut t = Target::new("no-such-host.invalid:10110".into());
        let known = listener.local_addr().unwrap();
        t.socket = Some((UdpSocket::bind("0.0.0.0:0").await.unwrap(), known));
        let before = Instant::now();
        t.refresh().await;
        let retry = t.retry_at.expect("waits before the next lookup");
        assert!(retry >= before + RETRY_AFTER, "measured from the end of the lookup");
        assert_eq!(t.socket.as_ref().map(|(_, a)| *a), Some(known), "old address kept");
        assert!(t.send(b"!AIVDM\r\n").await, "still sends to it");
        assert!(t.lookup_warn.failing, "a working send doesn't clear the lookup warning");
    }

    // A lookup that is due runs in the background: the sentence still goes
    // to the address already known, without waiting for it.
    #[tokio::test]
    async fn a_due_lookup_does_not_hold_up_sending() {
        let listener = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let known = listener.local_addr().unwrap();
        let mut t = Target::new(known.to_string());
        t.socket = Some((UdpSocket::bind("0.0.0.0:0").await.unwrap(), known));
        t.resolved_at = Some(Instant::now() - RESOLVE_EVERY);
        assert!(t.send(b"!AIVDM\r\n").await, "sent to the known address");
        assert!(t.lookup.is_some(), "lookup started in the background");
        let mut buf = [0u8; 64];
        let n = tokio::time::timeout(Duration::from_secs(2), listener.recv(&mut buf)).await.unwrap().unwrap();
        assert_eq!(&buf[..n], b"!AIVDM\r\n");
        // Once it ends, the next send uses its answer.
        while !t.lookup.as_ref().unwrap().is_finished() {
            tokio::task::yield_now().await;
        }
        let before = t.resolved_at.unwrap();
        assert!(t.send(b"!AIVDM\r\n").await);
        assert!(t.lookup.is_none());
        assert!(t.resolved_at.unwrap() > before, "answer used");
    }

    #[test]
    fn the_desktop_list_is_checked_like_the_flag() {
        assert_eq!(
            parse_list("5.9.207.224:10412, data.aishub.net:2345,").unwrap(),
            vec!["5.9.207.224:10412".to_string(), "data.aishub.net:2345".into()]
        );
        assert!(parse_list("data.aishub.net").is_err(), "no port");
        assert!(parse_list("a:1,b:0").is_err(), "port 0");
    }

    #[test]
    fn ipv6_targets_get_an_ipv6_socket() {
        assert_eq!(bind_addr(&"[2001:db8::1]:10110".parse().unwrap()), "[::]:0");
        assert_eq!(bind_addr(&"192.0.2.1:10110".parse().unwrap()), "0.0.0.0:0");
    }

    #[test]
    fn targets_are_checked_without_a_lookup() {
        assert_eq!(check_target(" data.aishub.net:2345").unwrap(), "data.aishub.net:2345");
        assert_eq!(check_target("[2001:db8::1]:10110").unwrap(), "[2001:db8::1]:10110");
        assert_eq!(check_target("").unwrap(), "", "a trailing comma is fine");
        assert!(check_target("data.aishub.net").is_err(), "no port");
        assert!(check_target("host:0").is_err());
    }

    #[test]
    fn targets_are_trimmed_and_listed_once() {
        let list = ["a:1".to_string(), " b:2".into(), "".into(), "  ".into(), "a:1".into()];
        assert_eq!(super::targets(&list), vec!["a:1".to_string(), "b:2".into()]);
    }

    // Several networks: the runtime starts one sink per target, each on its
    // own bus subscription, so every target gets every sentence.
    #[tokio::test]
    async fn every_target_gets_every_sentence() {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (tx, _keep) = broadcast::channel(8);
        for target in [a.local_addr().unwrap().to_string(), b.local_addr().unwrap().to_string()] {
            tokio::spawn(super::run(tx.subscribe(), target, false));
        }
        // Both receivers subscribed before the tasks were spawned, so the
        // sentence is already queued for each; no wait needed.
        tx.send(Arc::new(ais_msg("!AIVDM,1,1,,A,15M,0*7B"))).unwrap();
        for sock in [&a, &b] {
            let mut buf = [0u8; 256];
            let n = tokio::time::timeout(std::time::Duration::from_secs(2), sock.recv(&mut buf))
                .await
                .expect("datagram within 2s")
                .unwrap();
            assert_eq!(std::str::from_utf8(&buf[..n]).unwrap(), "!AIVDM,1,1,,A,15M,0*7B\r\n");
        }
    }
}
