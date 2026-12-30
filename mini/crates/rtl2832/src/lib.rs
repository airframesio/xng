// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sets up and tunes an RTL-SDR dongle (RTL2832U with an R820T, R828D or R828S
//! tuner, RTL-SDR Blog V4 and V4L included).
//!
//! This is <https://github.com/ccostes/rtl-sdr-rs> 0.4.8 with its USB library
//! replaced by the [`Usb`] trait, so that it runs where nusb does not, such as
//! on an ESP32-P4. Reading samples is up to the caller: they come from bulk
//! endpoint 0x81. Removed: the asynchronous reader, sensors, test mode and
//! changing crystal frequencies.

#[allow(dead_code)]
mod constants;
mod device;
mod r82xx;
mod rtlsdr;
mod tuners;

pub use constants::{UsbDeviceSignature, KNOWN_DEVICES};
pub use rtlsdr::RtlSdr;

pub type Result<T> = std::result::Result<T, String>;

/// Vendor control transfers on endpoint 0. Request types are 0xC0 in and 0x40
/// out; the request number is 0.
pub trait Usb {
    /// Returns how many bytes came.
    fn read_control(&self, value: u16, index: u16, buf: &mut [u8]) -> Result<usize>;
    fn write_control(&self, value: u16, index: u16, data: &[u8]) -> Result<usize>;
    /// The manufacturer and product names. Blog V4 dongles are told by them.
    fn strings(&self) -> (Option<String>, Option<String>);
}

pub fn is_known_device(vid: u16, pid: u16) -> bool {
    KNOWN_DEVICES.iter().any(|d| (d.vid, d.pid) == (vid, pid))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunerGain {
    Auto,
    /// Tenths of a dB.
    Manual(i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectSampleMode {
    Off,
    On,
    /// The other ADC input, where the RTL-SDR Blog V3 has its HF antenna.
    OnSwap,
}

/// RTL-SDR Blog dongle variants, identified by the USB manufacturer string
/// `RTLSDRBlog` and the product string. Both have a 28.8 MHz upconverter and
/// switch inputs with GPIO5.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum BlogModel {
    /// Any other dongle (including the V3).
    None,
    /// `Blog V4`: R828D tuner, three inputs (HF / VHF / UHF) and notch filters.
    V4,
    /// `Blog V4L` (V4 Lite): R828S tuner, which answers as an R820T; two inputs (HF / UHF).
    V4L,
}

impl std::fmt::Display for BlogModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            BlogModel::None => "-",
            BlogModel::V4 => "V4",
            BlogModel::V4L => "V4L",
        })
    }
}
