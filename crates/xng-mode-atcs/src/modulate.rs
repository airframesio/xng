//! ATCS RF modulator for the synthetic loopback tests.
//!
//! Self-generated: this exists only to exercise the IQ front end
//! ([`crate::demod::FskDemod`]) and the frame decoder end to end. The RS
//! code and the frame layout are checked separately against the S-5800
//! test vectors and a real on-air recording (see PROVENANCE.md).
//!
//! Burst: 40 bits of 1010... bit sync, then for each frame the 40-bit
//! frame sync and its RS-coded blocks (busy bits included), NRZ 2-FSK
//! with the higher tone for 0 and the lower tone for 1.

use crate::radio;
use num_complex::Complex;
use std::f64::consts::TAU;

const BAUD: f64 = 4_800.0;
/// FSK deviation each side of the channel center.
pub const DEVIATION_HZ: f64 = 1_800.0;

/// Bit sync: alternating bits starting with 1.
pub fn preamble_bits(n: usize) -> Vec<u8> {
    (0..n).map(|i| ((i & 1) ^ 1) as u8).collect()
}

/// The 40 frame sync bits, first sent first.
pub fn frame_sync_bits() -> Vec<u8> {
    (0..radio::FRAME_SYNC_BITS)
        .rev()
        .map(|i| ((radio::FRAME_SYNC >> i) & 1) as u8)
        .collect()
}

/// On-air bits of one frame: frame sync plus its coded blocks.
pub fn frame_bits(address_type: u8, datagram: &[u8], busy: u8) -> Vec<u8> {
    let mut bits = frame_sync_bits();
    bits.extend(radio::encode_blocks(
        &radio::build_frame(address_type, datagram),
        busy,
    ));
    bits
}

/// NRZ 2-FSK: a 1 bit is the lower tone, a 0 bit the higher one.
pub fn modulate_iq(
    bits: &[u8],
    sample_rate: f64,
    freq_offset_hz: f64,
    amplitude: f32,
) -> Vec<Complex<f32>> {
    let spb = sample_rate / BAUD;
    let mut out = Vec::with_capacity((bits.len() as f64 * spb) as usize + 1);
    let mut phase: f64 = 0.0;
    let mut emitted: usize = 0;
    for (i, &bit) in bits.iter().enumerate() {
        let freq = freq_offset_hz
            + if bit & 1 == 1 {
                -DEVIATION_HZ
            } else {
                DEVIATION_HZ
            };
        let end = (((i + 1) as f64) * spb).round() as usize;
        while emitted < end {
            phase += TAU * freq / sample_rate;
            out.push(Complex::new(phase.cos() as f32, phase.sin() as f32) * amplitude);
            emitted += 1;
        }
    }
    out
}

/// A whole transmission: bit sync, then each `(address_type, datagram)`
/// frame back to back, then a few idle bits.
pub fn burst_iq(
    frames: &[(u8, Vec<u8>)],
    sample_rate: f64,
    freq_offset_hz: f64,
    amplitude: f32,
) -> Vec<Complex<f32>> {
    let mut bits = preamble_bits(40);
    for (addr, dg) in frames {
        bits.extend(frame_bits(*addr, dg, 1));
    }
    bits.extend(preamble_bits(16));
    modulate_iq(&bits, sample_rate, freq_offset_hz, amplitude)
}
