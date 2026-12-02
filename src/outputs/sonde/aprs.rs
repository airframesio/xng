//! APRS-IS uploads: each sonde in the air as an APRS object (balloon
//! symbol) and, optionally, the station as a position beacon. Packets go
//! over a verified APRS-IS login (callsign + passcode), rate-limited per
//! sonde.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::broadcast;
use xng_types::Message;

use super::frame::SondeFrame;
use super::AprsSettings;

/// APRS destination ("tocall") for xng packets, in the experimental `APZ`
/// range until xng has a registered one.
pub const TOCALL: &str = "APZXNG";
pub const DEFAULT_SERVER: &str = "rotate.aprs2.net:14580";

/// The APRS-IS passcode for a callsign (the SSID is ignored).
pub fn passcode(callsign: &str) -> u16 {
    let base: Vec<u8> = callsign.split('-').next().unwrap_or("").to_ascii_uppercase().bytes().collect();
    let mut hash: u16 = 0x73e2;
    for pair in base.chunks(2) {
        hash ^= (pair[0] as u16) << 8;
        if let Some(&b) = pair.get(1) {
            hash ^= b as u16;
        }
    }
    hash & 0x7fff
}

/// Callsigns that can never log in with a passcode.
pub fn usable_callsign(c: &str) -> bool {
    // APRS-IS takes CALL or CALL-SSID, the SSID one or two letters or digits.
    let c = c.to_ascii_uppercase();
    let (base, ssid) = c.split_once('-').unwrap_or((&c, "A"));
    (3..=6).contains(&base.len())
        && (1..=2).contains(&ssid.len())
        && ssid.chars().all(|ch| ch.is_ascii_alphanumeric())
        && base.chars().all(|ch| ch.is_ascii_alphanumeric())
        && base.chars().any(|ch| ch.is_ascii_digit())
        && !matches!(base, "N0CALL" | "NOCALL" | "MYCALL" | "CHANGE")
}

fn lat_str(lat: f64) -> String {
    let h = if lat < 0.0 { 'S' } else { 'N' };
    let a = lat.abs().min(89.99999);
    let deg = a.trunc();
    let min = (a - deg) * 60.0;
    format!("{:02}{:05.2}{h}", deg as u32, min.min(59.99))
}

fn lon_str(lon: f64) -> String {
    let h = if lon < 0.0 { 'W' } else { 'E' };
    let a = lon.abs().min(179.99999);
    let deg = a.trunc();
    let min = (a - deg) * 60.0;
    format!("{:03}{:05.2}{h}", deg as u32, min.min(59.99))
}

/// The object name for a sonde: its serial, at most nine characters.
fn object_name(serial: &str) -> String {
    let s: String = serial.chars().filter(|c| c.is_ascii_graphic() && *c != '*' && *c != '_').collect();
    let s = if s.len() > 9 { s[s.len() - 9..].to_string() } else { s };
    format!("{s:<9}")
}

/// An APRS object report for a sonde frame.
pub fn object_packet(callsign: &str, f: &SondeFrame, comment: &str) -> String {
    let course = f.heading.map(|h| ((h.round() as i64).rem_euclid(360)) as u16).map(|c| if c == 0 { 360 } else { c }).unwrap_or(0);
    let speed_kn = f.vel_h.map(|v| (v * 1.943_844).round().clamp(0.0, 999.0) as u16).unwrap_or(0);
    let alt_ft = (f.alt * 3.280_84).round().clamp(-99_999.0, 999_999.0) as i64;
    let mut info = format!(
        ";{}*{}h{}/{}O{:03}/{:03}/A={:06}",
        object_name(&f.serial),
        f.time.format("%H%M%S"),
        lat_str(f.lat),
        lon_str(f.lon),
        course,
        speed_kn,
        alt_ft
    );
    if let Some(v) = f.vel_v {
        info.push_str(&format!(" Clb={v:.1}m/s"));
    }
    if let Some(t) = f.temp {
        info.push_str(&format!(" t={t:.1}C"));
    }
    if let Some(h) = f.humidity {
        info.push_str(&format!(" h={h:.0}%"));
    }
    if let Some(p) = f.pressure {
        info.push_str(&format!(" p={p:.1}hPa"));
    }
    info.push_str(&format!(" {:.3}MHz Type={}", f.freq_mhz, f.model()));
    if !comment.is_empty() {
        info.push(' ');
        info.push_str(comment);
    }
    format!("{callsign}>{TOCALL},TCPIP*:{info}")
}

/// A station position beacon (dish antenna symbol).
pub fn beacon_packet(callsign: &str, pos: [f64; 3], comment: &str) -> String {
    let alt_ft = (pos[2] * 3.280_84).round() as i64;
    format!("{callsign}>{TOCALL},TCPIP*:!{}/{}`/A={alt_ft:06} {comment}", lat_str(pos[0]), lon_str(pos[1]))
}

