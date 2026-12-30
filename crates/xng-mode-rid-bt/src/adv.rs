//! The receiver-neutral view of one received advertisement. Every input
//! (a link-layer sniffer capture, a host HCI trace, an SDR demodulator) is
//! reduced to this before the Remote ID layer looks at it.

use alloc::{format, string::String, vec::Vec};
use serde::Serialize;

/// The physical layer an advertisement was received on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phy {
    /// LE 1M (uncoded, 1 Mbit/s).
    Le1M,
    /// LE 2M (uncoded, 2 Mbit/s; secondary channels only).
    Le2M,
    /// LE Coded, S=2 (500 kbit/s).
    CodedS2,
    /// LE Coded, S=8 (125 kbit/s): the "long range" Remote ID uses.
    CodedS8,
    /// LE Coded, coding scheme not reported (a host HCI trace does not say).
    Coded,
    Unknown,
}

impl Phy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Phy::Le1M => "le_1m",
            Phy::Le2M => "le_2m",
            Phy::CodedS2 => "le_coded_s2",
            Phy::CodedS8 => "le_coded_s8",
            Phy::Coded => "le_coded",
            Phy::Unknown => "unknown",
        }
    }

    pub fn is_coded(&self) -> bool {
        matches!(self, Phy::CodedS2 | Phy::CodedS8 | Phy::Coded)
    }
}

/// Where an advertisement was observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Off-air link-layer packet (sniffer or SDR): CRC and channel are known.
    LinkLayer,
    /// Host controller report: the controller already checked the CRC and
    /// (usually) filtered duplicates.
    Hci,
}

/// One received advertisement, reduced to what Remote ID needs.
#[derive(Debug, Clone, PartialEq)]
pub struct Advertisement {
    /// Receive time, seconds since the Unix epoch, when the source has one.
    pub time: Option<f64>,
    /// Advertiser address, most significant byte first (as printed).
    pub sender: Option<[u8; 6]>,
    /// The advertiser address is a random (not public) address.
    pub sender_random: bool,
    /// A legacy (Bluetooth 4) advertising PDU rather than an extended one.
    pub legacy: bool,
    /// PHY the PDU that carried the data was received on.
    pub phy: Phy,
    /// Link-layer channel index (37-39 primary, 0-36 secondary), when known.
    pub channel: Option<u8>,
    /// Received signal strength in dBm, when the receiver reports it.
    pub rssi_dbm: Option<f32>,
    /// Whether the PDU's CRC was good.
    pub crc_ok: bool,
    /// Extended advertising: set ID and data ID (the ADI field).
    pub adi: Option<(u8, u16)>,
    pub origin: Origin,
    /// The advertising data (AD structures).
    pub adv_data: Vec<u8>,
}

impl Advertisement {
    /// RF center frequency of the channel the advertisement was heard on.
    pub fn frequency_hz(&self) -> Option<u64> {
        self.channel.and_then(channel_frequency_hz)
    }
}

/// Center frequency of a link-layer channel index (Core Vol 6 Part B §1.4.1).
pub fn channel_frequency_hz(channel: u8) -> Option<u64> {
    let rf = match channel {
        37 => 0,
        38 => 12,
        39 => 39,
        0..=10 => channel as u64 + 1,
        11..=36 => channel as u64 + 2,
        _ => return None,
    };
    Some(2_402_000_000 + rf * 2_000_000)
}

/// Link-layer channel index of an RF channel number (0 = 2402 MHz, 2 MHz
/// steps), the form the pcap link-layer pseudo-header uses.
pub fn rf_channel_to_index(rf: u8) -> Option<u8> {
    match rf {
        0 => Some(37),
        12 => Some(38),
        39 => Some(39),
        1..=11 => Some(rf - 1),
        13..=38 => Some(rf - 2),
        _ => None,
    }
}

/// Format an address the usual way, `aa:bb:cc:dd:ee:ff`.
pub fn format_addr(addr: &[u8; 6]) -> String {
    addr.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_map() {
        assert_eq!(channel_frequency_hz(37), Some(2_402_000_000));
        assert_eq!(channel_frequency_hz(38), Some(2_426_000_000));
        assert_eq!(channel_frequency_hz(39), Some(2_480_000_000));
        assert_eq!(channel_frequency_hz(0), Some(2_404_000_000));
        assert_eq!(channel_frequency_hz(10), Some(2_424_000_000));
        assert_eq!(channel_frequency_hz(11), Some(2_428_000_000));
        assert_eq!(channel_frequency_hz(36), Some(2_478_000_000));
        assert_eq!(channel_frequency_hz(40), None);
        for ch in 0..40u8 {
            let f = channel_frequency_hz(ch).unwrap();
            let rf = ((f - 2_402_000_000) / 2_000_000) as u8;
            assert_eq!(rf_channel_to_index(rf), Some(ch));
        }
    }
}
