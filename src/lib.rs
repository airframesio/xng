//! xng — next-generation multi-mode SDR decoder, as a library.
//!
//! The `xng` binary is a thin CLI over this crate. Other front ends (the
//! desktop app) embed the same decode runtime through [`engine`], so every
//! front end shares one decode path and one set of outputs.

pub mod airband;
pub mod beam;
pub mod bus;
pub mod commands;
pub mod doppler_locate;
pub mod drone_handoff;
pub mod engine;
pub mod freq;
pub mod outputs;
pub mod radio_stats;
pub mod runtime;
pub mod satmap;
pub mod shared_capture;
pub mod fpv_scan;
pub mod sonde_scan;
pub mod sdr_args;
pub mod sdr_defaults;
pub mod sdr_open;
pub mod sdr_open_native;
pub mod tui;
pub mod tuning;
pub mod video;
