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
pub mod dns;
mod hop;
pub mod http;
pub mod join;
mod line;
pub mod modes;
pub mod record;
mod rid;
mod settings;
mod throttle;

pub use bluetooth::{Bluetooth, scan_commands};
pub use hop::Hopper;
pub use line::{FrenchLine, Hex, LoraLine, Mac, RidLine};
pub use rid::{remote_id, Found, RemoteId};
pub use settings::{Job, Radios, Settings, Wifi};
pub use throttle::Throttle;
