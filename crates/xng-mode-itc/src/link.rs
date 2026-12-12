//! The ITC burst: unique word, coded header, coded data.
//!
//! A burst on the air is the 64-bit unique word, the 24-bit header under a
//! rate 1/2 convolutional code (48 bits), then the data under RS(16,12)
//! with a block interleaver. Two bits ride on every pi/4-DQPSK symbol.

use crate::fec;

/// The unique word that starts every burst, first bit on the air in the
/// most significant position.
pub const UNIQUE_WORD: u64 = 0xF337_EEB6_3766_0672;
pub const UNIQUE_WORD_BITS: usize = 64;

/// Largest data length (CRC included) the reference receiver accepts.
pub const MAX_LENGTH: usize = 0xC0;

/// The 24-bit burst header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Data bytes after the header, CRC included (9 bits).
    pub length: usize,
    /// 4-bit field, 1 in everything seen so far.
    pub mode: u8,
    /// Link packet type.
    pub ptype: u8,
}

impl Header {
    /// The 24-bit value with its 3 check bits.
    pub fn to_value(self) -> u32 {
        let v = ((self.length as u32 & 0x1FF) << 15)
            | (u32::from(self.mode & 0xF) << 11)
            | (u32::from(self.ptype) << 3);
        v | fec::header_check(v)
    }

    /// Parses a decoded header value. `None` when the check bits or the
    /// field ranges are wrong; the ranges are the ones the reference
    /// receiver enforces (mode 1, type high nibble 0, 3, 5 or 7).
    pub fn from_value(v: u32) -> Option<Self> {
        if fec::header_check(v) != 0 {
            return None;
        }
        let h = Header {
            length: ((v >> 15) & 0x1FF) as usize,
            mode: ((v >> 11) & 0xF) as u8,
            ptype: ((v >> 3) & 0xFF) as u8,
        };
        let high = h.ptype >> 4;
        let type_ok = h.ptype != 0 && matches!(high, 0 | 3 | 5 | 7);
        // The data must at least hold the CRC, and the trailer where the
        // type has one.
        let min = if has_trailer(h.ptype) { 6 } else { 2 };
        (type_ok && h.mode == 1 && (min..=MAX_LENGTH).contains(&h.length)).then_some(h)
    }

    /// Symbols that follow the header for this length.
    pub fn data_symbols(self) -> usize {
        fec::coded_len(self.length) * 4
    }
}

/// A burst after error correction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Burst {
    pub header: Header,
    /// The data bytes without the CRC (and without the trailer).
    pub payload: Vec<u8>,
    /// The 4 bytes before the CRC in packet types above 5 other than 0x70.
    /// The reference receiver cuts them off; they are most likely a
    /// truncated message authentication code. Not checked.
    pub trailer: Option<[u8; 4]>,
    pub crc_ok: bool,
    /// Bytes the Reed-Solomon decoder repaired.
    pub corrected: usize,
    pub failed_blocks: usize,
}

/// True for packet types whose data ends with a 4-byte trailer before the
/// CRC.
pub fn has_trailer(ptype: u8) -> bool {
    ptype > 5 && ptype != 0x70
}

/// Builds the bits of a burst (unique word, header, data) for a packet.
/// `payload` excludes trailer and CRC; `trailer` is added for the types
/// that carry one. Panics when the packet is longer than a header can
/// say ([`MAX_LENGTH`] bytes with trailer and CRC); this is a test and
/// example helper.
pub fn burst_bits(ptype: u8, payload: &[u8], trailer: [u8; 4]) -> Vec<u8> {
    let mut data = payload.to_vec();
    if has_trailer(ptype) {
        data.extend_from_slice(&trailer);
    }
    let crc = fec::crc16(&data);
    data.extend_from_slice(&crc.to_le_bytes());
    let header = Header {
        length: data.len(),
        mode: 1,
        ptype,
    };
    assert!(
        Header::from_value(header.to_value()) == Some(header),
        "type {ptype:02x} or length {} cannot be sent",
        data.len()
    );
    let mut bits: Vec<u8> = (0..UNIQUE_WORD_BITS)
        .rev()
        .map(|i| ((UNIQUE_WORD >> i) & 1) as u8)
        .collect();
    bits.extend_from_slice(&fec::header_encode(header.to_value()));
    for byte in fec::encode_data(&data) {
        bits.extend((0..8).rev().map(|i| (byte >> i) & 1));
    }
    bits
}

