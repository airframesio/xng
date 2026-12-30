//! Joining a Wi-Fi network: which ones are near, and how it went.

use alloc::{string::String, vec::Vec};
use serde_json::{json, Value};

/// How it stands with the network in the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Join {
    /// The board joins none.
    #[default]
    Off,
    Joining,
    /// Joined, and it has an address.
    Joined,
    /// It keeps trying, unless the board is in setup mode.
    Failed(Why),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Why {
    Password = 1,
    NotFound = 2,
    /// Joined, but the network gave it no address.
    NoAddress = 3,
    Other = 4,
}

impl Why {
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Password),
            2 => Some(Self::NotFound),
            3 => Some(Self::NoAddress),
            4 => Some(Self::Other),
            _ => None,
        }
    }
}

impl Join {
    /// `network` in `status`.
    pub fn view(self) -> Value {
        let (state, error) = match self {
            Self::Off => ("off", None),
            Self::Joining => ("joining", None),
            Self::Joined => ("joined", None),
            Self::Failed(Why::Password) => ("failed", Some("password")),
            Self::Failed(Why::NotFound) => ("failed", Some("not_found")),
            Self::Failed(Why::NoAddress) => ("failed", Some("no_address")),
            Self::Failed(Why::Other) => ("failed", Some("other")),
        };
        json!({ "state": state, "error": error })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Open,
    Password,
    /// Company log-ins, WEP, and WPA3 without WPA2.
    Unsupported,
}

/// An access point.
#[derive(Debug, Clone)]
pub struct Found {
    pub ssid: String,
    pub rssi_dbm: i8,
    pub channel: u8,
    pub security: Security,
}

/// Most networks listed. The answer has to fit in memory.
const MOST: usize = 24;

/// One entry per name, the strongest first; those that hide theirs are left
/// out.
pub fn networks(mut found: Vec<Found>) -> Vec<Found> {
    found.sort_by_key(|f| -(f.rssi_dbm as i16));
    let mut out: Vec<Found> = Vec::new();
    for f in found {
        if !f.ssid.is_empty() && out.len() < MOST && !out.iter().any(|o| o.ssid == f.ssid) {
            out.push(f);
        }
    }
    out
}

/// The answer to `GET wifi/networks`.
pub fn list(scanning: bool, networks: &[Found]) -> Value {
    let one = |f: &Found| {
        let security = match f.security {
            Security::Open => "open",
            Security::Password => "password",
            Security::Unsupported => "unsupported",
        };
        json!({ "ssid": f.ssid, "rssi_dbm": f.rssi_dbm, "channel": f.channel, "security": security })
    };
    json!({ "scanning": scanning, "networks": networks.iter().map(one).collect::<Vec<_>>() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_each_network_once() {
        let f = |ssid: &str, rssi_dbm| Found { ssid: ssid.into(), rssi_dbm, channel: 6, security: Security::Password };
        let got = networks(vec![f("home", -80), f("", -30), f("café", -70), f("home", -50)]);
        let got: Vec<_> = got.iter().map(|f| (f.ssid.as_str(), f.rssi_dbm)).collect();
        assert_eq!(got, [("home", -50), ("café", -70)]);
        let many = (0..60).map(|i| f(&format!("n{i}"), -i)).collect();
        assert_eq!(networks(many).len(), MOST);
    }

    #[test]
    fn a_reason_survives_a_restart() {
        for why in [Why::Password, Why::NotFound, Why::NoAddress, Why::Other] {
            assert_eq!(Why::from_code(why as u8), Some(why));
        }
        assert_eq!(Why::from_code(0), None);
        assert_eq!(Join::Failed(Why::Password).view(), json!({ "state": "failed", "error": "password" }));
    }
}
