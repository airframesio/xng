//! 802.11a/g OFDM receiver (20 MHz channel, 6 to 54 Mbit/s) for SDR IQ,
//! with a modulator for tests.
//!
//! Status: **validated by loopback only.** The receiver decodes what this
//! crate's own modulator produces, across all eight rates, with noise,
//! carrier offset and multipath. It has not been run against a recording
//! of a real 802.11 transmitter, because none was available. The PHY
//! parameters were written from memory of IEEE 802.11 clause 17 (see
//! PROVENANCE.md for which of them have an independent check), so an
//! error shared by modulator and receiver would not show in these tests.
//!
//! Input must be sampled at exactly 20 MS/s and centred on the channel.

pub mod coding;
mod phy;

pub use coding::{fcs_ok, Rate, RATES};
pub use phy::{modulate, OfdmFrame, OfdmReceiver, OfdmStats, SAMPLE_RATE};
