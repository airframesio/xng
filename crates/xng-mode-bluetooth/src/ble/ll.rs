//! BLE link-layer bit-level primitives: channel map, data whitening and the
//! 24-bit CRC (Bluetooth Core Specification Vol 6 Part B §1.4, §3.1, §3.2).
//!
//! Everything here works on bytes in on-air order: within each byte the
//! least significant bit is the first one transmitted.

/// Access address of every advertising-channel packet (Vol 6 Part B §2.1.2).
pub const ADV_ACCESS_ADDRESS: u32 = 0x8E89_BED6;
/// CRC shift-register preset on the advertising channels (§3.1.1).
pub const ADV_CRC_INIT: u32 = 0x55_5555;

/// Centre frequency in Hz of a link-layer channel index (0–39). Indexes
/// 37, 38 and 39 are the primary advertising channels at 2402, 2426 and
/// 2480 MHz; 0–36 are the data / secondary advertising channels.
pub fn channel_freq_hz(index: u8) -> Option<u64> {
    let mhz = match index {
        37 => 2402,
        38 => 2426,
        39 => 2480,
        0..=10 => 2404 + 2 * index as u64,
        11..=36 => 2428 + 2 * (index as u64 - 11),
        _ => return None,
    };
    Some(mhz * 1_000_000)
}

/// Link-layer channel index for a centre frequency, within ±500 kHz.
pub fn channel_for_freq(freq_hz: u64) -> Option<u8> {
    (0u8..40).find(|&c| channel_freq_hz(c).is_some_and(|f| f.abs_diff(freq_hz) <= 500_000))
}

/// RF channel number (0–39, `2402 + 2k` MHz) as used by pcap pseudo-headers,
/// from a link-layer channel index.
pub fn rf_channel(index: u8) -> Option<u8> {
    channel_freq_hz(index).map(|f| ((f / 1_000_000 - 2402) / 2) as u8)
}

/// Link-layer channel index from an RF channel number (0–39).
pub fn index_from_rf_channel(rf: u8) -> Option<u8> {
    match rf {
        0 => Some(37),
        12 => Some(38),
        39 => Some(39),
        1..=11 => Some(rf - 1),
        13..=38 => Some(rf - 2),
        _ => None,
    }
}

/// Whiten or de-whiten `bytes` in place (the operation is its own inverse).
///
/// The whitener is the 7-bit LFSR `x^7 + x^4 + 1`. Position 0 is preset to
/// one and positions 1–6 to the channel index, most significant bit in
/// position 1 (§3.2). It covers the PDU and CRC, not the preamble or the
/// access address.
pub fn whiten(channel: u8, bytes: &mut [u8]) {
    let mut w = Whitener::new(channel);
    for b in bytes {
        *b ^= w.next_byte();
    }
}

/// The whitening LFSR as a stream, for callers that de-whiten bit by bit.
#[derive(Debug, Clone)]
pub struct Whitener {
    /// `pos[i]` is shift-register position `i`.
    pos: [u8; 7],
}

impl Whitener {
    pub fn new(channel: u8) -> Self {
        let mut pos = [0u8; 7];
        pos[0] = 1;
        for (i, p) in pos.iter_mut().enumerate().skip(1) {
            // Position 1 holds the MSB (bit 5) of the channel index.
            *p = (channel >> (6 - i)) & 1;
        }
        Self { pos }
    }

    /// A whitener with explicit register contents (`pos[i]` = position
    /// `i`). Bluetooth Classic uses the same LFSR with a clock-derived
    /// preset.
    pub fn from_positions(pos: [u8; 7]) -> Self {
        Self { pos }
    }

    /// Next whitening bit (the output of position 6).
    pub fn next_bit(&mut self) -> u8 {
        let out = self.pos[6];
        // Shift towards position 6; the output feeds position 0 and is
        // XORed into the input of position 4.
        self.pos[6] = self.pos[5];
        self.pos[5] = self.pos[4];
        self.pos[4] = self.pos[3] ^ out;
        self.pos[3] = self.pos[2];
        self.pos[2] = self.pos[1];
        self.pos[1] = self.pos[0];
        self.pos[0] = out;
        out
    }

