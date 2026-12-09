//! ATCS radio frame sync (the on-air layer of AAR S-5800, formerly Spec 200).
//!
//! Real ATCS bursts are not flag-delimited HDLC on air. Every burst in the
//! public recordings (Signal Identification Wiki, see `docs/notes/ATCS.md`)
//! is NRZ tone levels: an alternating bit sync, a 24-bit frame sync, then
//! the coded radio frame. Inbound bursts carry 768 bits after the sync and
//! end in a fixed tail. The radio frame is Reed-Solomon (16,12) coded
//! (5-bit symbols; NTIA report 94-312, IEEE "Design of Reed-Solomon (16,12)
//! codec for North American ATCS") and the base station inserts busy bits
//! into its coded stream. The field polynomial, symbol order, interleaving
//! and busy-bit spacing are in AAR's S-5800 appendices, which are not
//! public, so this module stops at the synchronized raw frame: it finds
//! bursts and hands back their bits.
//!
//! The frame sync below is written as tone levels in the polarity of the
//! recordings' discriminator (positive deviation = `1`); the detector
//! accepts either polarity because an IQ capture's spectral orientation
//! decides which tone reads as `1`.

/// 24-bit frame sync, tone levels, first bit sent first.
pub const FRAME_SYNC: u32 = 0b1111_1100_0111_1011_0110_1010;
/// Frame sync length in bits.
pub const FRAME_SYNC_BITS: u32 = 24;
/// Radio frame bits captured after the frame sync (inbound burst length).
pub const FRAME_BITS: usize = 768;
/// Frame sync bit errors tolerated.
pub const MAX_SYNC_ERRORS: u32 = 2;
/// Alternating bit-sync bits required right before the frame sync.
pub const BIT_SYNC_MIN: u32 = 16;

/// One synchronized ATCS radio frame (coded, not yet decoded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioFrame {
    /// Tone levels after the sync (one bit per element), polarity corrected
    /// so the sync reads as [`FRAME_SYNC`].
    pub bits: Vec<u8>,
    /// Bit errors in the frame sync.
    pub sync_errors: u32,
    /// True when the stream had the opposite tone polarity.
    pub inverted: bool,
}

impl RadioFrame {
    /// The frame bits packed MSB first (first bit sent = bit 7 of byte 0).
    pub fn bytes(&self) -> Vec<u8> {
        self.bits
            .chunks(8)
            .map(|c| {
                c.iter()
                    .enumerate()
                    .fold(0u8, |a, (i, &b)| a | ((b & 1) << (7 - i)))
            })
            .collect()
    }
}

/// Streaming frame-sync hunter over tone levels.
pub struct FrameSync {
    shift: u64,
    seen: u32,
    capture: Option<(Vec<u8>, u32, bool)>,
}

impl FrameSync {
    pub fn new() -> Self {
        Self {
            shift: 0,
            seen: 0,
            capture: None,
        }
    }

    /// Feed one tone level; returns a frame when one completes.
    pub fn push(&mut self, level: u8) -> Option<RadioFrame> {
        let level = level & 1;
        if let Some((bits, _, inv)) = &mut self.capture {
            bits.push(level ^ (*inv as u8));
            if bits.len() == FRAME_BITS {
                let (bits, sync_errors, inverted) = self.capture.take().unwrap();
                self.shift = 0;
                self.seen = 0;
                return Some(RadioFrame {
                    bits,
                    sync_errors,
                    inverted,
                });
            }
            return None;
        }
        self.shift = (self.shift << 1) | level as u64;
        self.seen = self.seen.saturating_add(1);
        let need = FRAME_SYNC_BITS + BIT_SYNC_MIN;
        if self.seen < need {
            return None;
        }
        let mask = (1u32 << FRAME_SYNC_BITS) - 1;
        let word = (self.shift as u32) & mask;
        for inverted in [false, true] {
            let w = if inverted { !word & mask } else { word };
            let errs = (w ^ FRAME_SYNC).count_ones();
            if errs > MAX_SYNC_ERRORS {
                continue;
            }
            // Bit sync: the BIT_SYNC_MIN bits before the frame sync
            // alternate (one bit error allowed) and end opposite to the sync's
            // first bit (...1010 then 1111 1100...).
            let pre = ((self.shift >> FRAME_SYNC_BITS) as u32) & ((1u32 << BIT_SYNC_MIN) - 1);
            let pre = if inverted {
                !pre & ((1u32 << BIT_SYNC_MIN) - 1)
            } else {
                pre
            };
            let alt = 0b1010_1010_1010_1010u32 & ((1u32 << BIT_SYNC_MIN) - 1);
            if (pre ^ alt).count_ones() <= 1 {
                self.capture = Some((Vec::with_capacity(FRAME_BITS), errs, inverted));
                return None;
            }
        }
        None
    }
}

impl Default for FrameSync {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn burst(inverted: bool, sync_flip: &[usize]) -> Vec<u8> {
        let mut v: Vec<u8> = (0..40).map(|i| ((i & 1) ^ 1) as u8).collect();
        for i in 0..24 {
            let mut b = ((FRAME_SYNC >> (23 - i)) & 1) as u8;
            if sync_flip.contains(&i) {
                b ^= 1;
            }
            v.push(b);
        }
        v.extend((0..FRAME_BITS).map(|i| ((i * 7 + i / 3) % 2) as u8));
        if inverted {
            v.iter_mut().for_each(|b| *b ^= 1);
        }
        v
    }

    #[test]
    fn finds_frame_in_both_polarities_with_sync_errors() {
        for inverted in [false, true] {
            let mut fs = FrameSync::new();
            let frames: Vec<_> = burst(inverted, &[3, 17])
                .into_iter()
                .filter_map(|b| fs.push(b))
                .collect();
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0].sync_errors, 2);
            assert_eq!(frames[0].inverted, inverted);
            assert_eq!(frames[0].bits.len(), FRAME_BITS);
            assert_eq!(frames[0].bits[1], 1);
        }
    }

    #[test]
    fn rejects_three_sync_errors_and_missing_bit_sync() {
        let mut fs = FrameSync::new();
        assert!(burst(false, &[1, 2, 3])
            .into_iter()
            .all(|b| fs.push(b).is_none()));
        let mut fs = FrameSync::new();
        let mut v = burst(false, &[]);
        v[30] ^= 1;
        v[34] ^= 1;
        assert!(v.into_iter().all(|b| fs.push(b).is_none()));
    }
}