/// Decodes the data part of a burst from its soft bits (positive = 1,
/// most significant bit of each byte first).
pub fn decode_burst(header: Header, soft: &[f32]) -> Option<Burst> {
    let coded: Vec<u8> = soft
        .chunks_exact(8)
        .map(|c| c.iter().fold(0u8, |a, &b| (a << 1) | u8::from(b > 0.0)))
        .collect();
    // A byte is as sure as its weakest bit.
    let confidence: Vec<f32> = soft
        .chunks_exact(8)
        .map(|c| c.iter().fold(f32::INFINITY, |a, b| a.min(b.abs())))
        .collect();
    let d = fec::decode_data(&coded, header.length, Some(&confidence))?;
    let mut payload = d.data;
    let cut = if has_trailer(header.ptype) { 6 } else { 2 };
    if payload.len() < cut {
        return None;
    }
    payload.truncate(payload.len() - 2);
    let trailer = if cut == 6 {
        let t = payload.split_off(payload.len() - 4);
        Some([t[0], t[1], t[2], t[3]])
    } else {
        None
    };
    Some(Burst {
        header,
        payload,
        trailer,
        crc_ok: d.crc_ok,
        corrected: d.corrected,
        failed_blocks: d.failed_blocks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_value_round_trip() {
        // The header of a real base beacon: length 29, mode 1, type 2.
        let h = Header::from_value(0x0E8810).unwrap();
        assert_eq!((h.length, h.mode, h.ptype), (29, 1, 2));
        assert_eq!(h.to_value(), 0x0E8810);
        for ptype in [1u8, 2, 5, 6, 0x33, 0x34, 0x70] {
            for length in [6usize, 29, 100, 192] {
                let h = Header {
                    length,
                    mode: 1,
                    ptype,
                };
                assert_eq!(Header::from_value(h.to_value()), Some(h));
            }
        }
        let short = |ptype| {
            Header {
                length: 5,
                mode: 1,
                ptype,
            }
            .to_value()
        };
        assert!(Header::from_value(short(0x33)).is_none());
        assert!(Header::from_value(short(0x02)).is_some());
        assert!(Header::from_value(
            Header {
                length: 20,
                mode: 1,
                ptype: 0x11
            }
            .to_value()
        )
        .is_none());
    }

    /// A wayside status burst from the real recording (docs/notes/ITC.md).
    /// The bytes are what came off the air after the header, with the one
    /// byte the Reed-Solomon decoder repaired put right. Our encoder must
    /// reproduce them from the decoded data, parity and interleaving
    /// included, and the header value must say length 17, type 0x33.
    #[test]
    fn real_wayside_burst() {
        let unhex = |s: &str| -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        };
        let on_air = unhex("aa83627baf079ae659fd822f07e007d07dfbef00b1f0b8337e");
        let data = unhex("aa62af9a598207077def00b1837b07e6fd");
        assert_eq!(fec::crc16(&data), 0);
        assert_eq!(fec::encode_data(&data), on_air);
        let h = Header::from_value(0x08899d).unwrap();
        assert_eq!((h.length, h.mode, h.ptype), (17, 1, 0x33));
        let soft: Vec<f32> = on_air
            .iter()
            .flat_map(|b| {
                (0..8)
                    .rev()
                    .map(move |i| if (b >> i) & 1 == 1 { 1.0 } else { -1.0 })
            })
            .collect();
        let b = decode_burst(h, &soft).unwrap();
        assert!(b.crc_ok);
        assert_eq!(b.corrected, 0);
        assert_eq!(b.payload, unhex("aa62af9a598207077def00"));
        assert_eq!(b.trailer, Some([0xb1, 0x83, 0x7b, 0x07]));
        assert_eq!(
            burst_bits(0x33, &b.payload, b.trailer.unwrap())[112..].len(),
            on_air.len() * 8
        );
    }

    #[test]
    fn burst_round_trip() {
        for ptype in [2u8, 6, 0x33, 0x70] {
            let payload: Vec<u8> = (0..23).collect();
            let bits = burst_bits(ptype, &payload, [9, 8, 7, 6]);
            let soft: Vec<f32> = bits[64..112]
                .iter()
                .map(|&b| if b == 1 { 1.0 } else { -1.0 })
                .collect();
            let h = Header::from_value(fec::header_decode(soft.as_slice().try_into().unwrap()))
                .unwrap();
            assert_eq!(h.ptype, ptype);
            assert_eq!(bits.len(), 112 + h.data_symbols() * 2);
            let data: Vec<f32> = bits[112..]
                .iter()
                .map(|&b| if b == 1 { 1.0 } else { -1.0 })
                .collect();
            let b = decode_burst(h, &data).unwrap();
            assert!(b.crc_ok);
            assert_eq!(b.payload, payload);
            assert_eq!(b.trailer.is_some(), has_trailer(ptype));
        }
    }
}
