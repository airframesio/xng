//! Radiosonde band scanning for sonde sessions: settings, the scanner's
//! place in the decode loop, and the status the dashboard and Airwaves OS
//! read (`GET /api/sonde/scan`).
//!
//! A sonde session scans by default: [`xng_mode_sonde::scanner`] watches the
//! part of 400–406 MHz its capture holds and opens a decoder on every sonde
//! it finds. Channels the user listed keep their own always-on decoders;
//! channels that only came from the built-in plan are left to the scanner.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use xng_mode_sonde::scanner::{CloseReason, ScanConfig, ScanEvent, ScanStatus};

/// `[session.sonde]` in a station file, and the `--sonde-*` options.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case", deny_unknown_fields, default)]
pub struct SondeScanSettings {
    /// Scan the band and open decoders on the sondes found (default on).
    pub scan: bool,
    /// Frequencies or ranges never to open (`"403.500"`, `"401.100-401.200"`,
    /// MHz). A single frequency covers ±5 kHz.
    pub lockout: Vec<String>,
    /// Signal threshold over the noise floor (dB, default 8).
    pub threshold_db: Option<f32>,
    /// Most scanner decoders open at once (default 6).
    pub max_channels: Option<usize>,
    /// Band to watch (`"400-406"`, MHz).
    pub band: Option<String>,
    /// Set by the tuning code, not the file: the session's channels were
    /// listed by the user (kept as always-on decoders) rather than taken from
    /// the built-in plan.
    #[serde(skip)]
    pub channels_listed: bool,
}

impl Default for SondeScanSettings {
    fn default() -> Self {
        Self {
            scan: true,
            lockout: Vec::new(),
            threshold_db: None,
            max_channels: None,
            band: None,
            channels_listed: false,
        }
    }
}

/// A frequency in MHz (`403.5`) or Hz (`403500000`).
fn parse_mhz(s: &str) -> Result<u64, String> {
    crate::freq::parse_hz(s.trim()).map_err(|e| format!("'{s}': {e}"))
}

impl SondeScanSettings {
    /// The detector settings, with `pinned` the session's always-on channels.
    pub fn scan_config(&self, pinned: &[u64]) -> Result<ScanConfig, String> {
        let mut cfg = ScanConfig { pinned: pinned.to_vec(), ..ScanConfig::default() };
        if let Some(t) = self.threshold_db {
            if !(3.0..=40.0).contains(&t) {
                return Err(format!("sonde threshold-db {t} is outside 3 to 40"));
            }
            cfg.threshold_db = t;
        }
        if let Some(n) = self.max_channels {
            if n == 0 || n > 32 {
                return Err(format!("sonde max-channels {n} is outside 1 to 32"));
            }
            cfg.max_channels = n;
        }
        if let Some(b) = &self.band {
            let (lo, hi) = b.split_once('-').ok_or_else(|| format!("sonde band '{b}': use lo-hi in MHz"))?;
            let (lo, hi) = (parse_mhz(lo)?, parse_mhz(hi)?);
            if hi <= lo {
                return Err(format!("sonde band '{b}' is empty"));
            }
            cfg.band_lo_hz = lo;
            cfg.band_hi_hz = hi;
        }
        for l in &self.lockout {
            let range = match l.split_once('-') {
                Some((a, b)) => (parse_mhz(a)?, parse_mhz(b)?),
                None => {
                    let f = parse_mhz(l)?;
                    (f.saturating_sub(5_000), f + 5_000)
                }
            };
            if range.1 < range.0 {
                return Err(format!("sonde lockout '{l}' is empty"));
            }
            cfg.lockout.push(range);
        }
        Ok(cfg)
    }
}

/// Latest scanner status per session (keyed by capture center), for the
/// dashboard and `GET /api/sonde/scan`.
fn registry() -> &'static Mutex<BTreeMap<u64, ScanStatus>> {
    static R: OnceLock<Mutex<BTreeMap<u64, ScanStatus>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(BTreeMap::new()))
}

pub fn publish_status(key: u64, status: ScanStatus) {
    registry().lock().unwrap().insert(key, status);
}

pub fn clear_status(key: u64) {
    registry().lock().unwrap().remove(&key);
}

/// `{"scanners": [...]}`: every scanning session's status.
pub fn status_json() -> String {
    let r = registry().lock().unwrap();
    serde_json::json!({ "scanners": r.values().collect::<Vec<_>>() }).to_string()
}

pub fn log_event(e: &ScanEvent) {
    match e {
        ScanEvent::Opened { freq_hz, snr_db } => {
            tracing::info!("sonde scan: signal at {:.3} MHz ({snr_db:.0} dB), decoding", *freq_hz as f64 / 1e6)
        }
        ScanEvent::Closed { freq_hz, frames, reason } => {
            let why = match reason {
                CloseReason::NoDecode => "nothing decoded, skipping it for a while",
                CloseReason::Lost => "signal gone",
                CloseReason::Stale => "no frames for a long time",
                CloseReason::Encrypted => "encrypted sonde, skipping it for the flight",
            };
            tracing::info!("sonde scan: closed {:.3} MHz after {frames} frame(s): {why}", *freq_hz as f64 / 1e6)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_parse_from_toml() {
        let s: SondeScanSettings = toml::from_str(
            r#"lockout = ["403.500", "401.100-401.200"]
threshold-db = 10
max-channels = 3
band = "402-405""#,
        )
        .unwrap();
        assert!(s.scan, "scanning stays on unless turned off");
        let c = s.scan_config(&[404_000_000]).unwrap();
        assert_eq!(c.lockout, vec![(403_495_000, 403_505_000), (401_100_000, 401_200_000)]);
        assert_eq!((c.threshold_db, c.max_channels), (10.0, 3));
        assert_eq!((c.band_lo_hz, c.band_hi_hz), (402_000_000, 405_000_000));
        assert_eq!(c.pinned, vec![404_000_000]);
        let off: SondeScanSettings = toml::from_str("scan = false").unwrap();
        assert!(!off.scan);
        assert!(toml::from_str::<SondeScanSettings>("scna = false").is_err(), "typos are caught");
        let bad = SondeScanSettings { band: Some("405-402".into()), ..Default::default() };
        assert!(bad.scan_config(&[]).is_err());
    }
}
