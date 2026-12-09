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

pub mod ad;
pub mod adv;
pub mod capture;
pub mod decoder;
pub mod hci;
pub mod ll;
pub mod receiver;
pub mod sdr;

pub use ad::{find_remote_id, RidServiceData};
pub use adv::{Advertisement, Origin, Phy};
pub use capture::{CaptureReader, CaptureStats};
pub use decoder::RidBtDecoder;
pub use receiver::{ReceiverStats, RidBtFrame, RidBtReceiver, Transport};
pub use sdr::RidBtChannelDecoder;
