//! A new firmware version on its way into the board, block by block. It is
//! the same over Wi-Fi and Bluetooth; `mini/API.md` describes it.

use crate::slots::SLOT_SIZE;
use crate::Hex;
use alloc::string::{String, ToString};
use sha2::{Digest, Sha256};

/// Bytes in every block but the last: one sector of flash.
pub const BLOCK: usize = 4096;
/// An update that gets no block for this long is over.
const PATIENCE_MS: u64 = 60_000;
/// Enough of the first block to tell what it is.
const HEADER: usize = 112;

pub struct Update {
    /// Only who began it knows it.
    pub id: String,
    pub size: u32,
    pub received: u32,
    sha256: [u8; 32],
    hash: Sha256,
    heard_ms: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Problem {
    /// Blocks come in order; this is the next one's offset.
    Gap(u32),
    Length,
    /// Not firmware for this board.
    Foreign,
    /// The flash did not take it.
    Flash,
    /// All of it is there, and it is not what was announced.
    Damaged,
}

impl Update {
    /// `None`: no firmware has that size.
    pub fn new(id: [u8; 8], size: u32, sha256: [u8; 32], now_ms: u64) -> Option<Self> {
        let fits = (HEADER as u32..=SLOT_SIZE).contains(&size);
        fits.then(|| Self { id: Hex(&id).to_string(), size, received: 0, sha256, hash: Sha256::new(), heard_ms: now_ms })
    }

    pub fn alive(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.heard_ms) < PATIENCE_MS
    }

    /// Take the block at `offset`. True: it was the last one and all is well.
    pub fn take(
        &mut self,
        offset: u32,
        block: &[u8],
        image: &str,
        now_ms: u64,
        write: impl FnOnce(u32, &[u8]) -> bool,
    ) -> Result<bool, Problem> {
        if offset > self.received || offset % BLOCK as u32 != 0 {
            return Err(Problem::Gap(self.received));
        }
        if offset == self.size || block.len() != BLOCK.min((self.size - offset) as usize) {
            return Err(Problem::Length);
        }
        self.heard_ms = now_ms;
        // Sent again because the answer got lost.
        if offset < self.received {
            return Ok(false);
        }
        if offset == 0 && image_name(block) != Some(image) {
            return Err(Problem::Foreign);
        }
        if !write(offset, block) {
            return Err(Problem::Flash);
        }
        self.hash.update(block);
        self.received += block.len() as u32;
        if self.received < self.size {
            return Ok(false);
        }
        if self.hash.finalize_reset()[..] == self.sha256 { Ok(true) } else { Err(Problem::Damaged) }
    }
}

/// Which of the images in `mini/images.json` this is the beginning of. The
/// build puts the name where ESP-IDF has the project's.
fn image_name(start: &[u8]) -> Option<&str> {
    if start.first() != Some(&0xE9) || start.get(32..36)? != [0x32, 0x54, 0xCD, 0xAB] {
        return None;
    }
    let name = start.get(80..HEADER)?;
    core::str::from_utf8(name.split(|b| *b == 0).next()?).ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Something that passes for firmware.
    pub(crate) fn firmware(image: &str, size: usize) -> Vec<u8> {
        let mut out: Vec<u8> = (0..size).map(|i: usize| (i * 7 / 5) as u8).collect();
        out[0] = 0xE9;
        out[32..36].copy_from_slice(&[0x32, 0x54, 0xCD, 0xAB]);
        out[80..112].fill(0);
        out[80..][..image.len()].copy_from_slice(image.as_bytes());
        out
    }

    fn begin(data: &[u8]) -> Update {
        Update::new([7; 8], data.len() as u32, Sha256::digest(data).into(), 0).unwrap()
    }

    #[test]
    fn blocks_make_the_firmware() {
        let data = firmware("roof", 2 * BLOCK + 100);
        let (mut update, mut flash) = (begin(&data), Vec::<u8>::new());
        for (i, block) in data.chunks(BLOCK).enumerate() {
            let at = (i * BLOCK) as u32;
            let mut write = |o: u32, b: &[u8]| { assert_eq!(o as usize, flash.len()); flash.extend(b); true };
            assert_eq!(update.take(at, block, "roof", 0, &mut write), Ok(i == 2));
            // Again: fine, and not written twice.
            if i < 2 {
                assert_eq!(update.take(at, block, "roof", 0, |_, _| panic!("written twice")), Ok(false));
            }
        }
        assert_eq!(flash, data);
    }

    #[test]
    fn refuses_what_does_not_fit() {
        let data = firmware("roof", 2 * BLOCK);
        let first = &data[..BLOCK];
        let no = |_: u32, _: &[u8]| -> bool { panic!("written") };
        assert_eq!(begin(&data).take(4096, first, "roof", 0, no), Err(Problem::Gap(0)));
        assert_eq!(begin(&data).take(0, &data[..100], "roof", 0, no), Err(Problem::Length));
        assert_eq!(begin(&data).take(0, first, "cellar", 0, no), Err(Problem::Foreign));
        assert_eq!(begin(&data).take(0, &[0xE9; BLOCK], "roof", 0, no), Err(Problem::Foreign));
        assert_eq!(begin(&data).take(0, first, "roof", 0, |_, _| false), Err(Problem::Flash));
        let mut update = begin(&data);
        assert_eq!(update.take(0, first, "roof", 0, |_, _| true), Ok(false));
        assert_eq!(update.take(4096, first, "roof", 0, |_, _| true), Err(Problem::Damaged));
        assert!(Update::new([0; 8], 0, [0; 32], 0).is_none() && Update::new([0; 8], SLOT_SIZE + 1, [0; 32], 0).is_none());
        let update = begin(&data);
        assert!(update.alive(59_999) && !update.alive(60_000));
    }
}
