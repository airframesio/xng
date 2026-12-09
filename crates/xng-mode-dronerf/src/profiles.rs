//! Make/model profiles and how an observed emitter is compared with them.
//!
//! A [`Profile`] is what one drone or controller looked like when it was
//! enrolled: one [`Emitter`] per transmission it makes (control hopper,
//! video downlink, ...). The built-in set was measured from the RFUAV
//! recordings (see PROVENANCE.md); a JSON file named by `XNG_DRONERF_PROFILES` adds to it
//! (`{"profiles":[...]}`, see docs/notes/DRONERF.md).

use crate::features::Modulation;
use crate::track::Emitter;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Profile {
    /// Device name, e.g. `FRSKY X14`.
    pub name: String,
    /// Setting the device was in, when it has several that look different
    /// on the air (e.g. `VTSBW=20`). Name and variant together are unique.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub variant: String,
    #[serde(default)]
    pub make: String,
    #[serde(default)]
    pub model: String,
    /// Where the profile was measured.
    #[serde(default)]
    pub source: String,
    /// RF centre of the enrolment capture, Hz.
    #[serde(default)]
    pub center_hz: u64,
    pub emitters: Vec<Emitter>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfileDb {
    pub profiles: Vec<Profile>,
}

/// One candidate identity for an emitter.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Match {
    pub name: String,
    pub make: String,
    pub model: String,
    /// 0..1, 1 = indistinguishable from the enrolled emitter.
    pub score: f64,
    /// Symbol clock (or frame clock when there is no symbol rate) against
    /// the enrolled one, parts per million.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock_ppm: Option<f64>,
}

const BUILTIN: &str = include_str!("../data/rfuav_profiles.json");

impl ProfileDb {
    /// The profiles shipped with xng.
    pub fn builtin() -> Self {
        serde_json::from_str(BUILTIN).expect("built-in profiles parse")
    }

    pub fn from_json(s: &str) -> Result<Self, String> {
        serde_json::from_str(s).map_err(|e| e.to_string())
    }

    /// Add profiles, replacing those with the same name and variant.
    pub fn merge(&mut self, other: ProfileDb) {
        for p in other.profiles {
            self.profiles.retain(|q| q.name != p.name || q.variant != p.variant);
            self.profiles.push(p);
        }
    }

    /// Candidates for one emitter, best first, scores under `min_score`
    /// dropped. One entry per device (its closest emitter in any variant).
    pub fn candidates(&self, e: &Emitter, min_score: f64) -> Vec<Match> {
        let mut out: Vec<Match> = self
            .profiles
            .iter()
            .filter_map(|p| {
                let (s, best) = p
                    .emitters
                    .iter()
                    .map(|q| (similarity(e, q), q))
                    .max_by(|a, b| a.0.total_cmp(&b.0))?;
                (s >= min_score).then(|| Match {
                    name: p.name.clone(),
                    make: p.make.clone(),
                    model: p.model.clone(),
                    score: s,
                    clock_ppm: clock_ppm(e, best),
                })
            })
            .collect();
        out.sort_by(|a, b| b.score.total_cmp(&a.score));
        let mut seen: Vec<String> = Vec::new();
        out.retain(|m| {
            let new = !seen.contains(&m.name);
            if new {
                seen.push(m.name.clone());
            }
            new
        });
        // Rounded for presentation only, after ranking.
        for m in &mut out {
            m.score = (m.score * 1000.0).round() / 1000.0;
        }
        out
    }

    /// Score every profile against everything seen in a capture, best
    /// first. The score is the geometric mean of two coverages: how much of
    /// the profile was seen (each enrolled emitter credited with its
    /// closest observed one) and how much of what was seen the profile
    /// explains. Emitters weigh in by burst count and by how many
    /// measurements they carry, so a profile that is one featureless
    /// hopper cannot win on a capture full of other things.
    pub fn classify(&self, seen: &[Emitter]) -> Vec<(String, f64)> {
        let weight = |e: &Emitter| (e.bursts as f64).sqrt() * measurements(e) as f64;
        let cover = |of: &[Emitter], by: &[Emitter]| {
            let (mut num, mut den) = (0.0, 0.0);
            for q in of {
                let w = weight(q);
                num += w * by.iter().map(|o| similarity(o, q)).fold(0.0, f64::max);
                den += w;
            }
            if den > 0.0 {
                num / den
            } else {
                0.0
            }
        };
        let mut out: Vec<(String, f64)> = self
            .profiles
            .iter()
            .map(|p| (p.name.clone(), (cover(&p.emitters, seen) * cover(seen, &p.emitters)).sqrt()))
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        // One entry per device: its best variant.
        let mut seen: Vec<String> = Vec::new();
        out.retain(|(name, _)| {
            let new = !seen.contains(name);
            if new {
                seen.push(name.clone());
            }
            new
        });
        out
    }
}

