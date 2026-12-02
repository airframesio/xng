//! Soft-decision helpers shared by the sonde decoders.

/// Maximum-likelihood decoding of one short block codeword: the codeword
/// in `book` (bit j = j-th bit sent) that best matches `soft` (one value
/// per bit, positive = 1, magnitude = confidence). Returns its index and
/// the codeword.
pub fn nearest(soft: &[f32; 8], book: &[u8]) -> (usize, u8) {
    let mut best = (f32::MIN, 0usize);
    for (i, &c) in book.iter().enumerate() {
        let m: f32 = soft
            .iter()
            .enumerate()
            .map(|(j, &v)| if (c >> j) & 1 == 1 { v } else { -v })
            .sum();
        if m > best.0 {
            best = (m, i);
        }
    }
    (best.1, book[best.1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_uses_the_confidence_of_each_bit() {
        let book = [0b0000_0000u8, 0b1111_0000, 0b0000_1111, 0b1111_1111];
        // Hard decisions 0b0000_0011 are as close to 0x00 as to 0x0F;
        // the weak bits 0 and 1 settle it.
        let soft = [0.1, 0.1, -0.9, -0.9, -0.8, -0.9, -0.9, -0.9];
        assert_eq!(nearest(&soft, &book), (0, 0));
        let soft = [0.9, 0.9, 0.2, 0.2, -0.8, -0.9, -0.9, -0.9];
        assert_eq!(nearest(&soft, &book), (2, 0b0000_1111));
    }
}
