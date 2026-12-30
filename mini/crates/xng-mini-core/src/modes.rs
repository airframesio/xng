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

/// One choice for a job. IDs are those of xng's own modes where it has one.
#[derive(Debug)]
pub struct Mode {
    pub id: &'static str,
    pub label: &'static str,
    /// `aviation`, `marine` or `other`, for grouping in an app.
    pub group: &'static str,
    pub radio: Radio,
    /// The first word of its serial lines; empty when it has several.
    pub line: &'static str,
    /// Where it is found, the default first. Empty: the radio finds its own
    /// way, or the option says.
    pub channels: &'static [Channel],
    /// Something else to set.
    pub option: Option<&'static Opt>,
}

#[derive(Debug)]
pub struct Channel {
    pub label: &'static str,
    pub config: Config,
}

#[derive(Debug)]
pub struct Opt {
    pub id: &'static str,
    pub label: &'static str,
    /// The default first.
    pub choices: &'static [Choice],
}

#[derive(Debug)]
pub struct Choice {
    pub value: &'static str,
    pub label: &'static str,
    /// Where it is found, in place of the mode's own.
    pub channels: &'static [Channel],
}

/// A mode as somebody has set it.
#[derive(Debug, Clone, Copy)]
pub struct Task {
    pub mode: &'static Mode,
    /// Which of its option's choices.
    pub choice: usize,
    pub frequency_hz: Option<u32>,
}

impl PartialEq for Task {
    fn eq(&self, o: &Self) -> bool {
        (self.mode.id, self.choice, self.frequency_hz) == (o.mode.id, o.choice, o.frequency_hz)
    }
}

const fn at(label: &'static str, config: Config) -> Channel {
    Channel { label, config }
}

const fn lora(khz: u32, spreading_factor: u8, bandwidth: Bandwidth, sync_word: u8, preamble_symbols: u16) -> Config {
    Config::Lora(LoraConfig { frequency_hz: khz * 1000, spreading_factor, bandwidth, sync_word, preamble_symbols })
}

const fn meshtastic(khz: u32, sf: u8, bandwidth: Bandwidth) -> Config {
    lora(khz, sf, bandwidth, 0x2B, 16)
}

const fn meshcore(khz: u32, sf: u8) -> Config {
    lora(khz, sf, Bandwidth::Khz62, 0x12, 32)
}

const fn aprs(frequency_hz: u32) -> Config {
    Config::Lora(LoraConfig { frequency_hz, spreading_factor: 12, bandwidth: Bandwidth::Khz125, sync_word: 0x12, preamble_symbols: 8 })
}

/// ADS-L on the M-band sends 100,000 chips a second, two for each bit.
const fn ads_l(khz: u32) -> Config {
    Config::Fsk(FskConfig {
        frequency_hz: khz * 1000,
        bit_rate: 100_000,
        deviation_hz: 50_000,
        filter: FskFilter::Khz234,
        preamble: true,
        sync_word: &[0x99, 0x95, 0xA6, 0x9A, 0x65],
        payload_len: 2 * (1 + ADS_L_MAX as u8),
    })
}

/// Longest ADS-L packet taken. Aircraft send 24 bytes; every packet costs the
/// time of the longest one, here 16 ms.
const ADS_L_MAX: usize = 96;

/// AIS. Its training bits, `0101...` before the NRZI coding, are `00110011...`
/// on air, and the same two bits later when the signal is upside down: the one
/// sync word finds both. What follows is taken for two time slots, long enough
/// for the ships' static data, and searched for frames afterwards.
const fn ais(khz: u32) -> Config {
    Config::Fsk(FskConfig {
        frequency_hz: khz * 1000,
        bit_rate: 9_600,
        deviation_hz: 2_400,
        filter: FskFilter::Khz19,
        preamble: false,
        sync_word: &[0x33, 0x33],
        payload_len: 64,
    })
}

const POCSAG_SYNC: [u8; 4] = (!0x7CD2_15D8u32).to_be_bytes();

