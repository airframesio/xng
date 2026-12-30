//! Device settings: what to listen to, and where to send it.

use crate::modes::{mode, Plan};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    /// A mode ID from [`crate::modes::MODES`].
    pub mode: String,
    /// Hz. Empty means the mode's usual channels.
    #[serde(default)]
    pub channels: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Shown in the app and announced on the network.
    pub name: String,
    /// What the one tuner listens to. With several, it takes turns.
    pub jobs: Vec<Job>,
    /// Seconds on each job when there are several.
    pub dwell_seconds: u32,
    /// Tuner gain in tenths of a dB; none lets the tuner choose.
    pub gain_tenths_db: Option<i32>,
    pub ppm: i32,
    /// 4.5 V on the antenna connector, for an amplifier. Can damage a grounded
    /// antenna, so it starts off.
    pub bias_tee: bool,
    /// Airframes station name, such as KE-KSEA-ACARS1.
    pub station: String,
    pub feed_airframes: bool,
    /// Extra `host:port` targets that get every message as JSON over UDP.
    pub udp: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: String::new(),
            jobs: vec![Job { mode: "acars".into(), channels: vec![] }],
            dwell_seconds: 300,
            gain_tenths_db: None,
            ppm: 0,
            bias_tee: false,
            station: String::new(),
            feed_airframes: false,
            udp: vec![],
        }
    }
}

impl Config {
    /// Problems are worded for the person changing the setting.
    pub fn check(&self) -> Result<(), String> {
        if self.name.chars().count() > 40 {
            return Err("Use a name of up to 40 characters.".into());
        }
        if self.jobs.is_empty() {
            return Err("Choose at least one thing to decode.".into());
        }
        if self.jobs.len() > 8 {
            return Err("Choose up to 8 things to decode.".into());
        }
        self.plans()?;
        if !(10..=86_400).contains(&self.dwell_seconds) {
            return Err("Stay on each for 10 seconds to 24 hours.".into());
        }
        if self.gain_tenths_db.is_some_and(|g| !(0..=500).contains(&g)) {
            return Err("Gain goes from 0 to 50 dB.".into());
        }
        if !(-200..=200).contains(&self.ppm) {
            return Err("Frequency correction goes from -200 to 200 ppm.".into());
        }
        if self.station.len() > 40 || !self.station.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
            return Err("A station name has letters, digits, dashes, dots and underscores, up to 40.".into());
        }
        if self.feed_airframes && self.station.is_empty() {
            return Err("Set a station name before feeding Airframes.".into());
        }
        if self.udp.len() > 4 {
            return Err("Up to 4 extra addresses.".into());
        }
        for t in &self.udp {
            let ok = t.rsplit_once(':').is_some_and(|(h, p)| !h.is_empty() && p.parse::<u16>().is_ok_and(|p| p > 0));
            if !ok {
                return Err(format!("{t} is not an address like 192.168.1.20:5550."));
            }
        }
        Ok(())
    }

    pub fn plans(&self) -> Result<Vec<Plan>, String> {
        self.jobs
            .iter()
            .map(|j| Plan::new(mode(&j.mode).ok_or_else(|| format!("Unknown mode {}.", j.mode))?, &j.channels))
            .collect()
    }

    /// These settings with `patch` (a JSON object) laid over them.
    pub fn patched(&self, patch: &serde_json::Value) -> Result<Self, String> {
        let mut v = serde_json::to_value(self).map_err(|e| e.to_string())?;
        let (Some(o), Some(p)) = (v.as_object_mut(), patch.as_object()) else {
            return Err("Send a JSON object.".into());
        };
        for (k, x) in p {
            if !o.contains_key(k) {
                return Err(format!("Unknown setting {k}."));
            }
            o.insert(k.clone(), x.clone());
        }
        let c: Self = serde_json::from_value(v).map_err(|e| e.to_string())?;
        c.check()?;
        Ok(c)
    }
}
