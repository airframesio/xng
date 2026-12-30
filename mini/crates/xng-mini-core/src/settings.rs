//! The settings a board keeps, and how a change to them is checked.

use crate::modes::{self, Mode, Radio};
use alloc::{format, string::{String, ToString}, vec::Vec};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Which radios a board has.
#[derive(Debug, Clone, Copy, Default)]
pub struct Radios {
    pub wifi: bool,
    pub wifi_5ghz: bool,
    pub bluetooth: bool,
    pub sx1262: bool,
}

impl Radios {
    pub fn have(&self, radio: Radio) -> bool {
        match radio {
            Radio::Wifi => self.wifi,
            Radio::Bluetooth => self.bluetooth,
            Radio::Sx1262 => self.sx1262,
        }
    }

    pub fn modes(self) -> impl Iterator<Item = &'static Mode> {
        modes::MODES.iter().filter(move |m| self.have(m.radio))
    }
}

/// Something to listen for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    /// An ID from [`modes::MODES`].
    pub mode: String,
    /// Hz. Empty: the mode's usual channel.
    #[serde(default)]
    pub channels: Vec<u32>,
}

/// As stored in flash. New fields need a default, so that settings from an
/// older firmware still load.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// What people call the board; empty: its address says it.
    pub name: String,
    /// At most one for each radio. `None` until somebody chooses.
    pub jobs: Option<Vec<Job>>,
    pub wifi: Wifi,
    /// The board's own password: opens its setup network and signs changes.
    pub key: String,
}

/// The Wi-Fi network the board may join.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wifi {
    pub join: bool,
    pub ssid: String,
    /// Never leaves the board, and never printed: hence no `Debug` here.
    pub password: String,
    /// Offer the received lines on TCP port [`crate::api::LINES_PORT`].
    pub stream: bool,
}

impl Settings {
    /// The chosen jobs, or one for each radio.
    pub fn jobs(&self, radios: Radios) -> Vec<Job> {
        self.jobs.clone().unwrap_or_else(|| {
            let mut out: Vec<Job> = Vec::new();
            for m in radios.modes() {
                if !out.iter().any(|j| modes::mode(&j.mode).is_some_and(|n| n.radio == m.radio)) {
                    out.push(Job { mode: m.id.into(), channels: Vec::new() });
                }
            }
            out
        })
    }

    /// The job of one radio.
    pub fn job(&self, radios: Radios, radio: Radio) -> Option<(&'static Mode, Option<u32>)> {
        let mine = |j: &Job| modes::mode(&j.mode).filter(|m| m.radio == radio).map(|m| (m, j.channels.first().copied()));
        self.jobs(radios).iter().find_map(mine)
    }

    /// What the interface shows. Secrets only as whether they are set.
    pub fn view(&self, radios: Radios) -> Value {
        let mut v = json!({ "name": self.name, "jobs": self.jobs(radios) });
        if radios.wifi {
            v["wifi"] = json!({
                "join": self.wifi.join,
                "ssid": self.wifi.ssid,
                "password_set": !self.wifi.password.is_empty(),
                "stream": self.wifi.stream,
            });
        }
        v
    }

    /// These settings with the given ones changed. All or nothing. Problems
    /// are worded for the person changing the setting.
    pub fn patched(&self, patch: &Value, radios: Radios) -> Result<Self, String> {
        let mut s = self.clone();
        for (key, v) in patch.as_object().ok_or("Send a JSON object.")? {
            match key.as_str() {
                "name" => {
                    // It must also fit a DNS label.
                    let name = text(v, 63).filter(|n| n.chars().count() <= 40).ok_or("Use a name of up to 40 characters.")?;
                    s.name = name.trim().into();
                }
                "jobs" => s.jobs = Some(jobs(v, radios)?),
                "wifi" if radios.wifi => s.wifi = self.wifi.patched(v)?,
                _ => return Err(format!("Unknown setting {key}.")),
            }
        }
        Ok(s)
    }
}

fn jobs(v: &Value, radios: Radios) -> Result<Vec<Job>, String> {
    let jobs = Vec::<Job>::deserialize(v).map_err(|_| "Jobs are a list, each with a mode and channels.")?;
    if jobs.is_empty() {
        return Err("Choose at least one thing to receive.".into());
    }
    let mut taken: Vec<&Mode> = Vec::new();
    for j in &jobs {
        let mode = modes::mode(&j.mode)
            .filter(|m| radios.have(m.radio))
            .ok_or_else(|| format!("This board can't receive {}.", j.mode))?;
        if let Some(other) = taken.iter().find(|m| m.radio == mode.radio) {
            return Err(format!("{} and {} need the same radio. Choose one.", other.label, mode.label));
        }
        taken.push(mode);
        if j.channels.len() > mode.channels.len().min(1) {
            return Err(format!("{} takes {}.", mode.label, if mode.channels.is_empty() { "no frequency" } else { "one frequency" }));
        }
        if j.channels.iter().any(|hz| !modes::TUNABLE_HZ.contains(hz)) {
            return Err("Frequencies go from 150 to 960 MHz.".into());
        }
    }
    Ok(jobs)
}

