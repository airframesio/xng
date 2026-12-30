//! Displays: screens xng can put content on, including ones that cannot run
//! our own firmware.
//!
//! The same three steps serve every sender (xng, xng-mini, Airwaves OS and
//! the Airwaves apps):
//!
//! 1. Say *what* to show as a [`Card`]: an icon, a value, and a title and
//!    detail for screens with room. A card knows nothing about any screen.
//! 2. Draw it with [`draw`] on anything that implements [`Canvas`], at
//!    whatever size that is, or get whole pictures from [`frames`]. Text too
//!    wide for a small screen scrolls.
//! 3. For a screen with its own firmware, [`Protocol`] turns the pictures
//!    into the messages that screen understands. Sending them is up to the
//!    caller: nothing here does I/O, so it runs on a chip as well as a PC.
//!
//! A screen that comes online starts with the Airframes [`logo`].
//!
//! [`MODELS`] lists the known displays.
#![no_std]
extern crate alloc;

mod card;
pub mod divoom;
mod font;
mod frame;
mod logo;
mod model;
pub mod pixoo;

pub use card::{draw, frames, steps, Card, Icon, SCROLL_MS};
pub use frame::{Canvas, Frame, Rgb, TimedFrame};
pub use logo::{draw_logo, logo};
pub use model::{model, Link, Model, Protocol, MODELS};

/// Why a picture could not be turned into messages for a display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The picture is not the display's size.
    Size,
    /// Nothing to show.
    Empty,
    /// The animation does not fit in one upload.
    TooLong,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Error::Size => "the picture is not the display's size",
            Error::Empty => "no picture to show",
            Error::TooLong => "the animation is too long for the display",
        })
    }
}

impl core::error::Error for Error {}
