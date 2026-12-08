//! Analog video receiver: PAL / NTSC composite video on an FM (or AM)
//! carrier, as sent by analog FPV drone video transmitters on 5.8 GHz and
//! 1.2 / 1.3 / 2.4 / 3.3 GHz.
//!
//! [`AtvDecoder`] takes the whole capture, tuned to the transmitter, and
//! reports when it locks to a video signal (which system, line and field
//! rate, interlace, color, sync polarity, signal-to-noise ratio, FM
//! deviation), keeps reporting while it holds, and hands out the pictures.
//!
//! * [`standard`]: PAL and NTSC timing.
//! * [`decoder`]: the receiver.
//! * [`channels`]: names of the FPV channels (band and number).
//! * [`modulate`]: a synthetic transmitter for tests and benchmarks.
//!
//! Written from the television standards (ITU-R BT.470 / BT.1700, SMPTE
//! 170M). No code from other decoders; see PROVENANCE.md.

pub mod channels;
pub mod decoder;
pub mod dsp;
pub mod modulate;
pub mod standard;

pub use decoder::{AtvConfig, AtvDecoder, AtvEvent, Demod, VideoFrame, VideoReport, MIN_SAMPLE_RATE, STATUS_INTERVAL_S};
pub use standard::Standard;
