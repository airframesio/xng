//! Link-layer bit plumbing shared by every LE PHY: channel numbering,
//! whitening, CRC-24 and the LE Coded convolutional code.
//!
//! Everything here follows the Bluetooth Core Specification, Vol 6 Part B
//! (sections 1.4 channel map, 3.1 CRC, 3.2 whitening, 3.3 coding).

/// Access address of every advertising physical channel PDU.
pub const ADV_ACCESS_ADDRESS: u32 = 0x8E89_BED6;
/// CRC shift register preset on the advertising channels.
pub const ADV_CRC_INIT: u32 = 0x55_5555;

/// LE physical layers a packet can arrive on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phy {
    Le1M,
    Le2M,
    /// LE Coded, 500 kb/s (two symbols per bit).
    CodedS2,
    /// LE Coded, 125 kb/s (eight symbols per bit): "long range".
    CodedS8,
}

impl Phy {
    pub fn name(self) -> &'static str {
        match self {
            Phy::Le1M => "LE 1M",
            Phy::Le2M => "LE 2M",
            Phy::CodedS2 => "LE Coded S=2",
            Phy::CodedS8 => "LE Coded S=8",
        }
    }

    pub fn is_coded(self) -> bool {
        matches!(self, Phy::CodedS2 | Phy::CodedS8)
    }

    /// Information bit rate, bits per second.
    pub fn bit_rate(self) -> u32 {
        match self {
            Phy::Le1M => 1_000_000,
            Phy::Le2M => 2_000_000,
            Phy::CodedS2 => 500_000,
            Phy::CodedS8 => 125_000,
        }
    }
}

/// Centre frequency of a link-layer channel index (0..=39), Hz.
/// 37, 38 and 39 are the primary advertising channels at 2402, 2426 and
/// 2480 MHz; 0..=36 fill the gaps in ascending order.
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

/// Link-layer channel index whose centre is within 500 kHz of `freq_hz`.
pub fn channel_index(freq_hz: u64) -> Option<u8> {
    (0u8..40).find(|&i| channel_freq_hz(i).unwrap().abs_diff(freq_hz) <= 500_000)
}

pub fn is_primary(index: u8) -> bool {
    (37..=39).contains(&index)
}

/// Whitening LFSR (x^7 + x^4 + 1), seeded with the channel index.
#[derive(Debug, Clone)]
pub struct Whitener(u8);

impl Whitener {
    pub fn new(channel: u8) -> Self {
        // Position 0 is one, positions 1..6 hold the channel index MSB first.
        Whitener((channel & 0x3F) | 0x40)
    }

    pub fn next_bit(&mut self) -> u8 {
        let out = self.0 & 1;
        self.0 >>= 1;
        if out != 0 {
            self.0 ^= 0x44;
        }
        out
    }

    /// Whiten or dewhiten bytes in place (bits go out LSB first).
    pub fn apply(&mut self, bytes: &mut [u8]) {
        for b in bytes {
            for i in 0..8 {
                *b ^= self.next_bit() << i;
            }
        }
    }
}

/// Whiten or dewhiten a whole PDU + CRC for `channel`.
pub fn whiten(channel: u8, bytes: &mut [u8]) {
    Whitener::new(channel).apply(bytes);
}

/// CRC-24 over `data` (bits LSB first) from preset `init`. The result holds
/// register position 23 in bit 23; see [`crc_to_air`] for the on-air bytes.
pub fn crc24(init: u32, data: &[u8]) -> u32 {
    let mut lfsr = init & 0xFF_FFFF;
    for &byte in data {
        for i in 0..8 {
            let fb = ((lfsr >> 23) ^ (byte as u32 >> i)) & 1;
            lfsr = (lfsr << 1) & 0xFF_FFFF;
            if fb != 0 {
                lfsr ^= 0x00_065B;
            }
        }
    }
    lfsr
}

/// The CRC goes out most significant bit first, so each on-air byte (read
/// LSB first like the rest of the packet) is bit-reversed.
pub fn crc_to_air(crc: u32) -> [u8; 3] {
    [
        ((crc >> 16) as u8).reverse_bits(),
        ((crc >> 8) as u8).reverse_bits(),
        (crc as u8).reverse_bits(),
    ]
}

pub fn crc_ok(init: u32, pdu: &[u8], air_crc: &[u8]) -> bool {
    air_crc.len() == 3 && crc_to_air(crc24(init, pdu)) == air_crc
}

pub fn bytes_to_bits(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .flat_map(|b| (0..8).map(move |i| (b >> i) & 1))
        .collect()
}

pub fn bits_to_bytes(bits: &[u8]) -> Vec<u8> {
    bits.chunks(8)
        .map(|c| {
            c.iter()
                .enumerate()
                .fold(0u8, |a, (i, b)| a | ((b & 1) << i))
        })
        .collect()
}

/// LE Coded FEC: rate 1/2, constraint length 4, non-systematic,
/// G0 = 1 + D + D^2 + D^3, G1 = 1 + D^2 + D^3. Output is a0 then a1 per bit.
/// The encoder starts from the all-zero state; the caller appends the three
/// zero termination bits.
pub fn fec_encode(bits: &[u8], state: &mut u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(bits.len() * 2);
    for &b in bits {
        let (a0, a1) = fec_outputs(*state, b & 1);
        out.push(a0);
        out.push(a1);
        *state = ((*state << 1) | (b & 1)) & 7;
    }
    out
}