/// One POCSAG batch behind its sync codeword. A 1 is the lower tone, the radio
/// calls the higher one 1. There is no preamble between batches.
const fn pocsag(hz: u32, bit_rate: u32) -> Config {
    Config::Fsk(FskConfig {
        frequency_hz: hz,
        bit_rate,
        deviation_hz: 4_500,
        filter: FskFilter::Khz19,
        preamble: false,
        sync_word: &POCSAG_SYNC,
        payload_len: 64,
    })
}

/// ATCS frames follow each other, each behind its frame sync; as with POCSAG a
/// 1 is the lower tone.
const fn atcs(hz: u32) -> Config {
    Config::Fsk(FskConfig {
        frequency_hz: hz,
        bit_rate: 4_800,
        deviation_hz: 1_800,
        filter: FskFilter::Khz19,
        preamble: false,
        sync_word: &[!0x07, !0x09, !0x2A, !0x44, !0x6F],
        payload_len: 255,
    })
}

/// The Wi-Fi radio goes round the channels drones use, or stays on one.
static WIFI_CHANNEL: Opt = Opt {
    id: "channel",
    label: "Wi-Fi channel",
    choices: &[
        plain("hop", "All in turn"),
        plain("1", "1"),
        plain("2", "2"),
        plain("3", "3"),
        plain("4", "4"),
        plain("5", "5"),
        plain("6", "6"),
        plain("7", "7"),
        plain("8", "8"),
        plain("9", "9"),
        plain("10", "10"),
        plain("11", "11"),
        plain("149", "149 (5 GHz)"),
        plain("153", "153 (5 GHz)"),
        plain("157", "157 (5 GHz)"),
        plain("161", "161 (5 GHz)"),
        plain("165", "165 (5 GHz)"),
    ],
};

const fn plain(value: &'static str, label: &'static str) -> Choice {
    Choice { value, label, channels: &[] }
}

/// The amateurs' own paging network; other networks' frequencies are local.
macro_rules! pocsag_speed {
    ($value:literal, $label:literal, $rate:literal) => {
        Choice { value: $value, label: $label, channels: &[at("DAPNET (amateur radio)", pocsag(439_987_500, $rate))] }
    };
}

/// Frequencies as Meshtastic's firmware picks them for its default channels:
/// 902 to 928 MHz in the US, 869.4 to 869.65 MHz in Europe.
macro_rules! meshtastic_preset {
    ($value:literal, $label:literal, $sf:literal, $us_khz:literal) => {
        Choice {
            value: $value,
            label: $label,
            channels: &[
                at("US", meshtastic($us_khz, $sf, Bandwidth::Khz250)),
                at("Europe", meshtastic(869_525, $sf, Bandwidth::Khz250)),
            ],
        }
    };
}

