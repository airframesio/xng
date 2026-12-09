//! Horus UDP payload summaries to any host: the packets radiosonde_auto_rx
//! broadcasts for Chasemapper, OziMux and other chase tools (one JSON
//! `PAYLOAD_SUMMARY` per frame with a position; Chasemapper listens on UDP
//! 55672 or 55673).
//!
//! ```toml
//! [outputs.sonde.udp]
//! targets = ["255.255.255.255:55673", "192.168.1.20:55672"]
//! ```

use std::net::SocketAddr;
use std::sync::Arc;

use serde::Deserialize;
use tokio::net::UdpSocket;
use tokio::sync::broadcast;
use xng_types::Message;

use crate::outputs::sonde_summary::format_payload_summary;

/// `[outputs.sonde.udp]`.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct UdpToml {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// `host:port` targets; a broadcast address works (default the local
    /// broadcast on 55673, like auto_rx).
    #[serde(default)]
    pub targets: Vec<String>,
    /// Sent as `station` (default the sonde callsign, else "xng").
    pub station: Option<String>,
}

fn yes() -> bool {
    true
}

impl UdpToml {
    pub fn targets(&self) -> Vec<String> {
        if self.targets.is_empty() {
            vec!["255.255.255.255:55673".into()]
        } else {
            self.targets.clone()
        }
    }
}

async fn resolve(targets: &[String]) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for t in targets {
        match tokio::net::lookup_host(t).await {
            Ok(mut a) => match a.find(|a| a.is_ipv4()) {
                Some(a) => out.push(a),
                None => tracing::warn!("sonde udp: {t} has no IPv4 address"),
            },
            Err(e) => tracing::warn!("sonde udp: {t}: {e}"),
        }
    }
    out
}

pub async fn run(mut rx: broadcast::Receiver<Arc<Message>>, targets: Vec<String>, station: String) {
    let sock = match UdpSocket::bind("0.0.0.0:0").await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("sonde udp: {e}");
            return;
        }
    };
    let _ = sock.set_broadcast(true);
    let mut addrs = resolve(&targets).await;
    let mut resolved_at = tokio::time::Instant::now();
    tracing::info!("sonde udp: payload summaries to {}", targets.join(", "));
    loop {
        let m = match rx.recv().await {
            Ok(m) => m,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => return,
        };
        let Some(v) = format_payload_summary(&m, &station) else {
            continue;
        };
        // Host names can move (DHCP); look them up again every 10 minutes.
        if resolved_at.elapsed().as_secs() >= 600 {
            addrs = resolve(&targets).await;
            resolved_at = tokio::time::Instant::now();
        }
        let bytes = v.to_string();
        for a in &addrs {
            if let Err(e) = sock.send_to(bytes.as_bytes(), a).await {
                tracing::debug!("sonde udp: {a}: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_target_is_broadcast() {
        let t: UdpToml = toml::from_str("").unwrap();
        assert!(t.enabled);
        assert_eq!(t.targets(), vec!["255.255.255.255:55673".to_string()]);
    }
}
