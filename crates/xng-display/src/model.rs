use crate::{divoom, pixoo, Error, TimedFrame};
use alloc::vec::Vec;

/// How a display is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Link {
    /// Bluetooth Classic serial port (RFCOMM). Needs a Classic radio: the
    /// ESP32-S3, C5 and other LE-only chips do not have one.
    BluetoothSerial {
        /// The usual RFCOMM channel.
        channel: u8,
    },
    /// The local network, over HTTP.
    Network,
}

/// The language a display speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Protocol {
    /// See [`divoom`].
    Divoom,
    /// See [`pixoo`].
    Pixoo,
}

impl Protocol {
    /// The messages that put up one picture, or play an animation until
    /// something else is shown.
    pub fn show(self, frames: &[TimedFrame]) -> Result<Vec<Vec<u8>>, Error> {
        match self {
            Protocol::Divoom => divoom::show(frames),
            Protocol::Pixoo => pixoo::show(frames),
        }
    }

    /// The message that sets the brightness, 0 to 100.
    pub fn brightness(self, percent: u8) -> Vec<u8> {
        match self {
            Protocol::Divoom => divoom::brightness(percent),
            Protocol::Pixoo => pixoo::brightness(percent),
        }
    }

    /// The message that hands the screen back to the display's own content.
    pub fn release(self) -> Vec<u8> {
        match self {
            Protocol::Divoom => divoom::clock(),
            Protocol::Pixoo => pixoo::channel(0),
        }
    }
}

/// A display xng knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Model {
    /// As written in settings.
    pub id: &'static str,
    pub name: &'static str,
    pub width: u16,
    pub height: u16,
    pub link: Link,
    pub protocol: Protocol,
    /// What its Bluetooth name starts with, lower case, when it has one.
    pub bluetooth_name: Option<&'static str>,
}

/// Every display xng knows.
pub const MODELS: &[Model] = &[
    Model {
        id: "timebox-evo",
        name: "Divoom Timebox-Evo",
        width: 16,
        height: 16,
        link: Link::BluetoothSerial { channel: 1 },
        protocol: Protocol::Divoom,
        bluetooth_name: Some("timebox-evo"),
    },
    Model {
        id: "pixoo-64",
        name: "Divoom Pixoo 64",
        width: 64,
        height: 64,
        link: Link::Network,
        protocol: Protocol::Pixoo,
        bluetooth_name: None,
    },
];

/// The display with this id.
pub fn model(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.id.eq_ignore_ascii_case(id))
}