/// Everything xng-mini knows. Frequencies are the networks' own defaults, as
/// xng has them (`docs/notes/MESH.md`, `FANET.md`, `ADSL.md`, `ATCS.md`).
/// Each radio's first one is what a new board does.
pub const MODES: &[Mode] = &[
    Mode {
        id: RID_WIFI,
        label: "Drone Remote ID over Wi-Fi",
        group: "aviation",
        radio: Radio::Wifi,
        line: "",
        channels: &[],
        option: Some(&WIFI_CHANNEL),
    },
    Mode {
        id: WIFI_DRONES,
        label: "Drones over Wi-Fi, by ID or maker",
        group: "aviation",
        radio: Radio::Wifi,
        line: "",
        channels: &[],
        option: Some(&WIFI_CHANNEL),
    },
    Mode {
        id: RID_BT,
        label: "Drone Remote ID over Bluetooth",
        group: "aviation",
        radio: Radio::Bluetooth,
        line: "",
        channels: &[],
        option: None,
    },
    Mode { id: BLE, label: "All Bluetooth LE devices", group: "other", radio: Radio::Bluetooth, line: "", channels: &[], option: None },
    Mode {
        id: "fanet",
        label: "FANET",
        group: "aviation",
        radio: Radio::Sx1262,
        line: "fanet",
        channels: &[at("Europe", Config::Lora(LoraConfig::FANET_EU)), at("Americas and Oceania", Config::Lora(LoraConfig::FANET_US))],
        option: None,
    },
    Mode {
        id: "ads-l",
        label: "ADS-L",
        group: "aviation",
        radio: Radio::Sx1262,
        line: "ads_l",
        channels: &[at("Europe", ads_l(868_200)), at("Europe, second channel", ads_l(868_400))],
        option: None,
    },
    Mode {
        id: "ais",
        label: "AIS (ships)",
        group: "marine",
        radio: Radio::Sx1262,
        line: "ais",
        channels: &[at("Channel A", ais(161_975)), at("Channel B", ais(162_025))],
        option: None,
    },
    Mode {
        id: "meshtastic",
        label: "Meshtastic",
        group: "other",
        radio: Radio::Sx1262,
        line: "meshtastic",
        channels: &[],
        option: Some(&Opt {
            id: "preset",
            label: "Preset",
            choices: &[
                meshtastic_preset!("long-fast", "LongFast", 11, 906_875),
                meshtastic_preset!("medium-slow", "MediumSlow", 10, 914_875),
                meshtastic_preset!("medium-fast", "MediumFast", 9, 913_125),
                meshtastic_preset!("short-slow", "ShortSlow", 8, 920_625),
                meshtastic_preset!("short-fast", "ShortFast", 7, 918_875),
            ],
        }),
    },
    Mode {
        id: "meshcore",
        label: "MeshCore",
        group: "other",
        radio: Radio::Sx1262,
        line: "meshcore",
        channels: &[at("US", meshcore(910_525, 7)), at("Europe, narrow", meshcore(869_618, 8)), at("Australia, narrow", meshcore(916_575, 7))],
        option: None,
    },
    Mode {
        id: "aprs-lora",
        label: "APRS over LoRa",
        group: "other",
        radio: Radio::Sx1262,
        line: "aprs_lora",
        channels: &[at("Most countries", aprs(433_775_000)), at("United Kingdom", aprs(439_912_500))],
        option: None,
    },
    Mode {
        id: POCSAG,
        label: "POCSAG (pagers)",
        group: "other",
        radio: Radio::Sx1262,
        line: "pocsag",
        channels: &[],
        option: Some(&Opt {
            id: "speed",
            label: "Speed",
            choices: &[
                // Not 512: the SX1262 receives 600 bit/s and more.
                pocsag_speed!("1200", "1200 bit/s", 1200),
                pocsag_speed!("2400", "2400 bit/s", 2400),
            ],
        }),
    },
    Mode {
        id: "atcs",
        label: "ATCS (railroads)",
        group: "other",
        radio: Radio::Sx1262,
        line: "atcs",
        channels: &[
            at("North America, trackside", atcs(896_887_500)),
            at("North America, base stations", atcs(935_887_500)),
        ],
        option: None,
    },
];

pub const RID_WIFI: &str = "rid-wifi";
pub const WIFI_DRONES: &str = "wifi-drones";
pub const RID_BT: &str = "rid-bt";
pub const BLE: &str = "ble";
pub const POCSAG: &str = "pocsag";
/// What the SX1262 can tune.
pub const TUNABLE_HZ: core::ops::RangeInclusive<u32> = 150_000_000..=960_000_000;

pub fn mode(id: &str) -> Option<&'static Mode> {
    MODES.iter().find(|m| m.id == id)
}

impl Mode {
    pub fn choices(&self) -> &'static [Choice] {
        self.option.map_or(&[], |o| o.choices)
    }

    /// As a new board does it.
    pub fn task(&'static self) -> Task {
        Task { mode: self, choice: 0, frequency_hz: None }
    }
}

