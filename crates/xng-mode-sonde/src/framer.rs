//! RS41 bit-stream framer: sync-word correlation + LSB-first byte packing.
//!
//! The demod ([`crate::demod`]) yields a continuous stream of hard NRZ bits.
//! On air the RS41 frame opens with the fixed 8-byte sync header
//! `10 B6 CA 11 22 96 12 F8` (whitened; it de-whitens to the `86 35 F4 40
//! 93 DF 1A 60` constant). Bytes are transmitted **LSB-first**.
//!
//! This framer slides a 64-bit correlator over the bit stream looking for
//! that sync pattern. GFSK has no inherent tone polarity, so it matches both
//! the sync pattern and its bit-wise inverse; on an inverted match every
//! subsequent recovered bit is flipped. Once the sync is found, the next
//! `CAPTURE_LEN` bytes (header included) are packed LSB-first and handed
//! back across however many `process` calls it takes to arrive.
//!
//! The recovered bytes are the **on-air whitened** frame; the caller
//! de-whitens + RS-corrects + parses via [`crate::decode_on_air`].

use crate::frame::{
    FRAME_TYPE_EXTENDED, FRAME_TYPE_STANDARD, MAX_FRAME_LEN, POS_FRAME_TYPE, STD_FRAME_LEN,
};

/// On-air whitened sync header (rs1729/RS rs41.txt).
pub const SYNC_BYTES: [u8; 8] = [0x10, 0xB6, 0xCA, 0x11, 0x22, 0x96, 0x12, 0xF8];

/// Bytes to capture per standard frame (header included).
///
/// Byte 0x038 (the frame type, after the Reed-Solomon parity) says whether
/// the frame is standard (0x0F, 320 bytes) or extended (0xF0, 518 bytes,
/// carrying XDATA or GPS raw blocks). The framer reads it once 57 bytes
/// are in and keeps capturing to 518 bytes only for extended frames, so a
/// standard frame is handed on as soon as its 320 bytes arrive.
pub const CAPTURE_LEN: usize = STD_FRAME_LEN;
/// Bytes to capture per extended frame.
pub const EXTENDED_CAPTURE_LEN: usize = MAX_FRAME_LEN;

/// Allowed Hamming-distance slack on the 64-bit sync correlation.
const SYNC_TOL: u32 = 6;

/// Build the 64-bit sync pattern as transmitted (each byte LSB-first), packed
/// so the first transmitted bit is the most significant bit of the u64.
fn sync_u64() -> u64 {
    let mut acc = 0u64;
    for &byte in &SYNC_BYTES {
        for i in 0..8 {
            let bit = (byte >> i) & 1; // LSB first
            acc = (acc << 1) | (bit as u64);
        }
    }
    acc
}

/// An in-progress frame capture, started at a sync match.
struct Pending {
    inverted: bool,
    bits: Vec<u8>,
    /// Frame length in bits, settled once the frame type byte is in.
    target_bits: usize,
}

/// Whether a captured frame is extended, from its on-air (whitened) frame
/// type byte. A damaged byte counts as the nearer of the two values.
fn is_extended(on_air_type: u8) -> bool {
    let mut b = [on_air_type];
    crate::whitening::xor_mask(&mut b, POS_FRAME_TYPE);
    (b[0] ^ FRAME_TYPE_EXTENDED).count_ones() < (b[0] ^ FRAME_TYPE_STANDARD).count_ones()
}

/// Streaming sync hunter + byte assembler.
pub struct Framer {
    /// 64-bit shift register of recent bits (LSB = most recent).
    window: u64,
    /// Filled-bit count, so we don't match on a half-full window and so we
    /// suppress immediate re-triggering right after a match.
    filled: usize,
    /// Sync pattern (first bit = MSB) and its polarity inverse.
    sync_mask: u64,
    sync_inv: u64,
    /// Captures awaiting enough trailing bits to complete a frame.
    pending: Vec<Pending>,
}

