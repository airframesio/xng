//! ADS-L transmit chain: packet bytes → on-air chips → GFSK IQ.
//!
//! Used to measure the demodulator (sensitivity sweeps, loopback tests) and
//! to synthesize test captures; xng does not transmit. The chip stream
//! follows EASA ADS-L 4 SRD860 Subpart C for each band:
//!
//! - **M-band**: preamble `01`×8 and `1001`×2 as raw chips, then the sync
//!   word `72 4B`, the Packet Length byte and the packet, all Manchester
//!   coded (`1`→`01`, `0`→`10`).
//! - **O-band HDR**: preamble `10`×12, sync `2D D4`, Packet Length, packet.
//! - **O-band LDR**: preamble `10`×40, sync `B4 2B`, the fixed bytes
//!   `00 00 00 00 18 71`, the 24-byte packet and its CRC-8.
//!
//! The decode-side tests do not rely on this module alone: the corpus in
//! `tests/data` is produced by a separate Python implementation
//! (`examples/gen_corpus.py`).

use crate::demod::{bytes_to_bits, manchester, Phy, LDR_HEADER};
use crate::{crc, xxtea, XXTEA_LOOPS};
use num_complex::Complex;
use std::f64::consts::TAU;

/// Build a packet from a network header byte and descrambled ADS-L data
/// (header + payload, a multiple of 4 bytes): scramble with the zero key
/// unless the header's key index says otherwise, then append the CRC-24, or
/// the Reed-Solomon parity when the header's error control bit is set.
pub fn build_packet(net_header: u8, data: &[u8]) -> Vec<u8> {
    assert!(data.len() % 4 == 0, "ADS-L data must be whole 32-bit words");
    let mut body = vec![net_header];
    if (net_header >> 5) & 0x3 == 0 {
        let mut words: Vec<u32> = data.chunks_exact(4).map(crate::word_from_le).collect();
        xxtea::encrypt_key0(&mut words, XXTEA_LOOPS);
        for w in words {
            body.extend(w.to_le_bytes());
        }
    } else {
        body.extend(data);
    }
    if net_header & 0x80 != 0 {
        let parity = crate::fec::parity(&body);
        body.extend(parity);
    } else {
        let c = crc::calc(&body);
        body.extend([(c >> 16) as u8, (c >> 8) as u8, c as u8]);
    }
    body
}

/// The on-air chip stream of one burst carrying `packet` (network header +
/// scrambled data + CRC-24, as [`build_packet`] returns it).
pub fn chip_stream(phy: Phy, packet: &[u8]) -> Vec<u8> {
    let mut chips = Vec::new();
    match phy {
        Phy::MBand => {
            for _ in 0..8 {
                chips.extend([0, 1]);
            }
            chips.extend([1, 0, 0, 1, 1, 0, 0, 1]);
            let mut bytes = phy.sync_bytes().to_vec();
            bytes.push(packet.len() as u8);
            bytes.extend(packet);
            for bit in bytes_to_bits(&bytes) {
                chips.extend(manchester(bit));
            }
        }
        Phy::OBandHdr => {
            for _ in 0..12 {
                chips.extend([1, 0]);
            }
            let mut bytes = phy.sync_bytes().to_vec();
            bytes.push(packet.len() as u8);
            bytes.extend(packet);
            chips.extend(bytes_to_bits(&bytes));
        }
        Phy::OBandLdr => {
            for _ in 0..40 {
                chips.extend([1, 0]);
            }
            let mut bytes = phy.sync_bytes().to_vec();
            bytes.extend(LDR_HEADER);
            bytes.extend(packet);
            bytes.push(crc::crc8_ldr(packet));
            chips.extend(bytes_to_bits(&bytes));
        }
    }
    chips
}