/// How many measurements an emitter carries.
fn measurements(e: &Emitter) -> usize {
    2 + [e.period_ms, e.baud, e.freq_dev_hz, e.chirp_rate_hz_s, e.ofdm_symbol_us, e.cp_corr, e.rise_us]
        .iter()
        .flatten()
        .count()
}

fn clock_ppm(seen: &Emitter, enrolled: &Emitter) -> Option<f64> {
    let ratio = match (seen.baud, enrolled.baud) {
        (Some(a), Some(b)) if b > 0.0 => a / b,
        _ => match (seen.period_ms, enrolled.period_ms) {
            // A longer period is a slower clock.
            (Some(a), Some(b)) if a > 0.0 => b / a,
            _ => return None,
        },
    };
    let ppm = (ratio - 1.0) * 1e6;
    // Past 500 ppm it is a different setting, not a different crystal.
    (ppm.abs() < 500.0).then(|| (ppm * 10.0).round() / 10.0)
}

/// A measurement only one side has counts as this many tolerances off.
const MISSING_Z: f64 = 1.5;

fn z_rel(x: Option<f64>, y: Option<f64>, sigma: f64) -> Option<f64> {
    match (x, y) {
        (Some(x), Some(y)) if x.abs() > 0.0 && y.abs() > 0.0 => Some((x.abs() / y.abs()).ln() / sigma),
        (Some(_), Some(_)) => Some(3.0),
        (None, None) => None,
        _ => Some(MISSING_Z),
    }
}

/// How alike two emitters are, 0..1: exp(-z²/2) with z the RMS of the
/// per-measurement differences, each in units of its own tolerance.
pub fn similarity(a: &Emitter, b: &Emitter) -> f64 {
    similarity_n(a, b).0
}

/// [`similarity`] and the number of measurements it compared: a match on
/// seven measurements says more than a match on two.
pub fn similarity_n(a: &Emitter, b: &Emitter) -> (f64, usize) {
    if a.modulation != b.modulation {
        return (0.0, 0);
    }
    let z = [
        z_rel(Some(a.bandwidth_hz), Some(b.bandwidth_hz), 0.12),
        z_rel(Some(a.burst_ms), Some(b.burst_ms), 0.15),
        z_rel(a.period_ms, b.period_ms, 0.01),
        // Symbol rates compare up to a small integer ratio (see `track`).
        match (a.baud, b.baud) {
            (Some(x), Some(y)) => Some(crate::track::harmonic_ratio(x, y) / 0.003),
            (None, None) => None,
            _ => Some(MISSING_Z),
        },
        z_rel(a.freq_dev_hz, b.freq_dev_hz, 0.12),
        z_rel(a.chirp_rate_hz_s, b.chirp_rate_hz_s, 0.12),
        z_rel(a.ofdm_symbol_us, b.ofdm_symbol_us, 0.02),
        match (a.cp_corr, b.cp_corr) {
            (Some(x), Some(y)) => Some((x - y) / 0.04),
            (None, None) => None,
            _ => Some(MISSING_Z),
        },
        z_rel(a.rise_us, b.rise_us, 0.35),
    ];
    let (d2, n) = z.iter().flatten().fold((0.0, 0.0), |acc, z| (acc.0 + z * z, acc.1 + 1.0));
    if n == 0.0 {
        return (0.0, 0);
    }
    ((-0.5 * d2 / n).exp(), n as usize)
}