impl Framer {
    pub fn new() -> Self {
        let sync_mask = sync_u64();
        Framer {
            window: 0,
            filled: 0,
            sync_mask,
            sync_inv: !sync_mask,
            pending: Vec::new(),
        }
    }

    /// Feed demodulated bits; append each completed on-air whitened byte
    /// frame to `frames`.
    pub fn process(&mut self, bits: &[u8], frames: &mut Vec<Vec<u8>>) {
        for &bit in bits {
            let bit = bit & 1;

            // Extend any in-flight captures with this bit (polarity-adjusted),
            // completing those that have reached a full frame.
            let type_bits = (POS_FRAME_TYPE + 1) * 8;
            let mut i = 0;
            while i < self.pending.len() {
                let b = if self.pending[i].inverted {
                    bit ^ 1
                } else {
                    bit
                };
                let p = &mut self.pending[i];
                p.bits.push(b);
                if p.bits.len() == type_bits {
                    let t = pack_lsb(&p.bits[POS_FRAME_TYPE * 8..type_bits])[0];
                    if is_extended(t) {
                        p.target_bits = EXTENDED_CAPTURE_LEN * 8;
                    }
                }
                if p.bits.len() >= p.target_bits {
                    let done = self.pending.swap_remove(i);
                    frames.push(pack_lsb(&done.bits));
                } else {
                    i += 1;
                }
            }

            // Slide the sync correlator.
            self.window = (self.window << 1) | (bit as u64);
            if self.filled < 64 {
                self.filled += 1;
                continue;
            }

            let d_norm = (self.window ^ self.sync_mask).count_ones();
            let d_inv = (self.window ^ self.sync_inv).count_ones();
            let matched = if d_norm <= SYNC_TOL {
                Some(false)
            } else if d_inv <= SYNC_TOL {
                Some(true)
            } else {
                None
            };

            if let Some(inverted) = matched {
                // The 64-bit window holds the sync header bits. Seed a new
                // capture with the canonical sync bytes (header is fixed and
                // RS-protected); body bits stream in on subsequent iterations.
                let mut p = Pending {
                    inverted,
                    bits: Vec::with_capacity(EXTENDED_CAPTURE_LEN * 8),
                    target_bits: CAPTURE_LEN * 8,
                };
                for &byte in &SYNC_BYTES {
                    for i in 0..8 {
                        p.bits.push((byte >> i) & 1);
                    }
                }
                self.pending.push(p);
                // Suppress overlapping re-triggers on the same header.
                self.filled = 0;
            }
        }
    }
}

/// Pack a bit slice (LSB-first per octet) into bytes.
fn pack_lsb(bits: &[u8]) -> Vec<u8> {
    bits.chunks_exact(8)
        .map(|c| {
            c.iter()
                .enumerate()
                .fold(0u8, |b, (i, &v)| b | ((v & 1) << i))
        })
        .collect()
}

impl Default for Framer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_pattern_roundtrips_to_bytes() {
        // The packed sync pattern, sliced back into LSB-first bytes, must be
        // the on-air SYNC_BYTES.
        let mut bits = Vec::new();
        for &byte in &SYNC_BYTES {
            for i in 0..8 {
                bits.push((byte >> i) & 1);
            }
        }
        assert_eq!(pack_lsb(&bits), SYNC_BYTES);
    }

    #[test]
    fn frame_type_byte_sets_capture_length() {
        let mut std_b = [FRAME_TYPE_STANDARD];
        crate::whitening::xor_mask(&mut std_b, POS_FRAME_TYPE);
        let mut ext_b = [FRAME_TYPE_EXTENDED];
        crate::whitening::xor_mask(&mut ext_b, POS_FRAME_TYPE);
        assert!(!is_extended(std_b[0]));
        assert!(is_extended(ext_b[0]));
        // Two flipped bits still read as extended.
        assert!(is_extended(ext_b[0] ^ 0x81));
    }
}
