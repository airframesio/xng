//! The Airframes logo: an aircraft in a dark A on a violet tile. Redrawn from
//! the original artwork for screens with few pixels.

use crate::{Canvas, Frame, Rgb, TimedFrame};
use alloc::{vec, vec::Vec};

/// The A at 16x16, by hand.
const SMALL: [u16; 16] = [
    0b0000000000000000,
    0b0000000000000000,
    0b0000001111000000,
    0b0000011111100000,
    0b0000111001110000,
    0b0000111001110000,
    0b0001111001111000,
    0b0001110000111000,
    0b0001100000011000,
    0b0011101001011100,
    0b0011111001111100,
    0b0011111001111100,
    0b0011111001111100,
    0b0001110000111000,
    0b0000000000000000,
    0b0000000000000000,
];

/// The A at 64x64, one bit per pixel.
const LARGE: [u64; 64] = [
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000ff0000000,
    0x0000007ffe000000,
    0x000001ffff800000,
    0x000007ffffe00000,
    0x00000ffffff00000,
    0x00001ffffff80000,
    0x00003ffffffc0000,
    0x00007ffffffe0000,
    0x00007ffffffe0000,
    0x0000ffffffff0000,
    0x0000fffe7fff0000,
    0x0001fffc3fff8000,
    0x0001fffc3fff8000,
    0x0001fffc3fff8000,
    0x0003fffc3fffc000,
    0x0003fffc3fffc000,
    0x0003fffc3fffc000,
    0x0003fffc3fffc000,
    0x0003fffc3fffc000,
    0x0007fffc3fffe000,
    0x0007fff81fffe000,
    0x0007fff00fffe000,
    0x0007ffe007ffe000,
    0x0007ffc003ffe000,
    0x000fff8001fff000,
    0x000ffe00007ff000,
    0x000ffc00003ff000,
    0x000ff81c381ff000,
    0x001ff87c3e1ff800,
    0x001ff9fc3f9ff800,
    0x001ffffc3ffff800,
    0x001ffffc3ffff800,
    0x001ffffc3ffff800,
    0x003ffffc3ffffc00,
    0x003ffffc3ffffc00,
    0x003ffffc3ffffc00,
    0x003ffffc3ffffc00,
    0x007ffffc3ffffe00,
    0x007ffffc3ffffe00,
    0x007ffff81ffffe00,
    0x003ffff81ffffc00,
    0x003ffff81ffffc00,
    0x001ffff00ffff800,
    0x001ffff00ffff800,
    0x0007ffc003ffe000,
    0x0003ff8001ffc000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
    0x0000000000000000,
];

/// The tile's colour at the top left and the bottom right.
const TILE: (Rgb, Rgb) = (Rgb(184, 164, 255), Rgb(138, 108, 255));

/// Draw the logo as large as fits in whole steps, in the middle, the
/// background included. The A is black, which a lit panel shows as dark.
pub fn draw_logo(canvas: &mut impl Canvas) {
    let (w, h) = canvas.size();
    let (width, height) = (w as i32, h as i32);
    canvas.fill(0, 0, width, height, Rgb::BLACK);
    let room = width.min(height);
    let side = if room >= 64 { 64 } else { 16 };
    let unit = (room / side).max(1);
    let (left, top) = ((width - side * unit) / 2, (height - side * unit) / 2);
    let radius = side * 3 / 16;
    for y in 0..side {
        for x in 0..side {
            let dark = match side {
                64 => LARGE[y as usize] >> (63 - x) & 1 == 1,
                _ => SMALL[y as usize] >> (15 - x) & 1 == 1,
            };
            // Distances to the centre of the nearest corner's circle, doubled.
            let corner = |v: i32| (2 * (radius - v) - 1).max(2 * (v - side + radius) + 1).max(0);
            let outside = corner(x).pow(2) + corner(y).pow(2) > (2 * radius).pow(2);
            if !dark && !outside {
                let shade = |a: u8, b: u8| (a as i32 + (b as i32 - a as i32) * (x + y) / (2 * side - 2)) as u8;
                let (a, b) = TILE;
                let color = Rgb(shade(a.0, b.0), shade(a.1, b.1), shade(a.2, b.2));
                canvas.fill(left + x * unit, top + y * unit, unit, unit, color);
            }
        }
    }
}

/// The logo as a picture for a screen of this size.
pub fn logo(width: u16, height: u16) -> Vec<TimedFrame> {
    let mut frame = Frame::new(width, height);
    draw_logo(&mut frame);
    vec![TimedFrame { frame, ms: 1000 }]
}