    /// Next eight whitening bits packed LSB-first.
    pub fn next_byte(&mut self) -> u8 {
        (0..8).fold(0u8, |acc, i| acc | (self.next_bit() << i))
    }
}

/// 24-bit link-layer CRC over `bytes` (PDU header + payload), with shift
/// register preset `init` (0x555555 on advertising channels).
///
/// Polynomial `x^24 + x^10 + x^9 + x^6 + x^4 + x^3 + x + 1`; data enters LSB
/// first. The returned value holds register position 23 in bit 23; use
/// [`crc24_wire`] for the three bytes as they appear on air.
pub fn crc24(init: u32, bytes: &[u8]) -> u32 {
    let mut state = init & 0xFF_FFFF;
    for &byte in bytes {
        for i in 0..8 {
            let fb = ((state >> 23) & 1) ^ ((byte >> i) as u32 & 1);
            state = (state << 1) & 0xFF_FFFF;
            if fb != 0 {
                state ^= 0x00_065B;
            }
        }
    }
    state
}

/// The CRC as its three on-air bytes: position 23 is transmitted first, so
/// it lands in the least significant bit of the first byte.
pub fn crc24_wire(init: u32, bytes: &[u8]) -> [u8; 3] {
    let crc = crc24(init, bytes);
    let mut out = [0u8; 3];
    for i in 0..24 {
        let bit = ((crc >> (23 - i)) & 1) as u8;
        out[i / 8] |= bit << (i % 8);
    }
    out
}

/// True when `crc` (three on-air bytes) matches `pdu` for the preset `init`.
pub fn crc_ok(init: u32, pdu: &[u8], crc: &[u8]) -> bool {
    crc.len() == 3 && crc24_wire(init, pdu) == [crc[0], crc[1], crc[2]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_map() {
        assert_eq!(channel_freq_hz(37), Some(2_402_000_000));
        assert_eq!(channel_freq_hz(38), Some(2_426_000_000));
        assert_eq!(channel_freq_hz(39), Some(2_480_000_000));
        assert_eq!(channel_freq_hz(0), Some(2_404_000_000));
        assert_eq!(channel_freq_hz(10), Some(2_424_000_000));
        assert_eq!(channel_freq_hz(11), Some(2_428_000_000));
        assert_eq!(channel_freq_hz(36), Some(2_478_000_000));
        assert_eq!(channel_freq_hz(40), None);
        for c in 0..40 {
            let f = channel_freq_hz(c).unwrap();
            assert_eq!(channel_for_freq(f), Some(c));
            assert_eq!(index_from_rf_channel(rf_channel(c).unwrap()), Some(c));
        }
        assert_eq!(channel_for_freq(2_402_300_000), Some(37));
        assert_eq!(channel_for_freq(2_403_000_000), None);
    }

    #[test]
    fn whitening_is_an_involution_and_channel_dependent() {
        let orig: Vec<u8> = (0u8..40).collect();
        let mut a = orig.clone();
        whiten(37, &mut a);
        assert_ne!(a, orig);
        let mut b = orig.clone();
        whiten(38, &mut b);
        assert_ne!(a, b);
        whiten(37, &mut a);
        assert_eq!(a, orig);
    }

    /// The LFSR has period 127 and never reaches the all-zero state.
    #[test]
    fn whitening_period() {
        let mut w = Whitener::new(0);
        let first: Vec<u8> = (0..127).map(|_| w.next_bit()).collect();
        let second: Vec<u8> = (0..127).map(|_| w.next_bit()).collect();
        assert_eq!(first, second);
        assert_eq!(first.iter().filter(|&&b| b == 1).count(), 64);
    }
}
