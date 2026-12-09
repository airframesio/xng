//! Analog FPV detection sessions: settings, and the detector status the
//! dashboard reads (`GET /api/fpv/scan`).
//!
//! An FPV session hands its whole capture to [`xng_mode_fpv::FpvDetector`].
//! With `scan` set it also retunes the radio across the chosen band groups
//! (a 20 MS/s radio sees one or two 5.8 GHz channels at a time); without, it
//! watches the capture it was tuned to.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use xng_mode_fpv::{Config, Status};

/// `[session.fpv]` in a station file, and the `--fpv-*` options.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case", deny_unknown_fields, default)]
pub struct FpvSettings {
    /// Band groups to scan by retuning the radio: `5g8` (bands A, B, E, F,
    /// R), `5g8x` (H), `5g3` (D, U, O, L), `1g2`, or `all`. Empty: stay on
    /// the tuned centre.
    pub scan: Vec<String>,
    /// Signal threshold over the noise floor (dB, default 5).
    pub threshold_db: Option<f32>,
    /// Report only carriers whose line sync was confirmed.
    pub confirmed_only: bool,
    /// Samples analysed per decision (milliseconds, default 40).
    pub dwell_ms: Option<f64>,
    /// Samples dropped after each retune (milliseconds, default 15).
    pub settle_ms: Option<f64>,
}

impl FpvSettings {
    pub fn detector_config(&self) -> Result<Config, String> {
        let mut cfg = Config { video_required: self.confirmed_only, ..Config::default() };
        if let Some(t) = self.threshold_db {
            if !(2.0..=40.0).contains(&t) {
                return Err(format!("fpv threshold-db {t} is outside 2 to 40"));
            }
            cfg.threshold_db = t;
        }
        if let Some(d) = self.dwell_ms {
            if !(10.0..=1000.0).contains(&d) {
                return Err(format!("fpv dwell-ms {d} is outside 10 to 1000"));
            }
            cfg.dwell_s = d / 1e3;
        }
        if let Some(d) = self.settle_ms {
            if !(0.0..=500.0).contains(&d) {
                return Err(format!("fpv settle-ms {d} is outside 0 to 500"));
            }
            cfg.settle_s = d / 1e3;
        }
        Ok(cfg)
    }

    /// The capture centres to hop across at `sample_rate`; empty when the
    /// session stays put.
    pub fn hops(&self, sample_rate: f64) -> Result<Vec<u64>, String> {
        if self.scan.is_empty() {
            return Ok(Vec::new());
        }
        let groups: Vec<&str> = self.scan.iter().map(String::as_str).collect();
        xng_mode_fpv::scan::plan_for_groups(&groups, sample_rate)
    }
}

/// Latest detector status per session (keyed by the session's first centre).
fn registry() -> &'static Mutex<BTreeMap<u64, Status>> {
    static R: OnceLock<Mutex<BTreeMap<u64, Status>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(BTreeMap::new()))
}

pub fn publish_status(key: u64, status: Status) {
    registry().lock().unwrap().insert(key, status);
}

/// `{"detectors": [...]}`: every FPV session's status.
pub fn status_json() -> String {
    let r = registry().lock().unwrap();
    serde_json::json!({ "detectors": r.values().collect::<Vec<_>>() }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_parse_from_toml() {
        let s: FpvSettings = toml::from_str(
            r#"scan = ["5g8", "1g2"]
threshold-db = 8
confirmed-only = true
dwell-ms = 60"#,
        )
        .unwrap();
        let c = s.detector_config().unwrap();
        assert_eq!((c.threshold_db, c.video_required, c.dwell_s), (8.0, true, 0.06));
        let hops = s.hops(20e6).unwrap();
        assert!(hops.first().copied().unwrap() < 1_400_000_000 && hops.last().copied().unwrap() > 5_900_000_000);
        assert!(FpvSettings::default().hops(20e6).unwrap().is_empty());
        assert!(toml::from_str::<FpvSettings>("scna = []").is_err(), "typos are caught");
        let bad = FpvSettings { scan: vec!["2g4".into()], ..Default::default() };
        assert!(bad.hops(20e6).is_err());
        assert!(FpvSettings { threshold_db: Some(1.0), ..Default::default() }.detector_config().is_err());
    }
}
