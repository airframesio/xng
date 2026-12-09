//! Reed-Solomon error control for long packets (Issue 2, §E.3.2).
//!
//! A packet with the error control bit of the network header set carries 32
//! Reed-Solomon parity bytes in place of the CRC-24. The code is RS(255,223)
//! over GF(2^8) with field polynomial 1 + x² + x³ + x⁴ + x⁸, primitive
//! element 11 and first consecutive root 121. Network header and scrambled
//! ADS-L data are prefixed with zeros to 223 bytes for the computation; the
//! zeros are not transmitted.
//!
//! The specification gives the parameters and no worked example. This reads
//! "primitive element 11" the way the common `init_rs(symsize, gfpoly, fcr,
//! prim, nroots)` interface does, the generator roots being α^(11·(121+i)),
//! and sends the parity highest-degree coefficient first. Both are
//! assumptions until a packet from another implementation is available.

use std::sync::OnceLock;
use xng_dsp::rs::ReedSolomon;

/// Reed-Solomon parity bytes at the end of an FEC packet.
pub const PARITY_BYTES: usize = 32;
/// Codeword length of the unshortened code.
const CODEWORD: usize = 255;
/// Most bytes the network header and ADS-L data can take together.
pub const MAX_PROTECTED_BYTES: usize = CODEWORD - PARITY_BYTES;
/// Most byte errors the code corrects in one packet.
pub const MAX_CORRECTABLE: usize = PARITY_BYTES / 2;

fn codec() -> &'static ReedSolomon {
    static RS: OnceLock<ReedSolomon> = OnceLock::new();
    RS.get_or_init(|| ReedSolomon::with_generator(0x11D, 11, PARITY_BYTES, 121))
}

/// The 32 parity bytes for `protected` (network header + scrambled data).
pub fn parity(protected: &[u8]) -> Vec<u8> {
    assert!(protected.len() <= MAX_PROTECTED_BYTES);
    // Leading zeros leave the division remainder unchanged, so the implicit
    // padding needs no work on the encode side.
    codec().encode(protected)
}

/// Correct `packet` (network header + scrambled data + parity) in place.
/// Returns the number of bytes changed, or `None` when the packet has more
/// errors than the code can correct.
pub fn correct(packet: &mut [u8]) -> Option<usize> {
    if packet.len() <= PARITY_BYTES || packet.len() > CODEWORD {
        return None;
    }
    let pad = CODEWORD - packet.len();
    let mut cw = [0u8; CODEWORD];
    cw[pad..].copy_from_slice(packet);
    let fixed = codec().correct(&mut cw, &[]).ok()?;
    // A "correction" inside the padding means the decoder landed on some
    // other codeword: the padding is known to be zero.
    if cw[..pad].iter().any(|&b| b != 0) {
        return None;
    }
    packet.copy_from_slice(&cw[pad..]);
    Some(fixed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(len: usize) -> Vec<u8> {
        let mut p: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
        let par = parity(&p);
        p.extend(par);
        p
    }

    #[test]
    fn clean_packet_needs_no_correction() {
        let mut p = sample(65);
        let orig = p.clone();
        assert_eq!(correct(&mut p), Some(0));
        assert_eq!(p, orig);
    }

    #[test]
    fn sixteen_byte_errors_are_corrected_seventeen_are_not() {
        let orig = sample(65);
        let mut p = orig.clone();
        for i in 0..MAX_CORRECTABLE {
            p[i * 6] ^= 0x5A;
        }
        assert_eq!(correct(&mut p), Some(MAX_CORRECTABLE));
        assert_eq!(p, orig);

        let mut p = orig.clone();
        for i in 0..=MAX_CORRECTABLE {
            p[i * 5] ^= 0xC3;
        }
        assert_eq!(correct(&mut p), None);
    }

    #[test]
    fn full_length_block() {
        let orig = sample(MAX_PROTECTED_BYTES);
        let mut p = orig.clone();
        p[0] ^= 1;
        p[254] ^= 0x80;
        assert_eq!(correct(&mut p), Some(2));
        assert_eq!(p, orig);
    }

    #[test]
    fn random_bytes_are_rejected() {
        let mut x = 0x2545_F491u32;
        let mut accepted = 0;
        for _ in 0..2000 {
            let mut p: Vec<u8> = (0..97)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    (x >> 11) as u8
                })
                .collect();
            accepted += correct(&mut p).is_some() as u32;
        }
        assert_eq!(accepted, 0);
    }
}
