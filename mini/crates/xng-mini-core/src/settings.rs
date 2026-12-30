//! The settings a board keeps, and how a change to them is checked.

use crate::modes::{self, Mode, Radio, Task};
use alloc::{collections::BTreeMap, format, string::{String, ToString}, vec::Vec};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Which radios a board has, and whether it has a screen.
#[derive(Debug, Clone, Copy, Default)]
pub struct Radios {
    pub wifi: bool,
    pub wifi_5ghz: bool,
    pub bluetooth: bool,
    pub sx1262: bool,
    pub screen: bool,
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
    /// By [`modes::Opt::id`]; one left out has its default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, String>,
}

impl Job {
    /// Unknown modes and choices can come from another firmware version.
    fn task(&self) -> Option<Task> {
        let mode = modes::mode(&self.mode)?;
        let chosen = mode.option.and_then(|o| self.options.get(o.id));
        let choice = chosen.and_then(|v| mode.choices().iter().position(|c| c.value == v)).unwrap_or(0);
        Some(Task { mode, choice, frequency_hz: self.channels.first().copied() })
    }
}

impl From<Task> for Job {
    fn from(t: Task) -> Self {
        let option = t.mode.option.map(|o| (o.id.into(), o.choices[t.choice].value.into()));
        Self { mode: t.mode.id.into(), channels: t.frequency_hz.into_iter().collect(), options: option.into_iter().collect() }
    }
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
    pub bluetooth: Connect,
    pub screen: Screen,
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

/// Whether apps may connect over Bluetooth. The board then says where it is,
/// about twice a second.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Connect {
    pub connect: bool,
}

