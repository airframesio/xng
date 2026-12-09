//! HOT -> EOT command frames (head of train to the rear unit, 452.9375 MHz).
//!
//! Layout from AAR S-5701 (MSRP Section K Part I), described in our words:
//! a long bit sync (456 alternating bits), a 24-bit frame sync
//! `1000 1111 0001 0001 0010 1001` sent as written, then the same 64-bit
//! block three times. Each block is a BCH(63,30) codeword plus an odd parity
//! bit. The 30 information bits, first sent first:
//!
//! ```text
//!   [0..2]    chaining bits (11)
//!   [2..5]    message type (000)
//!   [5..22]   unit ID, 17 bits, LSB first (the EOT's programmed address)
//!   [22..30]  command, 8 bits, LSB first: 0x55 status request, 0xAA emergency
//! ```
//!
//! The 33 parity bits are the remainder of the information polynomial
//! (first-sent bit = highest power) times x^33, divided by the generator
//! 0x37CD0EB67, with no mask. The spec does not say in which order the
//! remainder goes out. The EOT -> HOT check (`bch.rs`, confirmed on real
//! packets) works out to the remainder sent lowest power first, so that is
//! the order tried first; the other order is also accepted until a real HOT
//! recording settles it.
//!
//! Decoding: each of the three copies is checked (and repaired up to two bit
//! errors), then a bitwise majority of the three. The first good one wins.

use serde::Serialize;
use std::collections::HashMap;
use std::sync::OnceLock;

/// The 24-bit frame sync, first sent bit as the MSB.
pub const HOT_SYNC: u32 = 0x8F_1129;
/// Bits in the frame sync.
pub const HOT_SYNC_BITS: u32 = 24;
/// Information bits per block.
pub const INFO_BITS: usize = 30;
/// Parity bits per block.
pub const PARITY_BITS: usize = 33;
/// Codeword bits per block.
pub const CODE_BITS: usize = INFO_BITS + PARITY_BITS;
/// Bits per block on air (codeword plus odd parity).
pub const BLOCK_BITS: usize = CODE_BITS + 1;
/// Bits after the frame sync (three copies of the block).
pub const BODY_BITS: usize = 3 * BLOCK_BITS;
/// BCH(63,30) generator polynomial.
pub const GENERATOR: u64 = 0x3_7CD0_EB67;

/// Command code: status request.
pub const CMD_STATUS_REQUEST: u8 = 0x55;
/// Command code: emergency brake.
pub const CMD_EMERGENCY: u8 = 0xAA;

/// One decoded HOT -> EOT command.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HotCommand {
    /// Chaining bits (11 on every command).
    pub chaining: u8,
    /// Message type (000 for commands).
    pub message_type: u8,
    /// Unit ID of the EOT the command is for.
    pub unit_addr: u32,
    /// Command code.
    pub command: u8,
    /// "status_request", "emergency" or "unknown".
    pub command_text: &'static str,
    /// How many of the three copies checked out on their own.
    pub copies_ok: u8,
    /// Bits the BCH repair flipped in the copy that was used.
    pub corrected: u32,
    /// Whether that copy's odd parity bit was right.
    pub parity_ok: bool,
    /// True when the parity went out highest power first (the order the
    /// spec does not fix; false is the expected one).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub parity_msb_first: bool,
}

fn info_value(info: &[u8]) -> u64 {
    info.iter().fold(0u64, |v, &b| (v << 1) | (b & 1) as u64)
}

/// The 33-bit remainder for 30 information bits (first sent first), as a
/// value whose bit k is the coefficient of x^k.
pub fn remainder(info: &[u8]) -> u64 {
    let mut v = info_value(info) << PARITY_BITS;
    for i in (PARITY_BITS..PARITY_BITS + INFO_BITS).rev() {
        if v >> i & 1 == 1 {
            v ^= GENERATOR << (i - PARITY_BITS);
        }
    }
    v
}

/// Encode 30 information bits into the 63-bit codeword as sent (parity
/// lowest power first).
pub fn encode(info: &[u8]) -> Vec<u8> {
    let r = remainder(info);
    let mut out = info[..INFO_BITS].to_vec();
    out.extend((0..PARITY_BITS).map(|k| (r >> k & 1) as u8));
    out
}