/// Link family of an emitter from protocol facts alone (no profile needed).
/// `rf_hz` is the RF centre of the emitter's span. Slugs are shared with
/// `xng-mode-dronelink`.
pub fn link_family(e: &Emitter, rf_hz: f64) -> &'static str {
    let near = |x: f64, y: f64, tol: f64| (x / y - 1.0).abs() < tol;
    let band24 = (2.39e9..2.50e9).contains(&rf_hz);
    let sub_ghz = (8.4e8..9.4e8).contains(&rf_hz);
    let bw = e.bandwidth_hz;
    match e.modulation {
        Modulation::Chirp => {
            // SX1280 LoRa is 812.5 kHz wide (ExpressLRS 2.4 GHz); SX127x at
            // 500 kHz below 1 GHz is ExpressLRS 900 or Crossfire.
            let elrs_rate = e.period_ms.map_or(false, |p| {
                [1.0, 2.0, 3.0, 4.0, 5.0, 6.667, 10.0, 20.0, 40.0].iter().any(|r| near(p, *r, 0.02))
            });
            if band24 && (0.7e6..0.95e6).contains(&bw) {
                "elrs"
            } else if sub_ghz && (0.4e6..0.6e6).contains(&bw) {
                if elrs_rate {
                    "elrs"
                } else {
                    "crossfire"
                }
            } else {
                "lora-control"
            }
        }
        Modulation::Ofdm => match e.ofdm_symbol_us {
            // 15 kHz subcarriers in 10 MHz: DJI OcuSync 2/3. 7 kHz: O4.
            Some(t) if near(t, 66.67, 0.02) && (8.5e6..10.5e6).contains(&bw) => "dji-ocusync",
            Some(t) if near(t, 142.9, 0.02) => "dji-ocusync",
            // 312.5 kHz subcarriers: 802.11a/g/n.
            Some(t) if near(t, 3.2, 0.03) && bw > 14e6 => "wifi",
            _ => "ofdm-video",
        },
        Modulation::Fsk => {
            let period = |p: f64| e.period_ms.map_or(false, |x| near(x, p, 0.02));
            // AFHDS 2A: 500 kBd GFSK, one burst every 3.85 ms.
            if band24 && e.baud.map_or(false, |b| near(b, 500e3, 0.01)) && period(3.85) {
                "flysky"
            // ACCST D16 frames every 9 ms, ACCESS every 7 ms (or 14).
            } else if band24 && bw < 0.4e6 && (period(9.0) || period(7.0) || period(14.0) || period(18.0)) {
                "frsky"
            // DSM2/DSMX: 11 or 22 ms frames, about 1 MHz wide.
            } else if band24 && (0.7e6..1.6e6).contains(&bw) && (period(11.0) || period(22.0)) {
                "spektrum"
            // Bluetooth LE advertising: 1 MBd on three carriers.
            } else if band24 && e.hops <= 3 && e.baud.map_or(false, |b| near(b, 1e6, 0.01)) {
                "bluetooth"
            } else if e.hops >= 8 && e.period_ms.is_some() {
                "fhss-control"
            } else {
                "unknown"
            }
        }
        Modulation::Other => {
            if e.hops >= 8 && e.period_ms.is_some() {
                "fhss-control"
            } else {
                "unknown"
            }
        }
    }
}

/// Families that are not a drone link by themselves.
pub fn is_clutter(family: &str) -> bool {
    matches!(family, "wifi" | "bluetooth" | "unknown")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fsk(baud: f64, period: f64) -> Emitter {
        Emitter {
            modulation: Modulation::Fsk,
            bursts: 100,
            bandwidth_hz: 560e3,
            burst_ms: 1.35,
            period_ms: Some(period),
            hops: 16,
            span_hz: (-30e6, 30e6),
            raster_step_hz: None,
            raster_offset_hz: None,
            baud: Some(baud),
            freq_dev_hz: Some(180e3),
            chirp_rate_hz_s: None,
            spreading_factor: None,
            ofdm_symbol_us: None,
            cp_corr: None,
            rise_us: Some(19.0),
            snr_db: 30.0,
            power_db: -30.0,
            duty: 0.3,
            first_s: 0.0,
            last_s: 1.0,
        }
    }

    #[test]
    fn same_emitter_scores_one_and_reports_clock_offset() {
        let a = fsk(500_000.0, 3.85);
        assert!((similarity(&a, &a) - 1.0).abs() < 1e-12);
        let b = fsk(500_010.0, 3.85);
        assert!(similarity(&a, &b) > 0.99);
        assert_eq!(clock_ppm(&b, &a), Some(20.0));
    }

    #[test]
    fn different_clock_or_modulation_scores_low() {
        let a = fsk(500_000.0, 3.85);
        assert!(similarity(&a, &fsk(250_000.0, 9.0)) < 0.01);
        let mut c = a.clone();
        c.modulation = Modulation::Ofdm;
        assert_eq!(similarity(&a, &c), 0.0);
    }

    #[test]
    fn families_from_protocol_facts() {
        assert_eq!(link_family(&fsk(500_000.0, 3.85), 2.44e9), "flysky");
        let mut f = fsk(77_000.0, 9.0);
        f.bandwidth_hz = 140e3;
        assert_eq!(link_family(&f, 2.44e9), "frsky");
        let mut o = fsk(0.0, 3.0);
        o.modulation = Modulation::Ofdm;
        o.baud = None;
        o.bandwidth_hz = 9.3e6;
        o.ofdm_symbol_us = Some(66.7);
        assert_eq!(link_family(&o, 2.44e9), "dji-ocusync");
        o.ofdm_symbol_us = Some(3.2);
        o.bandwidth_hz = 17e6;
        assert_eq!(link_family(&o, 2.44e9), "wifi");
        let mut c = fsk(0.0, 20.0);
        c.modulation = Modulation::Chirp;
        c.bandwidth_hz = 830e3;
        assert_eq!(link_family(&c, 2.44e9), "elrs");
    }

    #[test]
    fn builtin_profiles_load() {
        let db = ProfileDb::builtin();
        let names: std::collections::BTreeSet<&str> = db.profiles.iter().map(|p| p.name.as_str()).collect();
        assert!(names.len() >= 37, "{} devices", names.len());
        for p in &db.profiles {
            assert!(!p.emitters.is_empty(), "{}", p.name);
            assert!(!p.make.is_empty() && !p.model.is_empty(), "{}", p.name);
        }
    }
}