/// GFSK-modulate a chip stream for `phy` at `sample_rate`, centered
/// `freq_offset_hz` from DC. Chip `1` is the high tone. The frequency pulse
/// is Gaussian-filtered with the band's BT product.
pub fn modulate_iq(
    phy: Phy,
    chips: &[u8],
    sample_rate: f64,
    freq_offset_hz: f64,
    amplitude: f32,
) -> Vec<Complex<f32>> {
    let spc = sample_rate / phy.chip_rate();
    let total = (chips.len() as f64 * spc).round() as usize;
    // NRZ frequency waveform at the sample rate.
    let nrz: Vec<f64> = (0..total)
        .map(|n| {
            let chip = ((n as f64 + 0.5) / spc) as usize;
            if chips[chip.min(chips.len() - 1)] != 0 {
                1.0
            } else {
                -1.0
            }
        })
        .collect();
    // Gaussian pulse-shaping filter: sigma in chips = sqrt(ln 2) / (2π·BT).
    let sigma = (2f64.ln()).sqrt() / (TAU * phy.gaussian_bt()) * spc;
    let half = (3.0 * sigma).ceil() as isize;
    let taps: Vec<f64> = (-half..=half)
        .map(|k| (-(k as f64).powi(2) / (2.0 * sigma * sigma)).exp())
        .collect();
    let norm: f64 = taps.iter().sum();
    let dev = phy.deviation_hz();
    let mut phase = 0.0f64;
    let mut out = Vec::with_capacity(total);
    for n in 0..total as isize {
        let mut f = 0.0;
        for (t, &w) in taps.iter().enumerate() {
            let idx = (n + t as isize - half).clamp(0, total as isize - 1) as usize;
            f += w * nrz[idx];
        }
        phase += TAU * (freq_offset_hz + dev * f / norm) / sample_rate;
        out.push(Complex::new(phase.cos() as f32, phase.sin() as f32) * amplitude);
    }
    out
}

/// One complete burst with `gap` samples of silence before and after.
pub fn burst_iq(
    phy: Phy,
    packet: &[u8],
    sample_rate: f64,
    freq_offset_hz: f64,
    amplitude: f32,
    gap: usize,
) -> Vec<Complex<f32>> {
    let mut iq = vec![Complex::new(0.0, 0.0); gap];
    iq.extend(modulate_iq(
        phy,
        &chip_stream(phy, packet),
        sample_rate,
        freq_offset_hz,
        amplitude,
    ));
    iq.extend(std::iter::repeat_n(Complex::new(0.0, 0.0), gap));
    iq
}

/// Small deterministic Gaussian noise source (xorshift + Box-Muller), so the
/// sensitivity tests need no RNG dependency and repeat exactly.
pub struct Noise(u64);

impl Noise {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    /// One complex sample with total power `power`.
    pub fn sample(&mut self, power: f64) -> Complex<f32> {
        let r = (-self.uniform().ln() * power).sqrt();
        let a = TAU * self.uniform();
        Complex::new((r * a.cos()) as f32, (r * a.sin()) as f32)
    }

    /// Add noise of total power `power` to every sample.
    pub fn add_to(&mut self, iq: &mut [Complex<f32>], power: f64) {
        for x in iq {
            *x += self.sample(power);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m_band_burst_length_matches_the_air_time() {
        // 16 + 8 preamble chips, then (2 sync + 1 length + 24 packet) bytes
        // Manchester coded: 456 chips = 4.56 ms at 100 kchip/s.
        let chips = chip_stream(Phy::MBand, &[0u8; 24]);
        assert_eq!(chips.len(), 24 + 27 * 16);
    }

    #[test]
    fn ldr_burst_carries_header_and_crc8() {
        let chips = chip_stream(Phy::OBandLdr, &[0u8; 24]);
        assert_eq!(chips.len(), 80 + (2 + 6 + 24 + 1) * 8);
    }

    #[test]
    fn built_packets_parse() {
        let mut data = vec![0u8; 20];
        data[0] = 2;
        let packet = build_packet(0x00, &data);
        assert_eq!(packet.len(), 24);
        let f = crate::Frame::parse(&packet).unwrap();
        assert_eq!(f.data, data);
        // Key index 3: sent in the clear.
        let clear = build_packet(0x61, &data);
        assert_eq!(&clear[1..21], &data[..]);
        assert_eq!(crate::Frame::parse(&clear).unwrap().data, data);
    }
}
