//! Bit-field access in the ADS-L packing order.
//!
//! EASA ADS-L 4 SRD860 §B.3: multi-byte integers are little-endian and bit 0
//! is the least significant bit, so a field at bit offset `k` starts in byte
//! `k / 8` at weight `2^(k % 8)` and grows upward across byte boundaries.

/// Read an unsigned field of `width` bits (≤ 32) at bit offset `off`.
/// Bits past the end of `buf` read as zero.
pub fn get(buf: &[u8], off: usize, width: usize) -> u32 {
    debug_assert!(width <= 32);
    let mut v: u64 = 0;
    let first = off / 8;
    let shift = off % 8;
    let nbytes = (shift + width).div_ceil(8);
    for i in 0..nbytes {
        let b = buf.get(first + i).copied().unwrap_or(0) as u64;
        v |= b << (8 * i);
    }
    ((v >> shift) & ((1u64 << width) - 1)) as u32
}

/// Read a two's-complement signed field of `width` bits at bit offset `off`.
pub fn get_signed(buf: &[u8], off: usize, width: usize) -> i32 {
    let v = get(buf, off, width);
    let shift = 32 - width as u32;
    ((v << shift) as i32) >> shift
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_integer_example() {
        // §B.3 example 1: 0x14471A is sent as 1A 47 14.
        assert_eq!(get(&[0x1A, 0x47, 0x14], 0, 24), 0x14471A);
    }

    #[test]
    fn fields_straddle_bytes_lsb_first() {
        // A 14-bit field then a 10-bit field packed into three bytes.
        let buf = [0xAA, 0x52, 0x55];
        assert_eq!(get(&buf, 0, 14), 0x12AA);
        assert_eq!(get(&buf, 14, 10), 0x155);
    }

    #[test]
    fn signed_extends_from_the_field_width() {
        assert_eq!(get_signed(&[0xFF, 0xFF, 0xFF], 0, 24), -1);
        assert_eq!(get_signed(&[0x00, 0x00, 0x80], 0, 24), -(1 << 23));
        assert_eq!(get_signed(&[0x00, 0x02], 0, 10), -512);
    }

    #[test]
    fn reads_past_the_end_as_zero() {
        assert_eq!(get(&[0xFF], 4, 8), 0x0F);
    }
}
