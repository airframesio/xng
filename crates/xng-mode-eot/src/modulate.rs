//! EOT/HOT waveform synthesis for self-generated demod tests.
//!
//! Builds what an EOT radio sends: the bit-sync preamble and the 74-bit packet
//! as 1200 bit/s NRZ audio FSK (1200 Hz mark = 1, 1800 Hz space = 0, see
//! [`crate::demod`]), then narrowband FM of that audio. The tone frequencies
//! and rate are the published ones (PyEOT); the FM deviation is a modulator
//! choice. This validates only that the demod inverts this modulation: the
//! off-air check is the PyEOT recording (`examples/eot_wav.rs`, xng-corpus
//! `iq/eot/`). Tests using this path are named `*_synth_iq`.

use crate::demod::{BAUD, MARK_HZ, SPACE_HZ};
use num_complex::Complex;
use std::f64::consts::TAU;

/// Peak FM deviation used by the modulator, Hz (narrowband 12.5 kHz channel).
pub const DEVIATION_HZ: f64 = 3_000.0;

/// Continuous-phase AFSK audio for `bits` at `rate`, amplitude 1.
pub fn afsk_audio(bits: &[u8], rate: f64) -> Vec<f32> {
    let spb = rate / BAUD;
    let mut out = Vec::with_capacity((bits.len() as f64 * spb) as usize + 1);
    let mut phase = 0.0f64;
    for (i, &b) in bits.iter().enumerate() {
        let f = if b != 0 { MARK_HZ } else { SPACE_HZ };
        let end = (((i + 1) as f64) * spb).round() as usize;
        while out.len() < end {
            phase += TAU * f / rate;
            out.push(phase.sin() as f32);
        }
    }
    out
}

/// The bits of one burst: 24 bits of alternating bit sync ending `...101010`,
/// then the packet (frame sync + data + check), then a few idle bits.
pub fn burst_bits(packet_bits: &[u8]) -> Vec<u8> {
    let mut bits: Vec<u8> = (0..24).map(|i| ((i + 1) % 2) as u8).collect();
    bits.extend_from_slice(packet_bits);
    bits.extend(std::iter::repeat_n(1u8, 8));
    bits
}

/// The bits of one HOT -> EOT command burst: 456 bits of alternating bit
/// sync, the frame sync and the three blocks ([`crate::hot::frame_bits`]),
/// then a few idle bits.
pub fn hot_burst_bits(unit_addr: u32, command: u8) -> Vec<u8> {
    let mut bits: Vec<u8> = (0..456).map(|i| ((i + 1) % 2) as u8).collect();
    bits.extend(crate::hot::frame_bits(unit_addr, command));
    bits.extend(std::iter::repeat_n(1u8, 8));
    bits
}

/// Narrowband FM IQ of `audio` (amplitude <= 1) at `rate`, centred
/// `freq_offset_hz` from the capture centre.
pub fn fm_modulate(
    audio: &[f32],
    rate: f64,
    freq_offset_hz: f64,
    amplitude: f32,
) -> Vec<Complex<f32>> {
    let mut phase = 0.0f64;
    audio
        .iter()
        .map(|&a| {
            phase += TAU * (freq_offset_hz + DEVIATION_HZ * a as f64) / rate;
            phase %= TAU;
            Complex::new(phase.cos() as f32, phase.sin() as f32) * amplitude
        })
        .collect()
}

/// Full burst IQ for one 74-bit packet.
pub fn burst_iq(
    packet_bits: &[u8],
    sample_rate: f64,
    freq_offset_hz: f64,
    amplitude: f32,
) -> Vec<Complex<f32>> {
    let audio = afsk_audio(&burst_bits(packet_bits), sample_rate);
    fm_modulate(&audio, sample_rate, freq_offset_hz, amplitude)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_has_one_bit_per_twenty_samples_at_24k() {
        assert_eq!(afsk_audio(&[1, 0, 1, 0], 24_000.0).len(), 80);
    }

    #[test]
    fn burst_ends_preamble_in_hunt_tail() {
        let b = burst_bits(&[1; 74]);
        assert_eq!(&b[18..24], &crate::frame::BIT_SYNC_TAIL);
    }
}
