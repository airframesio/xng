//! The part of xng-mini that knows nothing about chips: received frames in,
//! lines for `xng extern --format mini` out. It builds for the host, so it is
//! tested there.
//!
//! The Remote ID parsers are xng's own crates in their `no_std` form.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod hop;
mod line;
mod rid;
mod throttle;

pub use hop::Hopper;
pub use line::{FanetLine, Hex, Mac, RidLine};
pub use rid::{remote_id, RemoteId};
pub use throttle::Throttle;