impl Wifi {
    fn patched(&self, patch: &Value) -> Result<Self, String> {
        let mut n = self.clone();
        let patch = patch.as_object().ok_or("Wi-Fi settings are a JSON object.")?;
        for (key, v) in patch {
            match key.as_str() {
                "join" => n.join = v.as_bool().ok_or("join is true or false.")?,
                "stream" => n.stream = v.as_bool().ok_or("stream is true or false.")?,
                "ssid" => {
                    n.ssid = text(v, 32).ok_or("A network name has up to 32 characters.")?;
                    // Another network must not get to see a handshake made
                    // with the old password.
                    if n.ssid != self.ssid && !patch.contains_key("password") {
                        n.password.clear();
                    }
                }
                "password" => {
                    n.password = text(v, 63)
                        .filter(|p| p.is_empty() || p.len() >= 8)
                        .ok_or("A Wi-Fi password has 8 to 63 characters. Leave it empty for an open network.")?;
                }
                // Shown, so it comes back from an app that sends all it got.
                "password_set" => {}
                _ => return Err(format!("Unknown setting wifi.{key}.")),
            }
        }
        if n.join && n.ssid.is_empty() {
            return Err("Name the Wi-Fi network to join.".into());
        }
        Ok(n)
    }

    /// Whether the other one joins the same network with the same password:
    /// the part only the person at the board may change.
    pub fn same_access(&self, other: &Self) -> bool {
        self.ssid == other.ssid && self.password == other.password
    }
}

fn text(v: &Value, max: usize) -> Option<String> {
    v.as_str().filter(|s| s.len() <= max && !s.chars().any(char::is_control)).map(ToString::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Radios = Radios { wifi: true, wifi_5ghz: false, bluetooth: true, sx1262: true };

    fn patched(s: &Settings, v: Value) -> Result<Settings, String> {
        s.patched(&v, ALL)
    }

    #[test]
    fn a_change_leaves_the_rest_alone() {
        let s = Settings::default();
        let jobs = json!([{ "mode": "meshcore", "channels": [869_618_000] }]);
        let t = patched(&s, json!({"name": " Roof ", "jobs": jobs, "wifi": {"ssid": "home", "password": "secret-one", "join": true}})).ok().unwrap();
        assert_eq!(t.name, "Roof");
        assert_eq!(t.job(ALL, Radio::Sx1262).unwrap().1, Some(869_618_000));
        assert!(t.job(ALL, Radio::Wifi).is_none());
        let view = t.view(ALL);
        assert!(!view.to_string().contains("secret-one"));
        assert_eq!(view["wifi"]["password_set"], true);
        // What is shown can be sent back whole, and changes nothing.
        assert!(patched(&t, view).ok().unwrap() == t);
        // The password goes with its network.
        let same = patched(&t, json!({"wifi": {"ssid": "home", "stream": true}})).ok().unwrap();
        assert_eq!(same.wifi.password, "secret-one");
        let other = patched(&t, json!({"wifi": {"ssid": "evil"}})).ok().unwrap();
        assert_eq!(other.wifi.password, "");
    }

    #[test]
    fn every_radio_works_until_somebody_chooses() {
        let ids = |r: Radios| Settings::default().jobs(r).into_iter().map(|j| j.mode).collect::<Vec<_>>();
        assert_eq!(ids(ALL), ["rid-wifi", "rid-bt", "fanet"]);
        assert_eq!(ids(Radios { sx1262: true, ..Default::default() }), ["fanet"]);
        assert!(Settings::default().view(Radios::default()).get("wifi").is_none());
    }

    #[test]
    fn refuses_what_makes_no_sense() {
        for v in [
            json!([]),
            json!({"nmae": "x"}),
            json!({"key": "mine"}),
            json!({"name": "x".repeat(41)}),
            json!({"name": "é".repeat(40)}),
            json!({"name": "a\nb"}),
            json!({"jobs": []}),
            json!({"jobs": [{"mode": "acars"}]}),
            json!({"jobs": [{"mode": "fanet"}, {"mode": "ads-l"}]}),
            json!({"jobs": [{"mode": "fanet", "channels": [868_200_000, 868_400_000]}]}),
            json!({"jobs": [{"mode": "fanet", "channels": [2_400_000_000u32]}]}),
            json!({"jobs": [{"mode": "rid-wifi", "channels": [2_437_000_000u32]}]}),
            json!({"wifi": {"join": true}}),
            json!({"wifi": {"password": "short"}}),
        ] {
            assert!(patched(&Settings::default(), v.clone()).is_err(), "{v}");
        }
        let none = Settings::default().patched(&json!({"jobs": [{"mode": "fanet"}]}), Radios { wifi: true, ..Default::default() });
        assert_eq!(none.err().unwrap(), "This board can't receive fanet.");
    }

    #[test]
    fn settings_of_an_older_firmware_load() {
        let s: Settings = serde_json::from_str(r#"{"name":"old","gone":1}"#).ok().unwrap();
        assert!(s.name == "old" && s.jobs.is_none());
    }
}
