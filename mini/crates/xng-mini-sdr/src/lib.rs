//! xng for small chips.
//!
//! xng's decoders behind a front end cheap enough for a microcontroller, with
//! the settings, web API and outputs a stand-alone receiver needs. A board
//! implements [`device::Platform`] and [`device::Radio`]; `esp32-p4/` is the
//! first. The `xng-mini-sdr-sim` binary is the same device on a computer, playing a
//! recording.

pub mod aero;
pub mod bank;
pub mod config;
pub mod device;
pub mod fastmath;
pub mod flex;
pub mod http;
pub mod modes;
pub mod navtex;
pub mod outputs;
pub mod sonde;
#[doc(hidden)]
pub mod testkit;
pub mod uat;

use modes::Iq;

/// 8-bit samples as an RTL-SDR sends them: I then Q, 127.5 is zero.
pub fn to_iq(bytes: &[u8], out: &mut Vec<Iq>) {
    out.clear();
    out.extend(
        bytes
            .as_chunks::<2>().0.iter()
            .map(|c| Iq::new((c[0] as f32 - 127.5) * (1.0 / 127.5), (c[1] as f32 - 127.5) * (1.0 / 127.5))),
    );
}
