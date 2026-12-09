//! Antenna rotator control through hamlib's `rotctld` (TCP, `P az el`), like
//! auto_rx's rotator option: point at the sonde heard most recently, move only
//! when it has drifted past a threshold, and go home when nothing has been
//! heard for a while.
//!
//! ```toml
//! [outputs.sonde.rotator]
//! host = "127.0.0.1:4533"
//! threshold-deg = 5
//! home = [0, 0]          # azimuth, elevation
//! home-after-s = 120
//! ```

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::broadcast;
use xng_types::Message;

use super::frame::SondeFrame;
use super::tracker::look;

/// `[outputs.sonde.rotator]`.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct RotatorToml {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// rotctld address (default `127.0.0.1:4533`).
    pub host: Option<String>,
    /// Least change worth moving for (default 5 degrees).
    pub threshold_deg: Option<f64>,
    /// Fewest seconds between moves (default 10).
    pub update_interval_s: Option<u64>,
    /// Where to park, `[azimuth, elevation]` (default `[0, 0]`).
    pub home: Option<[f64; 2]>,
    /// Park after this long without a sonde (default 120 s, 0 = never).
    pub home_after_s: Option<u64>,
    /// Lowest elevation to command (default 0: below the horizon points level).
    pub min_elevation_deg: Option<f64>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone)]
pub struct RotatorSettings {
    pub host: String,
    pub threshold: f64,
    pub interval: Duration,
    pub home: [f64; 2],
    pub home_after: Option<Duration>,
    pub min_elevation: f64,
    pub station: [f64; 3],
}

impl RotatorToml {
    pub fn settings(&self, station: Option<[f64; 3]>) -> Result<Option<RotatorSettings>, String> {
        if !self.enabled {
            return Ok(None);
        }
        let station = station.ok_or(
            "[outputs.sonde.rotator] needs the station position ([outputs.sonde] position)",
        )?;
        Ok(Some(RotatorSettings {
            host: self.host.clone().unwrap_or_else(|| "127.0.0.1:4533".into()),
            threshold: self.threshold_deg.unwrap_or(5.0).max(0.5),
            interval: Duration::from_secs(self.update_interval_s.unwrap_or(10).max(1)),
            home: self.home.unwrap_or([0.0, 0.0]),
            home_after: match self.home_after_s.unwrap_or(120) {
                0 => None,
                s => Some(Duration::from_secs(s)),
            },
            min_elevation: self.min_elevation_deg.unwrap_or(0.0),
            station,
        }))
    }
}

/// Angular change between two pointings, degrees (azimuth wraps).
fn moved(a: [f64; 2], b: [f64; 2]) -> f64 {
    let daz = ((a[0] - b[0] + 540.0) % 360.0 - 180.0).abs();
    daz.max((a[1] - b[1]).abs())
}

/// The `P` command for a pointing.
pub fn command(az: f64, el: f64) -> String {
    format!(
        "P {:.1} {:.1}\n",
        (az % 360.0 + 360.0) % 360.0,
        el.clamp(0.0, 90.0)
    )
}

async fn send(host: &str, az: f64, el: f64) -> std::io::Result<()> {
    let mut s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(host))
        .await
        .map_err(std::io::Error::other)??;
    s.write_all(command(az, el).as_bytes()).await?;
    let mut line = String::new();
    let mut r = BufReader::new(&mut s);
    tokio::time::timeout(Duration::from_secs(5), r.read_line(&mut line))
        .await
        .map_err(std::io::Error::other)??;
    if line.trim() != "RPRT 0" {
        return Err(std::io::Error::other(format!("rotctld: {}", line.trim())));
    }
    Ok(())
}

pub async fn run(mut rx: broadcast::Receiver<Arc<Message>>, s: RotatorSettings) {
    tracing::info!("rotator: rotctld at {}", s.host);
    let mut target: Option<(String, tokio::time::Instant)> = None;
    let mut pointed: Option<[f64; 2]> = None;
    let mut last_move = tokio::time::Instant::now() - s.interval;
    let mut park = tokio::time::interval(Duration::from_secs(5));
    loop {
        let want = tokio::select! {
            m = rx.recv() => match m {
                Ok(m) => {
                    let Some(f) = SondeFrame::from_message(&m) else { continue };
                    let now = tokio::time::Instant::now();
                    // Stay on one sonde while it is heard; switch after 30 s of silence.
                    let keep = target.as_ref().is_some_and(|(serial, at)| *serial != f.serial && now.duration_since(*at) < Duration::from_secs(30));
                    if keep {
                        continue;
                    }
                    target = Some((f.serial.clone(), now));
                    let (_, az, el) = look(s.station, f.lat, f.lon, f.alt);
                    [az, el.max(s.min_elevation)]
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            },
            _ = park.tick() => {
                let quiet = target.as_ref().is_none_or(|(_, at)| s.home_after.is_some_and(|h| at.elapsed() >= h));
                if !quiet || s.home_after.is_none() || pointed == Some(s.home) {
                    continue;
                }
                target = None;
                s.home
            }
        };
        let due = last_move.elapsed() >= s.interval || want == s.home;
        if !due || pointed.is_some_and(|p| moved(p, want) < s.threshold) {
            continue;
        }
        match send(&s.host, want[0], want[1]).await {
            Ok(()) => {
                tracing::debug!("rotator: az {:.1} el {:.1}", want[0], want[1]);
                pointed = Some(want);
                last_move = tokio::time::Instant::now();
            }
            Err(e) => {
                tracing::warn!("rotator: {}: {e}", s.host);
                last_move = tokio::time::Instant::now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn azimuth_wraps() {
        assert!((moved([359.0, 10.0], [1.0, 10.0]) - 2.0).abs() < 1e-9);
        assert_eq!(command(-10.0, 95.0), "P 350.0 90.0\n");
    }

    #[tokio::test]
    async fn talks_rotctld() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let server = tokio::spawn(async move {
            let (mut c, _) = l.accept().await.unwrap();
            let mut line = String::new();
            BufReader::new(&mut c).read_line(&mut line).await.unwrap();
            c.write_all(b"RPRT 0\n").await.unwrap();
            line
        });
        send(&addr, 123.4, 5.6).await.unwrap();
        assert_eq!(server.await.unwrap(), "P 123.4 5.6\n");
    }
}