impl Choice {
    /// Not one a 2.4 GHz radio can do.
    pub fn needs_5ghz(&self) -> bool {
        self.wifi_channel().is_some_and(|c| c > 14)
    }

    fn wifi_channel(&self) -> Option<u8> {
        self.value.parse().ok()
    }
}

impl Task {
    pub fn channels(&self) -> &'static [Channel] {
        self.mode.choices().get(self.choice).map(|c| c.channels).filter(|c| !c.is_empty()).unwrap_or(self.mode.channels)
    }

    /// How to set the SX1262. A frequency that is none of the mode's own takes
    /// the rest from the nearest one.
    pub fn config(&self) -> Option<Config> {
        let Some(hz) = self.frequency_hz else { return self.channels().first().map(|c| c.config) };
        let mut config = self.channels().iter().map(|c| c.config).min_by_key(|c| c.frequency_hz().abs_diff(hz))?;
        match &mut config {
            Config::Lora(c) => c.frequency_hz = hz,
            Config::Fsk(c) => c.frequency_hz = hz,
        }
        Some(config)
    }

    /// The one Wi-Fi channel to stay on; `None`: all in turn.
    pub fn wifi_channel(&self) -> Option<u8> {
        self.mode.choices().get(self.choice).filter(|_| self.mode.radio == Radio::Wifi)?.wifi_channel()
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

    fn task(id: &str, choice: usize, frequency_hz: Option<u32>) -> Task {
        Task { mode: mode(id).unwrap(), choice, frequency_hz }
    }

    #[test]
    fn modes_are_unique_and_can_be_tuned() {
        for (i, m) in MODES.iter().enumerate() {
            assert!(MODES[..i].iter().all(|n| n.id != m.id));
            for choice in 0..m.choices().len().max(1) {
                let channels = Task { mode: m, choice, frequency_hz: None }.channels();
                assert_eq!(channels.is_empty(), m.radio != Radio::Sx1262, "{}", m.id);
                assert!(channels.iter().all(|c| TUNABLE_HZ.contains(&c.config.frequency_hz())), "{}", m.id);
            }
        }
    }

    #[test]
    fn a_frequency_of_ones_own_keeps_the_regions_parameters() {
        assert_eq!(task("fanet", 0, None).config(), Some(Config::Lora(LoraConfig::FANET_EU)));
        let us = LoraConfig { frequency_hz: 923_200_000, ..LoraConfig::FANET_US };
        assert_eq!(task("fanet", 0, Some(923_200_000)).config(), Some(Config::Lora(us)));
        assert_eq!(task(RID_WIFI, 0, None).config(), None);
        let Some(Config::Fsk(fast)) = task(POCSAG, 1, Some(152_480_000)).config() else { panic!() };
        assert_eq!((fast.bit_rate, fast.frequency_hz), (2_400, 152_480_000));
    }

    #[test]
    fn wifi_stays_on_a_chosen_channel() {
        assert_eq!(task(RID_WIFI, 0, None).wifi_channel(), None);
        assert_eq!(task(WIFI_DRONES, 6, None).wifi_channel(), Some(6));
        assert_eq!(task(POCSAG, 0, None).wifi_channel(), None);
        assert!(WIFI_CHANNEL.choices.last().unwrap().needs_5ghz() && !WIFI_CHANNEL.choices[11].needs_5ghz());
    }

    /// The firmware's rule: a hash of the preset's name picks the slot.
    #[test]
    fn meshtastic_presets_are_where_its_firmware_puts_them() {
        let presets = mode("meshtastic").unwrap().choices();
        for c in presets {
            let hash = c.label.bytes().fold(5381u32, |h, b| h.wrapping_mul(33).wrapping_add(b.into()));
            assert_eq!(c.channels[0].config.frequency_hz(), 902_125_000 + hash % 104 * 250_000, "{}", c.label);
        }
        assert_eq!(presets[0].channels[0].config, lora(906_875, 11, Bandwidth::Khz250, 0x2B, 16));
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
