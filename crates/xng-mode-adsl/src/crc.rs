//! 24-bit CRC over the ADS-L packet (network header byte + scrambled ADS-L
//! data + 3 CRC bytes), plus the outer CRC-8 of the O-band LDR framing.
//!
//! Ported from the OGN `ADSL_Packet::PolyPass`/`checkPI`/`calcPI` that
//! SoftRF references for `ADSL_CRC_TYPE = RF_CHECKSUM_TYPE_CRC_MODES`. The
//! polynomial register is 32-bit, fed MSB-first, with the 24-bit residue
//! taken from the top three bytes (`crc >> 8`). See PROVENANCE.md.

const POLY: u32 = 0xFFFA_0480;

/// Pass a single byte through the polynomial register.
#[inline]
fn poly_pass(mut crc: u32, byte: u8) -> u32 {
    crc |= byte as u32;
    for _ in 0..8 {
        if crc & 0x8000_0000 != 0 {
            crc ^= POLY;
        }
        crc <<= 1;
    }
    crc
}

/// Run the register over `bytes` (data plus the trailing 3 CRC bytes) and
/// return the 24-bit residue. Zero indicates an intact packet.
pub fn check(bytes: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in bytes {
        crc = poly_pass(crc, b);
    }
    crc >> 8
}

/// Compute the 24-bit CRC of `bytes` (the data *without* the CRC field),
/// as written into the three trailing CRC bytes.
pub fn calc(bytes: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in bytes {
        crc = poly_pass(crc, b);
    }
    crc = poly_pass(crc, 0);
    crc = poly_pass(crc, 0);
    crc = poly_pass(crc, 0);
    crc >> 8
}

/// CRC-8 appended to O-band LDR packets (§C.3): polynomial `0x07`, initial
/// value `0x71`, MSB-first, no reflection, over the 24 packet bytes. It is a
/// legacy outer checksum kept for PilotAware compatibility; the CRC-24 inside
/// the packet still applies.
pub fn crc8_ldr(bytes: &[u8]) -> u8 {
    let mut crc: u8 = 0x71;
    for &b in bytes {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// CRC-24 residue produced by a single flipped bit at `bit` (MSB-first index)
/// in an otherwise all-zero packet of `len` bytes. The CRC is linear with a
/// zero initial value, so the residue of any error pattern is the XOR of
/// these per-bit syndromes; the demodulator uses that to repair the least
/// reliable bits of a packet that fails the check.
pub fn bit_syndrome(len: usize, bit: usize) -> u32 {
    let mut crc = 0u32;
    for i in 0..len {
        let byte = if i == bit / 8 { 0x80u8 >> (bit % 8) } else { 0 };
        crc = poly_pass(crc, byte);
    }
    crc >> 8
}

#[cfg(test)]
mod tests {
    use super::*;

    // calc() produces a residue that check() verifies to zero — this is the
    // CRC's defining property. The external anchor is that the routine is a
    // line-for-line port of OGN's PolyPass with the 0xFFFA0480 polynomial.
    #[test]
    fn calc_then_check_is_zero() {
        let data: Vec<u8> = (0u8..21).collect(); // Version + 20 payload bytes
        let crc = calc(&data);
        let mut full = data.clone();
        full.push((crc >> 16) as u8);
        full.push((crc >> 8) as u8);
        full.push(crc as u8);
        assert_eq!(check(&full), 0, "valid CRC must check to zero");

        // a single flipped bit must break the check
        full[0] ^= 0x01;
        assert_ne!(check(&full), 0);
    }
}