async fn connect(s: &AprsSettings) -> std::io::Result<(BufReader<tokio::net::tcp::OwnedReadHalf>, tokio::net::tcp::OwnedWriteHalf)> {
    let sock = tokio::time::timeout(Duration::from_secs(15), TcpStream::connect(&s.server))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "connect timed out"))??;
    let (r, mut w) = sock.into_split();
    let mut r = BufReader::new(r);
    let login = format!("user {} pass {} vers xng {}\r\n", s.callsign, s.passcode, env!("CARGO_PKG_VERSION"));
    w.write_all(login.as_bytes()).await?;
    // The server answers `# logresp CALL verified, ...`.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut line = String::new();
    loop {
        line.clear();
        let n = tokio::time::timeout_at(deadline, r.read_line(&mut line))
            .await
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "no login answer"))??;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "server closed"));
        }
        if line.starts_with("# logresp") {
            if line.contains(" unverified") {
                return Err(std::io::Error::other(format!("login not verified (check the passcode): {}", line.trim())));
            }
            return Ok((r, w));
        }
    }
}

/// Send sonde objects and station beacons until the bus closes.
pub async fn run(mut rx: broadcast::Receiver<Arc<Message>>, s: AprsSettings) {
    tracing::info!("aprs: sending sondes as {} to {}", s.callsign, s.server);
    let mut last_sent: HashMap<String, DateTime<Utc>> = HashMap::new();
    let mut backoff = Duration::from_secs(5);
    'outer: loop {
        let (mut reader, mut writer) = match connect(&s).await {
            Ok(c) => {
                tracing::info!("aprs: logged in to {}", s.server);
                backoff = Duration::from_secs(5);
                c
            }
            Err(e) => {
                tracing::warn!("aprs: {}: {e}; retrying in {} s", s.server, backoff.as_secs());
                // Keep draining the bus while waiting so it doesn't lag.
                let until = tokio::time::Instant::now() + backoff;
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep_until(until) => break,
                        m = rx.recv() => if let Err(broadcast::error::RecvError::Closed) = m { break 'outer },
                    }
                }
                backoff = (backoff * 2).min(Duration::from_secs(300));
                continue;
            }
        };
        let mut beacon = tokio::time::interval(s.beacon_interval);
        let mut keepalive = tokio::time::interval(Duration::from_secs(120));
        keepalive.tick().await;
        let mut line = String::new();
        loop {
            let mut packet = None;
            tokio::select! {
                m = rx.recv() => match m {
                    Ok(m) => {
                        let Some(f) = SondeFrame::from_message(&m) else { continue };
                        if f.encrypted || f.local_id {
                            continue;
                        }
                        let due = last_sent.get(&f.serial).is_none_or(|t| (f.received - *t).num_seconds() >= s.object_interval.as_secs() as i64);
                        if due {
                            last_sent.insert(f.serial.clone(), f.received);
                            packet = Some(object_packet(&s.callsign, &f, &s.comment));
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break 'outer,
                },
                _ = beacon.tick(), if s.beacon && s.position.is_some() => {
                    packet = Some(beacon_packet(&s.callsign, s.position.unwrap_or_default(), "xng radiosonde receiver"));
                }
                _ = keepalive.tick() => {
                    packet = Some("# xng keepalive".to_string());
                }
                r = reader.read_line(&mut line) => {
                    match r {
                        Ok(0) | Err(_) => {
                            tracing::warn!("aprs: connection to {} closed", s.server);
                            break;
                        }
                        Ok(_) => line.clear(),
                    }
                }
            }
            if let Some(p) = packet {
                tracing::debug!("aprs: {p}");
                if let Err(e) = writer.write_all(format!("{p}\r\n").as_bytes()).await {
                    tracing::warn!("aprs: send failed: {e}");
                    break;
                }
            }
        }
        tokio::time::sleep(backoff).await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::frame::tests::msg;
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn passcodes() {
        // Reference values from the published APRS-IS passcode algorithm.
        assert_eq!(passcode("N0CALL"), 13023);
        assert_eq!(passcode("n0call-11"), 13023);
    }

    #[test]
    fn callsign_checks() {
        assert!(usable_callsign("KE7ABC-11"));
        assert!(!usable_callsign("N0CALL"));
        assert!(!usable_callsign("STATION"));
        assert!(!usable_callsign(""));
        assert!(!usable_callsign("KE7ABC-123"));
        assert!(!usable_callsign("KE7ABC-"));
        assert!(usable_callsign("ke7abc"));
    }

    #[test]
    fn object_packet_layout() {
        let t = Utc.with_ymd_and_hms(2026, 12, 2, 7, 5, 9).unwrap();
        let f = SondeFrame::from_message(&msg("S1234567", t, 47.5125, -122.25, 10_000.0, 5.25)).unwrap();
        let p = object_packet("KE7ABC-11", &f, "");
        assert_eq!(
            p,
            "KE7ABC-11>APZXNG,TCPIP*:;S1234567 *070509h4730.75N/12215.00WO090/010/A=032808 Clb=5.2m/s t=-50.0C h=60% 403.000MHz Type=RS41"
        );
        let b = beacon_packet("KE7ABC-11", [-33.5, 151.25, 30.0], "rx");
        assert_eq!(b, "KE7ABC-11>APZXNG,TCPIP*:!3330.00S/15115.00E`/A=000098 rx");
    }

    #[test]
    fn long_serials_keep_their_end() {
        assert_eq!(object_name("IMET-ABCDEF12"), "-ABCDEF12");
        assert_eq!(object_name("S1"), "S1       ");
    }
}
