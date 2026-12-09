//! Spec-faithful LE transmitter for loopback tests and test-signal
//! generation: packet assembly for LE 1M, LE 2M and LE Coded (Core
//! Specification Vol 6 Part B 2.1, 2.2, 3) and GFSK (BT = 0.5, h = 0.5).

use crate::ll::{self, Phy};
use num_complex::Complex;

/// The 80-symbol LE Coded preamble: ten repetitions of `00111100`.
pub fn coded_preamble() -> Vec<u8> {
    [0u8, 0, 1, 1, 1, 1, 0, 0].repeat(10)
}

/// Pattern mapper: at S=8 each coded bit becomes four symbols.
pub fn pattern_map(coded: &[u8], s8: bool) -> Vec<u8> {
    if !s8 {
        return coded.to_vec();
    }
    coded
        .iter()
        .flat_map(|&b| if b == 1 { [1, 1, 0, 0] } else { [0, 0, 1, 1] })
        .collect()
}

/// FEC block 1 as symbols: access address, coding indicator and TERM1,
/// always at S=8.
pub fn coded_block1(access_address: u32, s8: bool) -> Vec<u8> {
    let mut bits = ll::bytes_to_bits(&access_address.to_le_bytes());
    // CI: 00 = S=8, 01 = S=2, least significant bit first.
    bits.extend([(!s8) as u8, 0]);
    bits.extend([0, 0, 0]);
    let mut st = 0;
    pattern_map(&ll::fec_encode(&bits, &mut st), true)
}

/// The on-air symbols (one bit per GFSK symbol) of a packet carrying `pdu`
/// (header + payload) on link-layer channel `channel`.
pub fn packet_symbols(
    pdu: &[u8],
    phy: Phy,
    channel: u8,
    access_address: u32,
    crc_init: u32,
) -> Vec<u8> {
    let mut body = pdu.to_vec();
    body.extend(ll::crc_to_air(ll::crc24(crc_init, pdu)));
    ll::whiten(channel, &mut body);
    let aa = ll::bytes_to_bits(&access_address.to_le_bytes());
    match phy {
        Phy::Le1M | Phy::Le2M => {
            let n = if phy == Phy::Le1M { 8 } else { 16 };
            // The preamble alternates, starting with the access address's
            // first bit.
            let mut out: Vec<u8> = (0..n).map(|i| aa[0] ^ (i as u8 & 1)).collect();
            out.extend(&aa);
            out.extend(ll::bytes_to_bits(&body));
            out
        }
        Phy::CodedS2 | Phy::CodedS8 => {
            let s8 = phy == Phy::CodedS8;
            let mut out = coded_preamble();
            out.extend(coded_block1(access_address, s8));
            let mut bits = ll::bytes_to_bits(&body);
            bits.extend([0, 0, 0]);
            let mut st = 0;
            out.extend(pattern_map(&ll::fec_encode(&bits, &mut st), s8));
            out
        }
    }
}

/// Gaussian-filtered frequency trajectory (±1 full deviation) for `symbols`
/// at `sps` samples per symbol; symbol k occupies samples k·sps..(k+1)·sps.
pub fn gfsk_frequency(symbols: &[u8], sps: usize, bt: f64) -> Vec<f32> {
    let sigma = (2f64.ln()).sqrt() / (2.0 * std::f64::consts::PI * bt) * sps as f64;
    let half = 2 * sps as isize;
    let taps: Vec<f64> = (-half..=half)
        .map(|i| (-(i as f64).powi(2) / (2.0 * sigma * sigma)).exp())
        .collect();
    let norm: f64 = taps.iter().sum();
    let n = symbols.len() * sps;
    let nrz = |i: isize| -> f64 {
        if i < 0 || i as usize >= n {
            0.0
        } else if symbols[i as usize / sps] == 1 {
            1.0
        } else {
            -1.0
        }
    };
    (0..n as isize)
        .map(|i| {
            let acc: f64 = taps
                .iter()
                .enumerate()
                .map(|(k, t)| t * nrz(i + k as isize - half))
                .sum();
            (acc / norm) as f32
        })
        .collect()
}

