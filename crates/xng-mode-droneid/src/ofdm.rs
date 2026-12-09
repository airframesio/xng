//! The DroneID OcuSync burst waveform: an LTE-like OFDM numerology
//! (15 kHz carriers, 601 occupied including an unused DC), nine symbols of
//! which the fourth and sixth are Zadoff-Chu sequences and the rest QPSK.

use num_complex::Complex;
use std::f64::consts::PI;

pub type C32 = Complex<f32>;

/// Native sample rate of the demodulator (1024 × 15 kHz).
pub const SAMPLE_RATE: f64 = 15_360_000.0;
pub const FFT_SIZE: usize = 1024;
pub const CARRIER_SPACING_HZ: f64 = 15_000.0;
/// Occupied carriers, DC excluded.
pub const CARRIERS: usize = 600;
/// Cyclic prefix of the first and last symbol, and of the others.
pub const CP_LONG: usize = 80;
pub const CP_SHORT: usize = 72;
/// Symbols in a full burst; older drones leave out the first.
pub const SYMBOLS: usize = 9;
/// Zero-based positions of the two Zadoff-Chu symbols and their roots.
pub const ZC1_SYMBOL: usize = 3;
pub const ZC2_SYMBOL: usize = 5;
pub const ZC1_ROOT: u32 = 600;
pub const ZC2_ROOT: u32 = 147;
/// Zero-based positions of the six symbols that carry coded bits.
pub const DATA_SYMBOLS: [usize; 6] = [1, 2, 4, 6, 7, 8];
/// One short-prefix symbol.
pub const SYMBOL_LEN: usize = FFT_SIZE + CP_SHORT;
/// Occupied bandwidth one-sided, Hz.
pub const HALF_BANDWIDTH_HZ: f64 = 4_515_000.0;

/// Signed carrier number (−300..−1, 1..300) of occupied carrier `i`.
#[inline]
pub fn carrier_number(i: usize) -> i32 {
    let k = i as i32 - (CARRIERS / 2) as i32;
    if k >= 0 {
        k + 1
    } else {
        k
    }
}

/// FFT bin of occupied carrier `i`, shifted by `shift` whole carriers.
#[inline]
pub fn carrier_bin(i: usize, shift: i32) -> usize {
    (carrier_number(i) + shift).rem_euclid(FFT_SIZE as i32) as usize
}

/// The 600 carrier values of a Zadoff-Chu symbol: a length-601 sequence
/// with its middle element dropped.
pub fn zc_carriers(root: u32) -> Vec<C32> {
    (0u64..601)
        .filter(|&n| n != 300)
        .map(|n| {
            let phase = -PI * ((root as u64 * n * (n + 1)) % 1202) as f64 / 601.0;
            C32::new(phase.cos() as f32, phase.sin() as f32)
        })
        .collect()
}

/// Map two bits to a QPSK point (first bit on I, second on Q; 0 → positive).
#[inline]
pub fn qpsk(b0: u8, b1: u8) -> C32 {
    let a = std::f32::consts::FRAC_1_SQRT_2;
    C32::new(if b0 == 0 { a } else { -a }, if b1 == 0 { a } else { -a })
}

/// Start of each symbol's body relative to the body of the first
/// Zadoff-Chu symbol, assuming the long last prefix.
pub fn body_offset(symbol: usize) -> isize {
    let rel = (symbol as isize - ZC1_SYMBOL as isize) * SYMBOL_LEN as isize;
    if symbol == SYMBOLS - 1 {
        rel + (CP_LONG - CP_SHORT) as isize
    } else {
        rel
    }
}
