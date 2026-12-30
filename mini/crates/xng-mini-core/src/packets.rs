//! From the bits an SX1262 took to what goes on a line.

use crate::modes::{ads_l_packet, Task, POCSAG};
use alloc::vec::Vec;
use xng_mini_sx1262::Config;

/// Bytes of a POCSAG batch without its sync codeword, and its bits with it.
const BATCH: usize = 64;
const BATCH_BITS: u64 = 544;
/// A message seldom fills more; the next line goes on from there.
const MOST_BATCHES: usize = 8;

#[derive(Debug, PartialEq, Eq)]
pub enum Taken {
    Packet(Vec<u8>),
    /// More may belong to it: ask [`Unpacker::waiting`].
    Kept,
    /// Noise that passed for a sync word.
    Noise,
}

/// Remembers the batches of a POCSAG transmission until it ends: a message can
/// run through several.
#[derive(Debug, Default)]
pub struct Unpacker {
    batches: Vec<u8>,
    last_ms: u64,
}

impl Unpacker {
    pub fn push(&mut self, task: &Task, received: &[u8], now_ms: u64) -> Taken {
        let packet = match task.mode.id {
            "ads-l" => ads_l_packet(received),
            "ais" => ais_frame(received),
            POCSAG => {
                self.batches.extend(received.iter().map(|b| !b));
                self.last_ms = now_ms;
                return Taken::Kept;
            }
            _ => Some(received.into()),
        };
        packet.map_or(Taken::Noise, Taken::Packet)
    }

    /// The batches kept, once no other can follow.
    pub fn waiting(&mut self, config: &Config, now_ms: u64) -> Option<Vec<u8>> {
        let Config::Fsk(c) = config else { return None };
        let late = now_ms.saturating_sub(self.last_ms) > BATCH_BITS * 1500 / c.bit_rate.max(1) as u64;
        let done = !self.batches.is_empty() && (late || self.batches.len() >= MOST_BATCHES * BATCH);
        done.then(|| core::mem::take(&mut self.batches))
    }
}

/// The AIS frame with its checksum, in the bytes the radio took after the
/// training bits.
fn ais_frame(raw: &[u8]) -> Option<Vec<u8>> {
    // NRZI: a bit that differs from the one before is a zero. The sync word
    // ended with a one.
    let mut before = 1;
    let bits = raw.iter().flat_map(|b| (0..8).rev().map(move |i| b >> i & 1)).map(|b| (core::mem::replace(&mut before, b) == b) as u8);
    let (mut frame, mut n, mut ones, mut open) = (Vec::new(), 0usize, 0u32, false);
    for bit in bits {
        let before = ones;
        ones = if bit == 1 { ones + 1 } else { 0 };
        match (bit, before) {
            // Not possible in a frame.
            (1, 6..) => open = false,
            // Put in to tell five ones from a flag.
            (0, 5) => continue,
            // A flag, whose first seven bits were taken for data.
            (0, 6) => {
                let len = n.saturating_sub(7);
                frame.truncate(len / 8);
                if open && len % 8 == 0 && len > 16 && crc_x25(&frame) == GOOD {
                    return Some(frame);
                }
                frame.clear();
                (n, open) = (0, true);
                continue;
            }
            _ => {}
        }
        if n % 8 == 0 {
            frame.push(0);
        }
        frame[n / 8] |= bit << (n % 8);
        n += 1;
    }
    None
}

/// CRC-16/X-25 before its final inversion, over data and checksum.
const GOOD: u16 = 0xF0B8;

fn crc_x25(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0xFFFF, |crc, b| (0..8).fold(crc ^ *b as u16, |c, _| c >> 1 ^ (c & 1) * 0x8408))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::modes::mode;
    use crate::rid::tests::unhex;

    /// A position report with its checksum (from xng's encoder), long runs of
    /// ones included.
    pub const AIS: &str = "04577fe283e03ff5cff6f015a16ace10fff80000007c7a";

    /// What the radio takes: NRZI from the end of the sync word on.
    pub fn ais_on_air(frame: &[u8]) -> Vec<u8> {
        let mut bits = alloc::vec![0, 1, 0, 1, 0, 1, 1, 1, 1, 1, 1, 0];
        let mut ones = 0;
        for bit in frame.iter().flat_map(|b| (0..8).map(move |i| b >> i & 1)) {
            bits.push(bit);
            ones = if bit == 1 { ones + 1 } else { 0 };
            if ones == 5 {
                bits.push(0);
                ones = 0;
            }
        }
        bits.extend([0, 1, 1, 1, 1, 1, 1, 0]);
        bits.resize(512, 0);
        let mut level = 1;
        let levels: Vec<u8> = bits.iter().map(|b| { level ^= (*b == 0) as u8; level }).collect();
        levels.chunks(8).map(|c| c.iter().fold(0, |a, b| a << 1 | b)).collect()
    }

    #[test]
    fn finds_an_ais_frame() {
        let task = mode("ais").unwrap().task();
        let mut u = Unpacker::default();
        let mut raw = ais_on_air(&unhex(AIS));
        assert_eq!(raw.len(), 64);
        assert_eq!(u.push(&task, &raw, 0), Taken::Packet(unhex(AIS)));
        raw[20] ^= 4;
        assert_eq!(u.push(&task, &raw, 0), Taken::Noise);
        assert_eq!(u.push(&task, &[0xFF; 64], 0), Taken::Noise);
        assert_eq!(u.push(&task, &[], 0), Taken::Noise);
    }

    #[test]
    fn keeps_pager_batches_together() {
        let task = mode(POCSAG).unwrap().task();
        let config = task.config().unwrap();
        let mut u = Unpacker::default();
        assert_eq!(u.waiting(&config, 9000), None);
        // 453 ms each at 1200 bit/s.
        assert_eq!(u.push(&task, &[0x0F; 64], 10_000), Taken::Kept);
        assert_eq!(u.waiting(&config, 10_600), None);
        assert_eq!(u.push(&task, &[0xFF; 64], 10_453), Taken::Kept);
        assert_eq!(u.waiting(&config, 11_000), None);
        assert_eq!(u.waiting(&config, 11_200), Some([[0xF0; 64], [0; 64]].concat()));
        assert_eq!(u.waiting(&config, 19_000), None);
        (0..8).for_each(|_| drop(u.push(&task, &[1; 64], 20_000)));
        assert_eq!(u.waiting(&config, 20_000).unwrap().len(), 512);
    }
}
