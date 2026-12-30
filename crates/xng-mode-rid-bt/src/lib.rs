//! Drone Remote ID over Bluetooth.
//!
//! ASTM F3411 and ASD-STAN EN 4709-002 broadcast Remote ID as Bluetooth LE
//! advertisements: one Open Drone ID message per Bluetooth 4 legacy
//! advertisement, or a message pack in a Bluetooth 5 extended advertisement
//! on the LE Coded PHY ("long range"). This crate is the Bluetooth transport:
//!
//! * [`ad`]: the service data (UUID 0xFFFA, application code 0x0D, message
//!   counter) inside an advertisement's AdvData.
//! * [`receiver`]: advertisements in, Remote ID frames out, with CRC and
//!   duplicate handling and loss accounting from the message counter.
//! * [`capture`], [`ll`], [`hci`]: reading advertisements from sniffer and
//!   host captures (pcap, pcapng, btsnoop), from a file or a live pipe.
//! * [`sdr`]: Remote ID from SDR IQ, on the LE 1M receiver of
//!   `xng-mode-bluetooth`.
//!
//! The Open Drone ID messages themselves are decoded by `xng-odid`.
//!
//! Without the default `std` feature this crate is `no_std` and holds only
//! [`ad`], [`adv`] and [`hci`], which is how the xng-mini firmware (`mini/`)
//! uses it.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub mod ad;
pub mod adv;
#[cfg(feature = "std")]
pub mod capture;
#[cfg(feature = "std")]
pub mod decoder;
pub mod hci;
#[cfg(feature = "std")]
pub mod ll;
#[cfg(feature = "std")]
pub mod receiver;
#[cfg(feature = "std")]
pub mod sdr;

pub use ad::{find_remote_id, RidServiceData};
pub use adv::{Advertisement, Origin, Phy};
#[cfg(feature = "std")]
pub use capture::{CaptureReader, CaptureStats};
#[cfg(feature = "std")]
pub use decoder::RidBtDecoder;
#[cfg(feature = "std")]
pub use receiver::{ReceiverStats, RidBtFrame, RidBtReceiver, Transport};
#[cfg(feature = "std")]
pub use sdr::RidBtChannelDecoder;