fn received_parity(word: &[u8], msb_first: bool) -> u64 {
    (0..PARITY_BITS).fold(0u64, |v, k| {
        let bit = word[INFO_BITS + k] as u64 & 1;
        if msb_first {
            v | bit << (PARITY_BITS - 1 - k)
        } else {
            v | bit << k
        }
    })
}

fn syndrome(word: &[u8], msb_first: bool) -> u64 {
    remainder(&word[..INFO_BITS]) ^ received_parity(word, msb_first)
}

/// Syndromes of every one- and two-bit error, for each parity order.
fn table(msb_first: bool) -> &'static HashMap<u64, (u8, u8)> {
    static LSB: OnceLock<HashMap<u64, (u8, u8)>> = OnceLock::new();
    static MSB: OnceLock<HashMap<u64, (u8, u8)>> = OnceLock::new();
    let cell = if msb_first { &MSB } else { &LSB };
    cell.get_or_init(|| {
        let zero = vec![0u8; CODE_BITS];
        let single: Vec<u64> = (0..CODE_BITS)
            .map(|i| {
                let mut w = zero.clone();
                w[i] = 1;
                syndrome(&w, msb_first)
            })
            .collect();
        let mut t = HashMap::new();
        for i in 0..CODE_BITS {
            t.insert(single[i], (i as u8, u8::MAX));
            for j in i + 1..CODE_BITS {
                t.entry(single[i] ^ single[j]).or_insert((i as u8, j as u8));
            }
        }
        t
    })
}

/// Check and repair (up to two bit errors) a 63-bit codeword. Returns the
/// bits flipped and the parity order that matched.
pub fn repair(word: &mut [u8]) -> Option<(u32, bool)> {
    if word.len() != CODE_BITS {
        return None;
    }
    for msb_first in [false, true] {
        if syndrome(word, msb_first) == 0 {
            return Some((0, msb_first));
        }
    }
    for msb_first in [false, true] {
        let s = syndrome(word, msb_first);
        if let Some(&(i, j)) = table(msb_first).get(&s) {
            word[i as usize] ^= 1;
            if j == u8::MAX {
                return Some((1, msb_first));
            }
            word[j as usize] ^= 1;
            return Some((2, msb_first));
        }
    }
    None
}

fn field_lsb_first(bits: &[u8]) -> u32 {
    bits.iter().rev().fold(0u32, |v, &b| (v << 1) | (b & 1) as u32)
}

fn command_text(c: u8) -> &'static str {
    match c {
        CMD_STATUS_REQUEST => "status_request",
        CMD_EMERGENCY => "emergency",
        _ => "unknown",
    }
}

/// A repaired codeword: bits, bits flipped, parity order, odd parity good.
type Repaired = (Vec<u8>, u32, bool, bool);

/// Decode the [`BODY_BITS`] bits that follow the frame sync.
pub fn parse_body(body: &[u8]) -> Option<HotCommand> {
    if body.len() < BODY_BITS {
        return None;
    }
    let blocks: Vec<&[u8]> = body[..BODY_BITS].chunks(BLOCK_BITS).collect();
    let mut repaired: Vec<Option<Repaired>> = Vec::new();
    for b in &blocks {
        let mut w = b[..CODE_BITS].to_vec();
        let parity_ok = b.iter().map(|&x| x as u32).sum::<u32>() % 2 == 1;
        repaired.push(repair(&mut w).map(|(n, msb)| (w, n, msb, parity_ok)));
    }
    let copies_ok = repaired.iter().filter(|r| r.is_some()).count() as u8;
    let mut best = repaired.into_iter().flatten().min_by_key(|r| r.1);
    if best.is_none() {
        let mut vote: Vec<u8> = (0..BLOCK_BITS)
            .map(|i| (blocks.iter().map(|b| b[i] as u32).sum::<u32>() >= 2) as u8)
            .collect();
        let parity_ok = vote.iter().map(|&x| x as u32).sum::<u32>() % 2 == 1;
        if let Some((n, msb)) = repair(&mut vote[..CODE_BITS]) {
            vote.truncate(CODE_BITS);
            best = Some((vote, n, msb, parity_ok));
        }
    }
    let (w, corrected, parity_msb_first, parity_ok) = best?;
    let message_type = field_lsb_first(&w[2..5]) as u8;
    let command = field_lsb_first(&w[22..30]) as u8;
    Some(HotCommand {
        chaining: (w[0] << 1) | w[1],
        message_type,
        unit_addr: field_lsb_first(&w[5..22]),
        command,
        command_text: command_text(command),
        copies_ok,
        corrected,
        parity_ok,
        parity_msb_first,
    })
}

