//! DFM frame layer: deinterleaving, extended Hamming [8,4] FEC and the
//! CFG / DAT block fields.
//!
//! A frame is 280 bits (after Manchester decoding): a 16-bit header
//! (`0x45CF`), then a configuration block of 7 codewords and two data blocks
//! of 13 codewords each. Each block is interleaved column-wise (L rows of 8
//! bits) and every 8-bit codeword is a systematic extended Hamming [8,4]
//! code: the first 4 bits are data, big-endian.

/// Frame length in bits after Manchester decoding.
pub const FRAME_BITS: usize = 280;
/// Header bits (`0x45CF`, big-endian).
pub const HEADER: [u8; 16] = [0, 1, 0, 0, 0, 1, 0, 1, 1, 1, 0, 0, 1, 1, 1, 1];

const CONF: usize = 16;
const DAT1: usize = 16 + 56;
const DAT2: usize = 16 + 160;

/// Parity-check matrix rows of the extended Hamming [8,4] code.
const H: [[u8; 8]; 4] = [
    [0, 1, 1, 1, 1, 0, 0, 0],
    [1, 0, 1, 1, 0, 1, 0, 0],
    [1, 1, 0, 1, 0, 0, 1, 0],
    [1, 1, 1, 0, 0, 0, 0, 1],
];

/// Result of decoding one block of Hamming codewords.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// Data bits (4 per codeword), big-endian.
    pub bits: Vec<u8>,
    /// Codewords that needed a one-bit correction.
    pub corrected: u32,
    /// Codewords with an uncorrectable (two-bit) error.
    pub failed: u32,
}

impl Block {
    /// `len` bits starting at `pos`, big-endian.
    pub fn val(&self, pos: usize, len: usize) -> u32 {
        self.bits[pos..pos + len]
            .iter()
            .fold(0u32, |v, &b| (v << 1) | b as u32)
    }

    /// The data as hex nibbles, e.g. `"AC00070"`.
    pub fn hex(&self) -> String {
        self.bits
            .chunks(4)
            .map(|c| {
                let n = c.iter().fold(0u8, |v, &b| (v << 1) | b);
                char::from_digit(n as u32, 16)
                    .unwrap_or('?')
                    .to_ascii_uppercase()
            })
            .collect()
    }

    pub fn ok(&self) -> bool {
        self.failed == 0
    }
}

/// Undo the column interleaving of one block of `rows` codewords.
fn deinterleave(bits: &[u8], rows: usize) -> Vec<u8> {
    let mut out = vec![0u8; rows * 8];
    for j in 0..8 {
        for i in 0..rows {
            out[8 * i + j] = bits[rows * j + i];
        }
    }
    out
}

/// Correct one codeword in place. Returns 0 (clean), 1 (one bit fixed) or
/// -1 (uncorrectable).
fn correct(code: &mut [u8]) -> i32 {
    let mut syn = 0u8;
    for row in H {
        let s = row
            .iter()
            .zip(code.iter())
            .fold(0u8, |a, (&h, &c)| a ^ (h & c));
        syn = (syn << 1) | s;
    }
    if syn == 0 {
        return 0;
    }
    // A one-bit error at position j gives column j of H as the syndrome.
    for j in 0..8 {
        let col = (H[0][j] << 3) | (H[1][j] << 2) | (H[2][j] << 1) | H[3][j];
        if col == syn {
            code[j] ^= 1;
            return 1;
        }
    }
    -1
}

fn decode_block(bits: &[u8], rows: usize) -> Block {
    let mut code = deinterleave(bits, rows);
    let mut out = Vec::with_capacity(rows * 4);
    let (mut corrected, mut failed) = (0, 0);
    for cw in code.chunks_mut(8) {
        match correct(cw) {
            0 => {}
            1 => corrected += 1,
            _ => failed += 1,
        }
        out.extend_from_slice(&cw[..4]);
    }
    Block {
        bits: out,
        corrected,
        failed,
    }
}

/// One frame's three blocks.
#[derive(Debug, Clone)]
pub struct RawFrame {
    pub conf: Block,
    pub dat1: Block,
    pub dat2: Block,
}

/// Decode the three blocks of a 280-bit frame (header included).
pub fn decode_bits(bits: &[u8]) -> Option<RawFrame> {
    if bits.len() < FRAME_BITS {
        return None;
    }
    Some(RawFrame {
        conf: decode_block(&bits[CONF..CONF + 56], 7),
        dat1: decode_block(&bits[DAT1..DAT1 + 104], 13),
        dat2: decode_block(&bits[DAT2..DAT2 + 104], 13),
    })
}

/// Interleave + Hamming-encode data nibbles into a block (test helper and
/// signal generator for the synthetic tests).
pub fn encode_block(nibbles: &[u8]) -> Vec<u8> {
    let rows = nibbles.len();
    let mut code = Vec::with_capacity(rows * 8);
    for &n in nibbles {
        let d: Vec<u8> = (0..4).map(|k| (n >> (3 - k)) & 1).collect();
        // Parity bits p_i satisfy row i of H: data part xor p_i = 0.
        let mut cw = d.clone();
        for row in H {
            let p = (0..4).fold(0u8, |a, k| a ^ (row[k] & d[k]));
            cw.push(p);
        }
        code.extend_from_slice(&cw);
    }
    let mut out = vec![0u8; rows * 8];
    for j in 0..8 {
        for i in 0..rows {
            out[rows * j + i] = code[8 * i + j];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_single_bit_error_is_corrected() {
        let bits = encode_block(&[0xA, 0xC, 0x0, 0x0, 0x0, 0x7, 0x0]);
        assert_eq!(decode_block(&bits, 7).hex(), "AC00070");
        for k in 0..bits.len() {
            let mut b = bits.clone();
            b[k] ^= 1;
            let blk = decode_block(&b, 7);
            assert_eq!(blk.hex(), "AC00070");
            assert_eq!((blk.corrected, blk.failed), (1, 0));
        }
    }

    #[test]
    fn two_bit_errors_in_one_codeword_are_detected() {
        let bits = encode_block(&[0x1, 0x2, 0x3, 0x4, 0x5, 0x6, 0x7]);
        let mut b = bits.clone();
        // Rows 0 of columns 0 and 1 belong to codeword 0.
        b[0] ^= 1;
        b[7] ^= 1;
        assert_eq!(decode_block(&b, 7).failed, 1);
    }
}
