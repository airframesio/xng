//! Bit-level coding of the 802.11 OFDM PHY: scrambler, convolutional
//! code with puncturing, interleaver, constellation mapping, FCS.

use num_complex::Complex;

type C = Complex<f32>;

/// One of the eight 20 MHz OFDM rates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    /// kbit/s.
    pub kbps: u32,
    /// RATE field of SIGNAL, R1 in the most significant of the 4 bits.
    pub signal_bits: u8,
    /// Coded bits per subcarrier (1 BPSK, 2 QPSK, 4 16-QAM, 6 64-QAM).
    pub bpsc: usize,
    /// Code rate as (numerator, denominator).
    pub code: (usize, usize),
}

pub const RATES: [Rate; 8] = [
    Rate { kbps: 6000, signal_bits: 0b1101, bpsc: 1, code: (1, 2) },
    Rate { kbps: 9000, signal_bits: 0b1111, bpsc: 1, code: (3, 4) },
    Rate { kbps: 12000, signal_bits: 0b0101, bpsc: 2, code: (1, 2) },
    Rate { kbps: 18000, signal_bits: 0b0111, bpsc: 2, code: (3, 4) },
    Rate { kbps: 24000, signal_bits: 0b1001, bpsc: 4, code: (1, 2) },
    Rate { kbps: 36000, signal_bits: 0b1011, bpsc: 4, code: (3, 4) },
    Rate { kbps: 48000, signal_bits: 0b0001, bpsc: 6, code: (2, 3) },
    Rate { kbps: 54000, signal_bits: 0b0011, bpsc: 6, code: (3, 4) },
];

impl Rate {
    pub fn from_kbps(kbps: u32) -> Option<Rate> {
        RATES.iter().copied().find(|r| r.kbps == kbps)
    }

    pub fn from_signal_bits(bits: u8) -> Option<Rate> {
        RATES.iter().copied().find(|r| r.signal_bits == bits)
    }

    /// Coded bits per OFDM symbol.
    pub fn cbps(&self) -> usize {
        48 * self.bpsc
    }

    /// Data bits per OFDM symbol.
    pub fn dbps(&self) -> usize {
        self.cbps() * self.code.0 / self.code.1
    }

    /// OFDM symbols needed for a PSDU of `len` bytes (16 SERVICE bits and
    /// 6 tail bits included).
    pub fn symbols_for(&self, len: usize) -> usize {
        (16 + 8 * len + 6).div_ceil(self.dbps())
    }
}

/// The frame-synchronous scrambler, x^7 + x^4 + 1. `state` holds x1..x7
/// with x7 in bit 6.
pub struct Scrambler(pub u8);

impl Scrambler {
    /// Next bit of the scrambling sequence.
    pub fn next_bit(&mut self) -> u8 {
        let b = ((self.0 >> 6) ^ (self.0 >> 3)) & 1;
        self.0 = ((self.0 << 1) | b) & 0x7F;
        b
    }
}

/// Pilot polarity p_0..p_126: the scrambler sequence from the all-ones
/// state, 0 -> +1 and 1 -> -1.
pub fn pilot_polarity() -> [f32; 127] {
    let mut s = Scrambler(0x7F);
    let mut p = [0.0; 127];
    for v in p.iter_mut() {
        *v = if s.next_bit() == 0 { 1.0 } else { -1.0 };
    }
    p
}

const G0: u8 = 0o133;
const G1: u8 = 0o171;

fn parity(x: u8) -> u8 {
    (x.count_ones() & 1) as u8
}

/// Rate 1/2, K = 7 convolutional encoder: for each input bit, output A
/// (133 octal) then B (171 octal).
pub fn conv_encode(bits: &[u8]) -> Vec<u8> {
    let mut sr = 0u8;
    let mut out = Vec::with_capacity(bits.len() * 2);
    for &b in bits {
        sr = ((sr >> 1) | (b << 6)) & 0x7F;
        out.push(parity(sr & G0));
        out.push(parity(sr & G1));
    }
    out
}

/// Which of the mother code's bits are sent, as a repeating pattern.
fn puncture_pattern(code: (usize, usize)) -> &'static [bool] {
    match code {
        (2, 3) => &[true, true, true, false],
        (3, 4) => &[true, true, true, false, false, true],
        _ => &[true, true],
    }
}

pub fn puncture(coded: &[u8], code: (usize, usize)) -> Vec<u8> {
    let p = puncture_pattern(code);
    coded.iter().enumerate().filter(|(i, _)| p[i % p.len()]).map(|(_, b)| *b).collect()
}

