//! What a board can listen for, and on which of its radios.

use alloc::vec::Vec;
use xng_mini_sx1262::{Bandwidth, Config, FskConfig, FskFilter, LoraConfig};

/// The radios a board can have. Each does one job at a time; all work at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Radio {
    Wifi,
    Bluetooth,
    Sx1262,
}

/// One choice for a job. IDs are those of xng's own modes.
#[derive(Debug)]
pub struct Mode {
    pub id: &'static str,
    pub label: &'static str,
    /// `aviation`, `marine` or `other`, for grouping in an app.
    pub group: &'static str,
    pub radio: Radio,
    /// The first word of its serial lines; empty for Remote ID, which has one
    /// per transport.
    pub line: &'static str,
    /// Where it is found, the default first. Empty: the radio finds its own way.
    pub channels: &'static [Channel],
}

#[derive(Debug)]
pub struct Channel {
    pub label: &'static str,
    pub config: Config,
}

const fn at(label: &'static str, config: Config) -> Channel {
    Channel { label, config }
}

const fn lora(khz: u32, spreading_factor: u8, bandwidth: Bandwidth, sync_word: u8, preamble_symbols: u16) -> Config {
    Config::Lora(LoraConfig { frequency_hz: khz * 1000, spreading_factor, bandwidth, sync_word, preamble_symbols })
}

/// LongFast, the default preset.
const fn meshtastic(khz: u32) -> Config {
    lora(khz, 11, Bandwidth::Khz250, 0x2B, 16)
}

const fn meshcore(khz: u32, sf: u8) -> Config {
    lora(khz, sf, Bandwidth::Khz62, 0x12, 32)
}

/// ADS-L on the M-band sends 100,000 chips a second, two for each bit.
const fn ads_l(khz: u32) -> Config {
    Config::Fsk(FskConfig {
        frequency_hz: khz * 1000,
        bit_rate: 100_000,
        deviation_hz: 50_000,
        filter: FskFilter::Khz234,
        sync_word: &[0x99, 0x95, 0xA6, 0x9A, 0x65],
        payload_len: 2 * (1 + ADS_L_MAX as u8),
    })
}

/// Longest ADS-L packet taken. Aircraft send 24 bytes; every packet costs the
/// time of the longest one, here 16 ms.
const ADS_L_MAX: usize = 96;

/// Everything xng-mini knows. Frequencies are the networks' own defaults, as
/// xng has them (`docs/notes/MESH.md`, `FANET.md`, `ADSL.md`).
pub const MODES: &[Mode] = &[
    Mode { id: RID_WIFI, label: "Drone Remote ID over Wi-Fi", group: "aviation", radio: Radio::Wifi, line: "", channels: &[] },
    Mode { id: RID_BT, label: "Drone Remote ID over Bluetooth", group: "aviation", radio: Radio::Bluetooth, line: "", channels: &[] },
    Mode {
        id: "fanet",
        label: "FANET",
        group: "aviation",
        radio: Radio::Sx1262,
        line: "fanet",
        channels: &[at("Europe", Config::Lora(LoraConfig::FANET_EU)), at("Americas and Oceania", Config::Lora(LoraConfig::FANET_US))],
    },
    Mode {
        id: "ads-l",
        label: "ADS-L",
        group: "aviation",
        radio: Radio::Sx1262,
        line: "ads_l",
        channels: &[at("Europe", ads_l(868_200)), at("Europe, second channel", ads_l(868_400))],
    },
    Mode {
        id: "meshtastic",
        label: "Meshtastic (LongFast)",
        group: "other",
        radio: Radio::Sx1262,
        line: "meshtastic",
        channels: &[at("US", meshtastic(906_875)), at("Europe", meshtastic(869_525))],
    },
    Mode {
        id: "meshcore",
        label: "MeshCore",
        group: "other",
        radio: Radio::Sx1262,
        line: "meshcore",
        channels: &[at("US", meshcore(910_525, 7)), at("Europe, narrow", meshcore(869_618, 8)), at("Australia, narrow", meshcore(916_575, 7))],
    },
];

pub const RID_WIFI: &str = "rid-wifi";
pub const RID_BT: &str = "rid-bt";
/// What the SX1262 can tune.
pub const TUNABLE_HZ: core::ops::RangeInclusive<u32> = 150_000_000..=960_000_000;

pub fn mode(id: &str) -> Option<&'static Mode> {
    MODES.iter().find(|m| m.id == id)
}

impl Mode {
    /// How to set the SX1262. A frequency that is none of the mode's own takes
    /// the rest from the nearest one.
    pub fn config(&self, frequency_hz: Option<u32>) -> Option<Config> {
        let Some(hz) = frequency_hz else { return self.channels.first().map(|c| c.config) };
        let mut config = self.channels.iter().map(|c| c.config).min_by_key(|c| c.frequency_hz().abs_diff(hz))?;
        match &mut config {
            Config::Lora(c) => c.frequency_hz = hz,
            Config::Fsk(c) => c.frequency_hz = hz,
        }
        Some(config)
    }
}

/// The ADS-L packet (without its length byte) in the bytes the radio took
/// after the sync word: two chips per bit, `01` for a one. Bits hit by noise
/// are guessed; xng checks the packet's own checksum and repairs what it can.
pub fn ads_l_packet(chips: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = chips.chunks_exact(2).map(|c| {
        let pairs = u16::from_be_bytes([c[0], c[1]]);
        // The second chip of a pair is the bit.
        (0..8).fold(0u8, |b, i| b << 1 | (pairs >> (14 - 2 * i) & 1) as u8)
    });
    let len = bytes.next()? as usize;
    let packet: Vec<u8> = bytes.take(len).collect();
    // The shortest is a header, one word and a CRC-24.
    (len >= 8 && packet.len() == len).then_some(packet)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_are_unique_and_their_channels_in_band() {
        for (i, m) in MODES.iter().enumerate() {
            assert!(MODES[..i].iter().all(|n| n.id != m.id));
            assert_eq!(m.channels.is_empty(), m.radio != Radio::Sx1262);
            for c in m.channels {
                assert!((863_000_000..928_000_000).contains(&c.config.frequency_hz()), "{}", m.id);
            }
        }
    }

    #[test]
    fn a_frequency_of_ones_own_keeps_the_regions_parameters() {
        let fanet = mode("fanet").unwrap();
        assert_eq!(fanet.config(None), Some(Config::Lora(LoraConfig::FANET_EU)));
        assert_eq!(fanet.config(Some(923_200_000)), Some(Config::Lora(LoraConfig { frequency_hz: 923_200_000, ..LoraConfig::FANET_US })));
        assert_eq!(mode(RID_WIFI).unwrap().config(None), None);
    }

    #[test]
    fn unpacks_an_ads_l_packet() {
        let packet: Vec<u8> = (0..24).collect();
        let mut chips = Vec::new();
        for byte in [24].iter().chain(&packet) {
            let coded = (0..8).fold(0u16, |w, i| w << 2 | if byte >> (7 - i) & 1 == 1 { 0b01 } else { 0b10 });
            chips.extend(coded.to_be_bytes());
        }
        // The chips xng's ADS-L tests give for the length byte.
        assert_eq!(chips[..2], [0xA9, 0x6A]);
        let sent = chips.len();
        chips.resize(2 * (1 + ADS_L_MAX), 0x5A);
        assert_eq!(ads_l_packet(&chips), Some(packet));
        assert_eq!(ads_l_packet(&chips[..sent - 2]), None);
        assert_eq!(ads_l_packet(&[0x55; 194]), None);
        assert_eq!(ads_l_packet(&[]), None);
    }
}
