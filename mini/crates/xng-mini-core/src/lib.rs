//! The part of xng-mini that knows nothing about chips: received frames in,
//! lines for `xng extern --format mini` out; and the settings with the
//! interface that changes them (`mini/API.md`). It builds for the host, so it
//! is tested there.
//!
//! The Remote ID parsers are xng's own crates in their `no_std` form.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod api;
pub mod auth;
mod bluetooth;
/// xng's table of drone makers, the very file: its crate needs `std`.
#[allow(dead_code)]
#[path = "../../../../crates/xng-types/src/drone_maker.rs"]
mod drone_maker;
pub mod dns;
mod hop;
pub mod http;
pub mod join;
mod line;
pub mod modes;
mod packets;
pub mod record;
mod rid;
mod settings;
pub mod slots;
mod throttle;
pub mod update;

pub use bluetooth::{Advert, Bluetooth};
pub use hop::Hopper;
pub use line::{AdvertLine, FrenchLine, Hex, LoraLine, Mac, MakerLine, RidLine};
pub use packets::{Taken, Unpacker};
pub use rid::{maker, remote_id, Found, RemoteId};
pub use settings::{Job, Radios, Settings, Wifi};
pub use throttle::Throttle;
