//! Synthetic sensitivity sweep: share of wayside bursts decoded against
//! signal to noise ratio (noise measured in the symbol rate bandwidth).
//! Our own modulator, so this ranks changes to the decoder; it is not a
//! measurement of real radios.
//!
//! `cargo run --release -p xng-mode-itc --example itc_sens`

use num_complex::Complex;
use xng_mode_itc::link::burst_bits;
use xng_mode_itc::modulate::modulate_iq;
use xng_mode_itc::{ItcChannelDecoder, CHANNEL_RATE};

fn main() {
    let payload = [
        0xaa, 0x62, 0xaf, 0x9a, 0x59, 0x82, 0x07, 0x07, 0x7d, 0xef, 0x00,
    ];
    let mut seed = 99u64;
    let mut uni = move || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((seed >> 40) as f32 / (1u64 << 24) as f32) - 0.5
    };
    for (name, symbol_rate) in [("HR", 8000.0f64), ("FR", 16000.0)] {
        for snr_db in [4.0f32, 6.0, 8.0, 10.0, 12.0, 14.0] {
            let burst = modulate_iq(
                &burst_bits(0x33, &payload, [1, 2, 3, 4]),
                symbol_rate,
                CHANNEL_RATE,
                300.0,
                0.5,
            );
            let power: f32 =
                burst.iter().map(|x| x.norm_sqr()).sum::<f32>() / burst.len() as f32 * 1.15;
            // Noise power in the symbol rate bandwidth = power / snr.
            let n0_band = power / 10f32.powf(snr_db / 10.0);
            let sigma = (n0_band * (CHANNEL_RATE / symbol_rate) as f32 / 2.0).sqrt();
            let trials = 300;
            let mut iq = Vec::new();
            for _ in 0..trials {
                iq.extend(std::iter::repeat(Complex::new(0.0, 0.0)).take(700));
                iq.extend_from_slice(&burst);
            }
            iq.extend(std::iter::repeat(Complex::new(0.0, 0.0)).take(700));
            for x in &mut iq {
                let re: f32 = (0..12).map(|_| uni()).sum();
                let im: f32 = (0..12).map(|_| uni()).sum();
                *x += Complex::new(re, im) * sigma;
            }
            let mut dec = ItcChannelDecoder::new(CHANNEL_RATE, 0.0).unwrap();
            let good: Vec<_> = iq
                .chunks(8192)
                .flat_map(|c| dec.process(c))
                .filter(|d| d.crc_ok() && d.rate == name)
                .collect();
            // Every burst here carries the same message, so failed ones
            // can be added together; count those apart.
            let alone = good.iter().filter(|d| d.burst.combined == 0).count();
            println!(
                "{name} {snr_db:>4} dB: {alone}/{trials} on their own, {} more by adding repeats",
                good.len() - alone
            );
        }
    }
}
