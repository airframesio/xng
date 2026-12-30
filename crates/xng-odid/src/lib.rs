//! Open Drone ID message layer (ASTM F3411-22a / ASD-STAN prEN 4709-002).
//!
//! Broadcast Remote ID is one 25-byte message format carried over four
//! radio transports: Bluetooth 4 legacy advertising (one message per
//! advertisement), Bluetooth 5 long range, Wi-Fi NAN and Wi-Fi beacon
//! (each carrying a message pack). This crate is the part they share and
//! does no I/O:
//!
//! - [`parse_message`] / [`parse_messages`]: bytes to typed [`OdidMessage`]s,
//!   with a message pack flattened into its members.
//! - [`Tracker`]: folds what one transmitter sends over time (IDs, position,
//!   operator, authentication pages) into a single [`DroneState`], and flags
//!   broadcasts that contradict themselves ([`Anomaly`]).
//! - [`to_message`]: the normalized [`xng_types::Message`] with the common
//!   drone details every xng output and the dashboard read.
//!
//! A transport hands over the bytes that follow its own framing (after the
//! message counter byte) and the sender address; see `PROVENANCE.md` for
//! sources and `tests/` for the reference corpus.
//!
//! Without the default `std` feature this crate is `no_std` and holds only the
//! parsers, which is how the xng-mini firmware (`mini/`) uses it.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::{format, string::String, vec::Vec};

mod fields;
#[cfg(feature = "std")]
mod message;
mod parse;
#[cfg(feature = "std")]
mod track;

pub use fields::*;
#[cfg(feature = "std")]
pub use message::{to_message, PROTOCOL};
pub use parse::{parse_message, parse_messages, OdidError};
#[cfg(feature = "std")]
pub use track::{Anomaly, AuthData, DroneState, Tracker};

/// Size of one Open Drone ID message on every transport.
pub const MESSAGE_LEN: usize = 25;
/// Most messages a pack may carry (F3411-22a).
pub const PACK_MAX_MESSAGES: usize = 9;
/// Header nibble of a message pack.
pub const MSG_TYPE_PACK: u8 = 0xF;
/// Seconds between the Unix epoch and 2019-01-01T00:00:00Z, the epoch of the
/// 32-bit System and Authentication timestamps.
pub const EPOCH_2019_UNIX_S: i64 = 1_546_300_800;

/// The radio transport a frame arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    /// Bluetooth 4 legacy advertising: one message per advertisement.
    BtLegacy,
    /// Bluetooth 5 long range (coded PHY) extended advertising.
    BtLongRange,
    /// Wi-Fi Neighbor Awareness Networking service discovery frame.
    WifiNan,
    /// Wi-Fi beacon vendor-specific element.
    WifiBeacon,
    #[default]
    Unknown,
}

impl Transport {
    pub fn as_str(&self) -> &'static str {
        match self {
            Transport::BtLegacy => "bt_legacy",
            Transport::BtLongRange => "bt_long_range",
            Transport::WifiNan => "wifi_nan",
            Transport::WifiBeacon => "wifi_beacon",
            Transport::Unknown => "unknown",
        }
    }
}

/// What one received advertisement or 802.11 frame carried.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Frame {
    pub transport: Transport,
    /// Transmitter address (Bluetooth advertiser address or 802.11 source).
    pub sender: Option<[u8; 6]>,
    /// The transport's message counter byte.
    pub counter: Option<u8>,
    pub messages: Vec<OdidMessage>,
}

impl Frame {
    /// Parse the bytes after the transport's counter byte: a single message
    /// or a message pack.
    pub fn parse(
        transport: Transport,
        sender: Option<[u8; 6]>,
        counter: Option<u8>,
        bytes: &[u8],
    ) -> Result<Self, OdidError> {
        Ok(Self { transport, sender, counter, messages: parse_messages(bytes)? })
    }

    /// The sender address as `aa:bb:cc:dd:ee:ff`.
    pub fn sender_str(&self) -> Option<String> {
        self.sender.map(|m| {
            m.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
        })
    }
}
