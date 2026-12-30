//! Drone Remote ID over Wi-Fi beacons.
//!
//! Remote ID modules and drones announce themselves in ordinary 802.11
//! beacons: a vendor-specific element carries an Open Drone ID message
//! pack (ASTM F3411-22a, ASD-STAN EN 4709-002) or, on older French
//! equipment, the national "signalement électronique" record. This crate
//! finds those elements in 802.11 frames and turns them into normalized
//! drone messages.
//!
//! ```text
//! pcap / pcapng ───────────┐
//! monitor-mode interface ──┼─► xng_wifi::WifiFrame ─► [beacon::extract]
//! SDR IQ ─► xng_wifi::dsss ┘        │
//!                                   ├─ FA-0B-BC / 0x0D ─► xng_odid (F3411 messages)
//!                                   └─ 6A-5C-35 / 0x01 ─► [france::FrenchBeacon]
//!                                              ▼
//!                               xng_types::Message (MessageBody::Drone)
//! ```
//!
//! The 802.11 input layer lives in `xng-wifi` and the F3411 message layer
//! in `xng-odid`; both are shared with the other drone modes. See
//! PROVENANCE.md for sources and the reference decoders this is tested
//! against.
//!
//! Without the default `std` feature this crate is `no_std` and holds only
//! [`beacon`] and [`france`], which is how the xng-mini firmware (`mini/`)
//! uses it.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub mod beacon;
#[cfg(feature = "std")]
mod decoder;
pub mod france;

#[cfg(feature = "std")]
pub use decoder::*;
/// The maker table, shared with the Bluetooth receiver.
#[cfg(feature = "std")]
pub use xng_types::drone_maker as maker;
