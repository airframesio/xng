//! WSPR (Weak Signal Propagation Reporter) decoder for xng.

pub mod channel;
pub mod decode;
pub mod fano;
pub mod protocol;

pub use channel::{
    details, to_message, WsprChannelDecoder, WsprDecoded, CHANNEL_PASSBAND_HZ, CHANNEL_RATE,
};
pub use decode::{Aid, Decode, Decoder, Options, Session};
pub use protocol::{CallHash, Unpacked};