/// GFSK-modulate `symbols` (BT 0.5) with modulation index `h`. Unit
/// amplitude, a one is the positive frequency deviation.
pub fn gfsk(symbols: &[u8], sps: usize, h: f64) -> Vec<Complex<f32>> {
    let f = gfsk_frequency(symbols, sps, 0.5);
    let step = std::f64::consts::PI * h / sps as f64;
    let mut phase = 0f64;
    f.iter()
        .map(|&v| {
            let s = Complex::new(phase.cos() as f32, phase.sin() as f32);
            phase += step * v as f64;
            s
        })
        .collect()
}

/// Baseband IQ of an advertising packet at `rate_hz` (an integer number of
/// samples per symbol for the PHY).
pub fn modulate_adv(pdu: &[u8], phy: Phy, channel: u8, rate_hz: f64) -> Vec<Complex<f32>> {
    let symbol_rate = if phy == Phy::Le2M { 2e6 } else { 1e6 };
    let sps = (rate_hz / symbol_rate).round() as usize;
    let sym = packet_symbols(pdu, phy, channel, ll::ADV_ACCESS_ADDRESS, ll::ADV_CRC_INIT);
    gfsk(&sym, sps, 0.5)
}

/// Shift a signal by `hz` (carrier offset).
pub fn frequency_shift(x: &mut [Complex<f32>], hz: f64, rate_hz: f64) {
    let w = 2.0 * std::f64::consts::PI * hz / rate_hz;
    for (i, s) in x.iter_mut().enumerate() {
        let p = w * i as f64;
        *s *= Complex::new(p.cos() as f32, p.sin() as f32);
    }
}

/// Resample by `1 + ppm·1e-6` (transmitter symbol clock error), linear
/// interpolation.
pub fn clock_offset(x: &[Complex<f32>], ppm: f64) -> Vec<Complex<f32>> {
    let ratio = 1.0 + ppm * 1e-6;
    let n = (x.len() as f64 / ratio) as usize;
    (0..n.saturating_sub(1))
        .map(|i| {
            let t = i as f64 * ratio;
            let k = t as usize;
            let fr = (t - k as f64) as f32;
            x[k] * (1.0 - fr) + x[(k + 1).min(x.len() - 1)] * fr
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coded_packet_length() {
        // 80 preamble + 296 block 1 + (pdu + crc) bits and 3 tail, coded.
        let pdu = [0x07u8, 0x03, 1, 2, 3];
        let n = (pdu.len() + 3) * 8 + 3;
        let s8 = packet_symbols(
            &pdu,
            Phy::CodedS8,
            37,
            ll::ADV_ACCESS_ADDRESS,
            ll::ADV_CRC_INIT,
        );
        assert_eq!(s8.len(), 80 + 296 + n * 8);
        let s2 = packet_symbols(
            &pdu,
            Phy::CodedS2,
            37,
            ll::ADV_ACCESS_ADDRESS,
            ll::ADV_CRC_INIT,
        );
        assert_eq!(s2.len(), 80 + 296 + n * 2);
        // Block 1 is the same up to the coding indicator.
        assert_eq!(s8[..80 + 256], s2[..80 + 256]);
        assert_ne!(s8[80 + 256..80 + 296], s2[80 + 256..80 + 296]);
    }

    #[test]
    fn uncoded_preamble_follows_access_address() {
        let s = packet_symbols(
            &[0x07, 0x00],
            Phy::Le1M,
            37,
            ll::ADV_ACCESS_ADDRESS,
            ll::ADV_CRC_INIT,
        );
        // 0x8E89BED6 starts with a zero bit (0xD6 LSB).
        assert_eq!(&s[..10], &[0, 1, 0, 1, 0, 1, 0, 1, 0, 1]);
        assert_eq!(s.len(), 8 + 32 + 5 * 8);
    }

    #[test]
    fn gfsk_deviation_is_a_quarter_of_the_symbol_rate() {
        // A long run of ones advances the phase by π/2 per symbol.
        let x = gfsk(&[1; 32], 4, 0.5);
        let d = x[80] * x[76].conj();
        assert!((d.arg() - std::f32::consts::FRAC_PI_2).abs() < 0.01);
    }
}
