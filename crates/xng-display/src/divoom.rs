//! The Divoom serial protocol, as the Timebox-Evo speaks it over Bluetooth
//! Classic.
//!
//! Every message is `01 <length> <payload> <checksum> 02`: the length counts
//! the payload and the checksum, the checksum is the sum of the length and
//! payload bytes, and both are 16 bit, low byte first. Nothing is escaped
//! (older Divoom models escape 01, 02 and 03).
//!
//! A picture is `aa <length> <time, ms> <00> <colours> <palette> <pixels>`,
//! the palette in order of appearance and each pixel the fewest bits that
//! can index it, packed from the low bit up.
//!
//! Worked out from the protocol notes and code of node-divoom-timebox-evo
//! (MIT, Jérôme Wiedemann); the tests compare against what it produces.

use crate::{Canvas, Error, Frame, Rgb, TimedFrame};
use alloc::vec::Vec;

/// Width and height of the picture format.
const SIDE: u16 = 16;
/// Animation bytes per message.
const CHUNK: usize = 200;

/// Wrap a payload in a message.
pub fn message(payload: &[u8]) -> Vec<u8> {
    let length = (payload.len() + 2) as u16;
    let mut out = Vec::with_capacity(payload.len() + 6);
    out.push(0x01);
    out.extend_from_slice(&length.to_le_bytes());
    out.extend_from_slice(payload);
    let sum = out[1..].iter().fold(0u16, |sum, b| sum.wrapping_add(*b as u16));
    out.extend_from_slice(&sum.to_le_bytes());
    out.push(0x02);
    out
}

/// One picture. `ms` is how long it stays in an animation.
fn picture(frame: &Frame, ms: u16) -> Result<Vec<u8>, Error> {
    if frame.size() != (SIDE, SIDE) {
        return Err(Error::Size);
    }
    let mut palette: Vec<Rgb> = Vec::new();
    let indices: Vec<usize> = frame
        .pixels()
        .iter()
        .map(|p| {
            palette.iter().position(|c| c == p).unwrap_or_else(|| {
                palette.push(*p);
                palette.len() - 1
            })
        })
        .collect();
    let bits = palette.len().next_power_of_two().trailing_zeros().max(1);

    let mut out = Vec::with_capacity(7 + palette.len() * 3 + 32 * bits as usize);
    out.extend_from_slice(&[0xaa, 0, 0]);
    out.extend_from_slice(&ms.to_le_bytes());
    out.push(0);
    // 256 colours are written as 0.
    out.push(palette.len() as u8);
    for c in &palette {
        out.extend_from_slice(&[c.0, c.1, c.2]);
    }
    let (mut byte, mut used) = (0u32, 0);
    for i in indices {
        byte |= (i as u32) << used;
        used += bits;
        while used >= 8 {
            out.push(byte as u8);
            byte >>= 8;
            used -= 8;
        }
    }
    let length = out.len() as u16;
    out[1..3].copy_from_slice(&length.to_le_bytes());
    Ok(out)
}

/// Put up one picture, or play several in a loop.
pub fn show(frames: &[TimedFrame]) -> Result<Vec<Vec<u8>>, Error> {
    match frames {
        [] => Err(Error::Empty),
        [one] => {
            let mut payload = [0x44, 0x00, 0x0a, 0x0a, 0x04].to_vec();
            payload.extend(picture(&one.frame, 0)?);
            Ok([message(&payload)].into())
        }
        many => {
            let mut all = Vec::new();
            for f in many {
                all.extend(picture(&f.frame, f.ms)?);
            }
            // Messages are numbered with one byte.
            if all.len() > CHUNK * 256 {
                return Err(Error::TooLong);
            }
            let total = (all.len() as u16).to_le_bytes();
            Ok(all
                .chunks(CHUNK)
                .enumerate()
                .map(|(i, chunk)| {
                    let mut payload = [0x49, total[0], total[1], i as u8].to_vec();
                    payload.extend_from_slice(chunk);
                    message(&payload)
                })
                .collect())
        }
    }
}

/// Set the brightness, 0 to 100.
pub fn brightness(percent: u8) -> Vec<u8> {
    message(&[0x74, percent.min(100)])
}

/// Go back to the clock: full screen, white, the time only.
pub fn clock() -> Vec<u8> {
    message(&[0x45, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff])
}