/// The 30 information bits of a command (for tests and the modulator).
pub fn info_bits(unit_addr: u32, command: u8) -> Vec<u8> {
    let mut v = vec![1, 1, 0, 0, 0];
    v.extend((0..17).map(|i| (unit_addr >> i & 1) as u8));
    v.extend((0..8).map(|i| command >> i & 1));
    v
}

/// The on-air bits after the bit sync: frame sync and three blocks.
pub fn frame_bits(unit_addr: u32, command: u8) -> Vec<u8> {
    let mut bits: Vec<u8> = (0..HOT_SYNC_BITS).rev().map(|i| (HOT_SYNC >> i & 1) as u8).collect();
    let mut block = encode(&info_bits(unit_addr, command));
    let ones: u32 = block.iter().map(|&b| b as u32).sum();
    block.push(ones.is_multiple_of(2) as u8);
    for _ in 0..3 {
        bits.extend_from_slice(&block);
    }
    bits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generator_divides_x63_minus_1() {
        // A BCH(63,30) generator must divide x^63 + 1.
        let mut v: u128 = (1u128 << 63) | 1;
        for i in (33..=63).rev() {
            if v >> i & 1 == 1 {
                v ^= (GENERATOR as u128) << (i - 33);
            }
        }
        assert_eq!(v, 0);
        assert_eq!(64 - GENERATOR.leading_zeros(), 34);
    }

    #[test]
    fn decodes_clean_command() {
        let bits = frame_bits(0x1_2345, CMD_EMERGENCY);
        let c = parse_body(&bits[24..]).unwrap();
        assert_eq!(c.unit_addr, 0x1_2345);
        assert_eq!(c.command, 0xAA);
        assert_eq!(c.command_text, "emergency");
        assert_eq!(c.chaining, 3);
        assert_eq!(c.message_type, 0);
        assert_eq!(c.copies_ok, 3);
        assert!(c.parity_ok);
        assert!(!c.parity_msb_first);
    }

    #[test]
    fn repairs_and_votes() {
        let mut bits = frame_bits(98_765, CMD_STATUS_REQUEST);
        // Two errors in copy 1, three in copy 2, four in copy 3.
        for i in [3, 40] {
            bits[24 + i] ^= 1;
        }
        for i in [1, 2, 50] {
            bits[24 + 64 + i] ^= 1;
        }
        for i in [10, 11, 12, 13] {
            bits[24 + 128 + i] ^= 1;
        }
        let c = parse_body(&bits[24..]).unwrap();
        assert_eq!(c.unit_addr, 98_765);
        assert_eq!(c.command_text, "status_request");
        assert_eq!(c.corrected, 2);

        // Every copy too damaged alone, but the errors don't line up: the
        // majority is clean.
        let mut bits = frame_bits(4242, CMD_EMERGENCY);
        for (copy, idx) in [(0, [0, 7, 20]), (1, [30, 31, 32]), (2, [45, 50, 60])] {
            for i in idx {
                bits[24 + copy * 64 + i] ^= 1;
            }
        }
        let c = parse_body(&bits[24..]).unwrap();
        assert_eq!(c.copies_ok, 0);
        assert_eq!(c.unit_addr, 4242);
    }

    #[test]
    fn accepts_msb_first_parity_and_rejects_noise() {
        let info = info_bits(777, CMD_STATUS_REQUEST);
        let r = remainder(&info);
        let mut w = info.clone();
        w.extend((0..PARITY_BITS).map(|k| (r >> (PARITY_BITS - 1 - k) & 1) as u8));
        assert_eq!(repair(&mut w.clone()), Some((0, true)));

        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut hits = 0;
        for _ in 0..2000 {
            let body: Vec<u8> = (0..BODY_BITS)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x & 1) as u8
                })
                .collect();
            hits += parse_body(&body).is_some() as u32;
        }
        assert_eq!(hits, 0);
    }
}
