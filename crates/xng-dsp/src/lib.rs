//! DSP primitives for xng's decode cores.
//!
//! Everything here is implemented from textbook DSP (harris, Lyons,
//! Proakis) and public standards documents — no code derived from
//! GPL-licensed decoders. See `docs/ARCHITECTURE.md` §6 (provenance rules).

pub mod channelized_ddc;
pub mod channelizer;
pub mod checksum;
pub mod ddc;
pub mod fastconv;
pub mod fir;
pub mod nco;
pub mod resample;
pub mod rs;
pub mod scramble;
pub mod shared_ddc;
pub mod threads;
pub mod viterbi;
pub mod window;

pub use channelized_ddc::ChannelizedDdc;
pub use channelizer::{Oversample, PfbChannelizer};
pub use ddc::Ddc;
pub use fastconv::{BlockTransform, FastConvDdc, FastConvPlan};
pub use fir::{lowpass_taps, rrc_taps, Fir};
pub use nco::Nco;
pub use resample::Resampler;
pub use shared_ddc::SharedDdc;
pub use threads::{decode_threads, set_decode_threads};

pub type IqSample = num_complex::Complex<f32>;