/// Put zeros (erasures) back where bits were punctured.
pub fn depuncture(soft: &[f32], code: (usize, usize)) -> Vec<f32> {
    let p = puncture_pattern(code);
    let kept = p.iter().filter(|k| **k).count();
    let mut out = Vec::with_capacity(soft.len() * p.len() / kept + p.len());
    let mut it = soft.iter();
    'outer: loop {
        for &keep in p {
            if keep {
                match it.next() {
                    Some(v) => out.push(*v),
                    None => break 'outer,
                }
            } else {
                out.push(0.0);
            }
        }
    }
    // Drop erasures appended after the last real bit.
    while out.len() % 2 != 0 {
        out.pop();
    }
    out
}

/// Soft-decision Viterbi decoder for [`conv_encode`]. `soft` holds one
/// value per coded bit, positive for 1, negative for 0, zero for unknown.
/// The encoder is assumed to start in state zero.
pub fn viterbi(soft: &[f32]) -> Vec<u8> {
    let n = soft.len() / 2;
    const NS: usize = 64;
    // For state s (the six previous bits, newest in bit 5) and input b,
    // the register is (b << 6) | s and the next state is that >> 1.
    let mut out_a = [[0f32; 2]; NS];
    let mut out_b = [[0f32; 2]; NS];
    for s in 0..NS {
        for b in 0..2 {
            let sr = ((b as u8) << 6) | s as u8;
            out_a[s][b] = if parity(sr & G0) == 1 { 1.0 } else { -1.0 };
            out_b[s][b] = if parity(sr & G1) == 1 { 1.0 } else { -1.0 };
        }
    }
    let mut metric = [f32::NEG_INFINITY; NS];
    metric[0] = 0.0;
    let mut decisions: Vec<u64> = Vec::with_capacity(n);
    for t in 0..n {
        let (a, b) = (soft[2 * t], soft[2 * t + 1]);
        let mut next = [f32::NEG_INFINITY; NS];
        let mut dec = 0u64;
        for s in 0..NS {
            let m = metric[s];
            if m == f32::NEG_INFINITY {
                continue;
            }
            for bit in 0..2 {
                let ns = (((bit as usize) << 6) | s) >> 1;
                let v = m + a * out_a[s][bit] + b * out_b[s][bit];
                if v > next[ns] {
                    next[ns] = v;
                    // The predecessor is told apart by its lowest bit.
                    if s & 1 == 1 {
                        dec |= 1 << ns;
                    } else {
                        dec &= !(1 << ns);
                    }
                }
            }
        }
        metric = next;
        decisions.push(dec);
    }
    let mut state = (0..NS).max_by(|a, b| metric[*a].total_cmp(&metric[*b])).unwrap_or(0);
    let mut bits = vec![0u8; n];
    for t in (0..n).rev() {
        // The input bit that led into `state` is its newest bit.
        bits[t] = ((state >> 5) & 1) as u8;
        let low = ((decisions[t] >> state) & 1) as usize;
        state = ((state << 1) & 0x3F) | low;
    }
    bits
}

/// Interleaver: position in the transmitted symbol of coded bit `k`.
fn interleave_index(k: usize, cbps: usize, bpsc: usize) -> usize {
    let s = (bpsc / 2).max(1);
    let i = (cbps / 16) * (k % 16) + k / 16;
    s * (i / s) + (i + cbps - (16 * i / cbps)) % s
}

pub fn interleave<T: Copy + Default>(input: &[T], bpsc: usize) -> Vec<T> {
    let n = input.len();
    let mut out = vec![T::default(); n];
    for (k, v) in input.iter().enumerate() {
        out[interleave_index(k, n, bpsc)] = *v;
    }
    out
}

pub fn deinterleave<T: Copy + Default>(input: &[T], bpsc: usize) -> Vec<T> {
    let n = input.len();
    let mut out = vec![T::default(); n];
    for (k, v) in out.iter_mut().enumerate() {
        *v = input[interleave_index(k, n, bpsc)];
    }
    out
}

/// Gray-coded amplitude levels for one axis, indexed by the bits (first
/// bit most significant).
fn axis_level(bits: &[u8]) -> f32 {
    match bits {
        [b] => [-1.0, 1.0][*b as usize],
        [a, b] => [-3.0, -1.0, 3.0, 1.0][((*a << 1) | *b) as usize],
        [a, b, c] => [-7.0, -5.0, -1.0, -3.0, 7.0, 5.0, 1.0, 3.0][((*a << 2) | (*b << 1) | *c) as usize],
        _ => 0.0,
    }
}

