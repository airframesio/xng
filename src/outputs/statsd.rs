//! StatsD counters over UDP (`--statsd HOST:PORT`).
//!
//! HFDL link counters, under the names dumphfdl gives them so dashboards
//! built for it keep working: `<prefix>.channels.<Hz>.frames.good`,
//! `...lpdus.processed`, `...demod.preamble.M1_found`, the
//! `...noise_floor` gauge and the rest of `xng_mode_hfdl::stats::COUNTERS`.
//! The prefix is `xng.hfdl[.<station>]` unless `--statsd-prefix` sets one
//! (dumphfdl's is `dumphfdl[.<station>]`).
//!
//! Sending is fire and forget: a datagram that cannot be sent is dropped.

use std::collections::HashSet;
use std::net::{ToSocketAddrs, UdpSocket};
use std::sync::Mutex;

use xng_mode_hfdl::stats::{Stat, COUNTERS};

/// The default prefix for a station ident (or none).
pub fn default_prefix(station: Option<&str>) -> String {
    match station {
        Some(s) if !s.is_empty() => format!("xng.hfdl.{s}"),
        _ => "xng.hfdl".to_string(),
    }
}

/// One update as a StatsD line.
pub fn line(prefix: &str, stat: Stat) -> String {
    match stat {
        Stat::Count { freq_hz, name } => format!("{prefix}.channels.{freq_hz}.{name}:1|c"),
        Stat::Gauge {
            freq_hz,
            name,
            value,
        } => format!("{prefix}.channels.{freq_hz}.{name}:{value}|g"),
    }
}

/// Every counter of a channel at zero, so a dashboard shows it before the
/// first event (as dumphfdl does at start).
pub fn zero_lines(prefix: &str, freq_hz: u32) -> Vec<String> {
    COUNTERS
        .iter()
        .map(|name| format!("{prefix}.channels.{freq_hz}.{name}:0|c"))
        .collect()
}

/// Start sending HFDL link counters to `target` (`host:port`).
pub fn start(target: &str, prefix: String) -> Result<(), String> {
    let addr = target
        .to_socket_addrs()
        .map_err(|e| format!("--statsd {target}: {e}"))?
        .next()
        .ok_or_else(|| format!("--statsd {target}: no address found"))?;
    let socket = UdpSocket::bind(if addr.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    })
    .map_err(|e| format!("--statsd {target}: {e}"))?;
    // Never hold up decoding for a metric.
    socket
        .set_nonblocking(true)
        .map_err(|e| format!("--statsd {target}: {e}"))?;
    tracing::info!("statsd: HFDL link counters to {target} as {prefix}.channels.<Hz>.*");
    let seen: Mutex<HashSet<u32>> = Mutex::new(HashSet::new());
    xng_mode_hfdl::stats::set_sink(move |stat| {
        let freq = match stat {
            Stat::Count { freq_hz, .. } | Stat::Gauge { freq_hz, .. } => freq_hz,
        };
        if seen.lock().unwrap_or_else(|e| e.into_inner()).insert(freq) {
            for l in zero_lines(&prefix, freq) {
                let _ = socket.send_to(l.as_bytes(), addr);
            }
        }
        let _ = socket.send_to(line(&prefix, stat).as_bytes(), addr);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_use_dumphfdls_metric_names() {
        let p = default_prefix(Some("XX-TEST-HFDL"));
        assert_eq!(p, "xng.hfdl.XX-TEST-HFDL");
        assert_eq!(default_prefix(None), "xng.hfdl");
        assert_eq!(
            line(
                &p,
                Stat::Count {
                    freq_hz: 8_927_000,
                    name: "frames.good"
                }
            ),
            "xng.hfdl.XX-TEST-HFDL.channels.8927000.frames.good:1|c"
        );
        assert_eq!(
            line(
                "dumphfdl",
                Stat::Gauge {
                    freq_hz: 8_927_000,
                    name: "noise_floor",
                    value: 421
                }
            ),
            "dumphfdl.channels.8927000.noise_floor:421|g"
        );
        let zeros = zero_lines("dumphfdl", 8_927_000);
        assert_eq!(zeros.len(), 13);
        assert!(zeros.contains(&"dumphfdl.channels.8927000.lpdu.errors.bad_fcs:0|c".to_string()));
    }
}