impl Default for Connect {
    fn default() -> Self {
        Self { connect: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Screen {
    /// How long the logo stays after a start; 0 for no logo.
    pub logo_seconds: u8,
}

impl Default for Screen {
    fn default() -> Self {
        Self { logo_seconds: 5 }
    }
}

impl Settings {
    /// The chosen jobs, or one for each radio.
    pub fn tasks(&self, radios: Radios) -> Vec<Task> {
        if let Some(jobs) = &self.jobs {
            return jobs.iter().filter_map(Job::task).collect();
        }
        let mut out: Vec<Task> = Vec::new();
        for m in radios.modes() {
            if !out.iter().any(|t| t.mode.radio == m.radio) {
                out.push(m.task());
            }
        }
        out
    }

    /// The job of one radio.
    pub fn task(&self, radios: Radios, radio: Radio) -> Option<Task> {
        self.tasks(radios).into_iter().find(|t| t.mode.radio == radio)
    }

    /// What the interface shows. Secrets only as whether they are set.
    pub fn view(&self, radios: Radios) -> Value {
        let mut v = json!({ "name": self.name, "jobs": self.tasks(radios).into_iter().map(Job::from).collect::<Vec<_>>() });
        if radios.wifi {
            v["wifi"] = json!({
                "join": self.wifi.join,
                "ssid": self.wifi.ssid,
                "password_set": !self.wifi.password.is_empty(),
                "stream": self.wifi.stream,
            });
        }
        if radios.bluetooth {
            v["bluetooth"] = json!(self.bluetooth);
        }
        if radios.screen {
            v["screen"] = json!(self.screen);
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
                "bluetooth" if radios.bluetooth => {
                    let v = v.as_object().ok_or("Bluetooth settings are a JSON object.")?;
                    for (key, v) in v {
                        match key.as_str() {
                            "connect" => s.bluetooth.connect = v.as_bool().ok_or("connect is true or false.")?,
                            _ => return Err(format!("Unknown setting bluetooth.{key}.")),
                        }
                    }
                }
                "screen" if radios.screen => {
                    let v = v.as_object().ok_or("Screen settings are a JSON object.")?;
                    for (key, v) in v {
                        match key.as_str() {
                            "logo_seconds" => {
                                let seconds = v.as_u64().filter(|n| *n <= 60).ok_or("The logo stays for 0 to 60 seconds.")?;
                                s.screen.logo_seconds = seconds as u8;
                            }
                            _ => return Err(format!("Unknown setting screen.{key}.")),
                        }
                    }
                }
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
    let mut out = Vec::new();
    for j in &jobs {
        let mode = modes::mode(&j.mode)
            .filter(|m| radios.have(m.radio))
            .ok_or_else(|| format!("This board can't receive {}.", j.mode))?;
        if let Some(other) = taken.iter().find(|m| m.radio == mode.radio) {
            return Err(format!("{} and {} need the same radio. Choose one.", other.label, mode.label));
        }
        taken.push(mode);
        for (id, value) in &j.options {
            let choices = mode.option.filter(|o| o.id == id).ok_or_else(|| format!("{} has no option {id}.", mode.label))?.choices;
            if !choices.iter().any(|c| c.value == value && (radios.wifi_5ghz || !c.needs_5ghz())) {
                return Err(format!("{value} is not a choice for {id}."));
            }
        }
        let task = j.task().ok_or("Unknown mode.")?;
        let most = task.channels().len().min(1);
        if j.channels.len() > most {
            return Err(format!("{} takes {}.", mode.label, if most == 0 { "no frequency" } else { "one frequency" }));
        }
        if j.channels.iter().any(|hz| !modes::TUNABLE_HZ.contains(hz)) {
            return Err("Frequencies go from 150 to 960 MHz.".into());
        }
        out.push(task.into());
    }
    Ok(out)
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

    const ALL: Radios = Radios { wifi: true, wifi_5ghz: false, bluetooth: true, sx1262: true, screen: true };

    fn patched(s: &Settings, v: Value) -> Result<Settings, String> {
        s.patched(&v, ALL)
    }

    #[test]
    fn the_logo_stays_for_as_long_as_asked() {
        let s: Settings = serde_json::from_str(r#"{"name":"Roof"}"#).unwrap();
        assert_eq!(s.view(ALL)["screen"], json!({ "logo_seconds": 5 }));
        for n in [0, 60] {
            let s = patched(&s, json!({ "screen": { "logo_seconds": n } })).unwrap();
            assert_eq!(s.view(ALL)["screen"]["logo_seconds"], n);
        }
        for bad in [json!(61), json!(-1), json!(2.5), json!("5")] {
            assert!(patched(&s, json!({ "screen": { "logo_seconds": bad } })).is_err());
        }
        let blind = Radios { screen: false, ..ALL };
        assert!(s.view(blind).get("screen").is_none() && s.patched(&json!({ "screen": {} }), blind).is_err());
    }

    #[test]
    fn bluetooth_can_be_closed() {
        // Also for settings from before there was a choice.
        let s: Settings = serde_json::from_str(r#"{"name":"Roof"}"#).unwrap();
        assert!(s.bluetooth.connect);
        let s = patched(&s, json!({ "bluetooth": { "connect": false } })).unwrap();
        assert_eq!(s.view(ALL)["bluetooth"], json!({ "connect": false }));
        assert!(patched(&s, json!({ "bluetooth": { "connect": 1 } })).is_err() && patched(&s, json!({ "bluetooth": { "x": true } })).is_err());
        assert!(s.patched(&json!({ "bluetooth": {} }), Radios { sx1262: true, ..Default::default() }).is_err());
    }

    #[test]
    fn a_change_leaves_the_rest_alone() {
        let s = Settings::default();
        let jobs = json!([{ "mode": "meshcore", "channels": [869_618_000] }]);
        let t = patched(&s, json!({"name": " Roof ", "jobs": jobs, "wifi": {"ssid": "home", "password": "secret-one", "join": true}})).ok().unwrap();
        assert_eq!(t.name, "Roof");
        assert_eq!(t.task(ALL, Radio::Sx1262).unwrap().frequency_hz, Some(869_618_000));
        assert!(t.task(ALL, Radio::Wifi).is_none());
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
    fn options_have_defaults_and_are_shown() {
        let s = patched(&Settings::default(), json!({"jobs": [{"mode": "rid-wifi", "options": {"channel": "6"}}, {"mode": "pocsag"}]})).ok().unwrap();
        assert_eq!(s.task(ALL, Radio::Wifi).unwrap().wifi_channel(), Some(6));
        assert_eq!(s.view(ALL)["jobs"][1], json!({"mode": "pocsag", "channels": [], "options": {"speed": "1200"}}));
        assert!(patched(&s, s.view(ALL)).ok().unwrap() == s);
        let five = Radios { wifi_5ghz: true, ..ALL };
        assert!(s.patched(&json!({"jobs": [{"mode": "rid-wifi", "options": {"channel": "149"}}]}), five).is_ok());
        // Stored by another firmware version.
        let odd: Settings = serde_json::from_str(r#"{"jobs":[{"mode":"gone"},{"mode":"pocsag","options":{"speed":"9"}}]}"#).ok().unwrap();
        assert_eq!(odd.tasks(ALL), [modes::mode("pocsag").unwrap().task()]);
    }

    #[test]
    fn every_radio_works_until_somebody_chooses() {
        let ids = |r: Radios| Settings::default().tasks(r).into_iter().map(|t| t.mode.id).collect::<Vec<_>>();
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
            json!({"jobs": [{"mode": "fanet", "options": {"preset": "long-fast"}}]}),
            json!({"jobs": [{"mode": "pocsag", "options": {"speed": "300"}}]}),
            json!({"jobs": [{"mode": "pocsag", "options": {"speed": 1200}}]}),
            // Only a board with 5 GHz.
            json!({"jobs": [{"mode": "rid-wifi", "options": {"channel": "149"}}]}),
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