/// Constellation scale so that average power is one.
pub fn kmod(bpsc: usize) -> f32 {
    match bpsc {
        1 => 1.0,
        2 => 1.0 / 2f32.sqrt(),
        4 => 1.0 / 10f32.sqrt(),
        _ => 1.0 / 42f32.sqrt(),
    }
}

/// Map `bpsc` bits to a constellation point.
pub fn map(bits: &[u8], bpsc: usize) -> C {
    if bpsc == 1 {
        return C::new(axis_level(bits), 0.0);
    }
    let h = bpsc / 2;
    C::new(axis_level(&bits[..h]), axis_level(&bits[h..])) * kmod(bpsc)
}

/// Soft bits (positive = 1) of an equalized point, scaled by `weight`.
pub fn demap(point: C, bpsc: usize, weight: f32, out: &mut Vec<f32>) {
    let k = kmod(bpsc);
    let axis = |x: f32, n: usize, out: &mut Vec<f32>| {
        let x = x / k;
        match n {
            1 => out.push(x * weight),
            2 => {
                out.push(x * weight);
                out.push((2.0 - x.abs()) * weight);
            }
            _ => {
                out.push(x * weight);
                out.push((4.0 - x.abs()) * weight);
                out.push((2.0 - (x.abs() - 4.0).abs()) * weight);
            }
        }
    };
    if bpsc == 1 {
        axis(point.re, 1, out);
    } else {
        axis(point.re, bpsc / 2, out);
        axis(point.im, bpsc / 2, out);
    }
}

/// IEEE 802 CRC-32 as carried in the FCS (little endian on the air).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// True when the last four bytes of `psdu` are the FCS of the rest.
pub fn fcs_ok(psdu: &[u8]) -> bool {
    psdu.len() >= 4 && {
        let (body, fcs) = psdu.split_at(psdu.len() - 4);
        crc32(body).to_le_bytes() == fcs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 127-bit sequence the scrambler repeats from the all-ones
    /// state. The expected string was written down from memory of the
    /// standard, separately from the shift-register code, so this is a
    /// cross-check of two recollections, not a check against the text.
    #[test]
    fn scrambler_sequence_from_all_ones() {
        let expect = "0000111011110010110010010000001000100110001011101011011000001100110101001110011110110100001010101111101001010001101110001111111";
        let mut s = Scrambler(0x7F);
        let got: String = (0..127).map(|_| char::from(b'0' + s.next_bit())).collect();
        assert_eq!(got, expect);
    }

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn interleaver_is_a_permutation_and_inverts() {
        for r in RATES {
            let n = r.cbps();
            let v: Vec<usize> = (0..n).collect();
            let i = interleave(&v, r.bpsc);
            let mut seen = i.clone();
            seen.sort();
            assert_eq!(seen, v);
            assert_eq!(deinterleave(&i, r.bpsc), v);
        }
    }

    #[test]
    fn viterbi_recovers_every_code_rate_with_errors() {
        let mut x = 0x1234_5678u32;
        let mut bits: Vec<u8> = (0..600)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x & 1) as u8
            })
            .collect();
        bits.extend([0; 6]);
        for code in [(1, 2), (2, 3), (3, 4)] {
            let tx = puncture(&conv_encode(&bits), code);
            let mut soft: Vec<f32> = tx.iter().map(|b| if *b == 1 { 1.0 } else { -1.0 }).collect();
            // A flipped bit every 60 coded bits.
            for i in (7..soft.len()).step_by(60) {
                soft[i] = -soft[i];
            }
            let rx = viterbi(&depuncture(&soft, code));
            // The decoder is not told the end state (in a frame, pad bits
            // follow the tail), so with a punctured code the last few bits
            // cannot be trusted. Those are the six tail bits, which is
            // what the tail is for; everything before them must be right.
            let n = bits.len() - 6;
            assert_eq!(&rx[..n], &bits[..n], "code {code:?}");
        }
    }

    #[test]
    fn demap_agrees_with_map() {
        for bpsc in [1, 2, 4, 6] {
            for v in 0..(1u32 << bpsc) {
                let bits: Vec<u8> = (0..bpsc).map(|i| ((v >> (bpsc - 1 - i)) & 1) as u8).collect();
                let mut soft = Vec::new();
                demap(map(&bits, bpsc), bpsc, 1.0, &mut soft);
                let hard: Vec<u8> = soft.iter().map(|s| (*s > 0.0) as u8).collect();
                assert_eq!(hard, bits, "bpsc {bpsc} value {v}");
            }
        }
    }
}