/// Encoder outputs for input `b` from `state` (bit 0 = most recent input).
#[inline]
fn fec_outputs(state: u8, b: u8) -> (u8, u8) {
    let d1 = state & 1;
    let d2 = (state >> 1) & 1;
    let d3 = (state >> 2) & 1;
    (b ^ d1 ^ d2 ^ d3, b ^ d2 ^ d3)
}

/// Soft-decision Viterbi decoder for the LE Coded code. `soft` holds one
/// value per coded bit, positive meaning one. Starts in state zero; with
/// `terminated` the path must also end there (the last three decoded bits
/// are then the zero tail and are included in the output).
/// Returns the decoded bits and the winning path metric.
pub fn fec_decode(soft: &[f32], terminated: bool) -> (Vec<u8>, f32) {
    let n = soft.len() / 2;
    const NEG: f32 = -1.0e30;
    let mut metric = [NEG; 8];
    metric[0] = 0.0;
    // Per step, per new state: the input bit is the state's low bit, and the
    // survivor is recorded as the oldest bit of the predecessor.
    let mut surv = vec![0u8; n];
    for t in 0..n {
        let (s0, s1) = (soft[2 * t], soft[2 * t + 1]);
        let mut next = [NEG; 8];
        let mut dec = 0u8;
        for ns in 0..8u8 {
            let b = ns & 1;
            let mut best = NEG;
            let mut best_hi = 0u8;
            for hi in 0..2u8 {
                let ps = (ns >> 1) | (hi << 2);
                let pm = metric[ps as usize];
                if pm <= NEG {
                    continue;
                }
                let (a0, a1) = fec_outputs(ps, b);
                let m = pm + if a0 == 1 { s0 } else { -s0 } + if a1 == 1 { s1 } else { -s1 };
                if m > best {
                    best = m;
                    best_hi = hi;
                }
            }
            next[ns as usize] = best;
            dec |= best_hi << ns;
        }
        metric = next;
        surv[t] = dec;
    }
    let mut state = if terminated {
        0u8
    } else {
        (0..8u8)
            .max_by(|&a, &b| metric[a as usize].total_cmp(&metric[b as usize]))
            .unwrap()
    };
    let best = metric[state as usize];
    let mut bits = vec![0u8; n];
    for t in (0..n).rev() {
        bits[t] = state & 1;
        let hi = (surv[t] >> state) & 1;
        state = (state >> 1) | (hi << 2);
    }
    (bits, best)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_map_round_trips() {
        assert_eq!(channel_freq_hz(37), Some(2_402_000_000));
        assert_eq!(channel_freq_hz(0), Some(2_404_000_000));
        assert_eq!(channel_freq_hz(10), Some(2_424_000_000));
        assert_eq!(channel_freq_hz(38), Some(2_426_000_000));
        assert_eq!(channel_freq_hz(11), Some(2_428_000_000));
        assert_eq!(channel_freq_hz(36), Some(2_478_000_000));
        assert_eq!(channel_freq_hz(39), Some(2_480_000_000));
        for i in 0..40 {
            assert_eq!(channel_index(channel_freq_hz(i).unwrap()), Some(i));
        }
        assert_eq!(channel_index(2_401_000_000), None);
    }

    #[test]
    fn whitening_is_an_involution_and_differs_by_channel() {
        let orig: Vec<u8> = (0..40).collect();
        let mut a = orig.clone();
        whiten(37, &mut a);
        assert_ne!(a, orig);
        let mut b = orig.clone();
        whiten(38, &mut b);
        assert_ne!(a, b);
        whiten(37, &mut a);
        assert_eq!(a, orig);
    }

    #[test]
    fn whitening_sequence_has_full_period() {
        let mut w = Whitener::new(37);
        let first: Vec<u8> = (0..127).map(|_| w.next_bit()).collect();
        let second: Vec<u8> = (0..127).map(|_| w.next_bit()).collect();
        assert_eq!(first, second);
        assert_eq!(first.iter().filter(|&&b| b == 1).count(), 64);
    }

    #[test]
    fn fec_round_trips_and_corrects() {
        let bits: Vec<u8> = (0..200).map(|i| ((i * 7 + i / 3) % 5 < 2) as u8).collect();
        let mut tx = bits.clone();
        tx.extend([0, 0, 0]);
        let mut st = 0;
        let coded = fec_encode(&tx, &mut st);
        assert_eq!(st, 0);
        let mut soft: Vec<f32> = coded
            .iter()
            .map(|&b| if b == 1 { 1.0 } else { -1.0 })
            .collect();
        // Flip isolated coded bits; free distance 6 corrects two per span.
        for i in (5..soft.len()).step_by(37) {
            soft[i] = -soft[i];
        }
        let (dec, _) = fec_decode(&soft, true);
        assert_eq!(&dec[..200], &bits[..]);
        assert_eq!(&dec[200..], &[0, 0, 0]);
    }

    #[test]
    fn fec_impulse_response_matches_the_generators() {
        // A single one: a0 taps 1111, a1 taps 1011 (1 + D^2 + D^3).
        let mut st = 0;
        let c = fec_encode(&[1, 0, 0, 0], &mut st);
        assert_eq!(c, vec![1, 1, 1, 0, 1, 1, 1, 1]);
    }
}
