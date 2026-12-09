//! Packet success rate against Eb/N0 for each ADS-L modulation.
//!
//! Modulates the same Traffic packet through [`xng_mode_adsl::modulate`],
//! adds white Gaussian noise and counts the packets the decoder recovers.
//! `bench/adsl/README.md` explains how to read the numbers.
//!
//! ```text
//! cargo run --release -p xng-mode-adsl --example adsl_sensitivity [bursts]
//! ```

use xng_mode_adsl::modulate::{build_packet, burst_iq, Noise};
use xng_mode_adsl::{AdslChannelDecoder, Phy};

fn main() {
    let bursts: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(400);
    let mut data = vec![0u8; 20];
    for (i, b) in data.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(37).wrapping_add(11);
    }
    data[0] = 2;
    let packet = build_packet(0x00, &data);

    println!("ADS-L packet success rate, {bursts} bursts per point");
    println!("{:>8}  {:>7} {:>7} {:>7}", "Eb/N0", "m", "o-ldr", "o-hdr");
    for ebn0_db in (6..=16).map(|d| d as f64) {
        print!("{ebn0_db:>6.1}dB ");
        for phy in [Phy::MBand, Phy::OBandLdr, Phy::OBandHdr] {
            let rate = sweep_point(phy, &packet, ebn0_db, bursts);
            print!(" {:>6.1}%", rate * 100.0);
        }
        println!();
    }
}

fn sweep_point(phy: Phy, packet: &[u8], ebn0_db: f64, bursts: usize) -> f64 {
    let fs = phy.channel_rate() * 2.0;
    // Eb/N0 = SNR · (fs / chip_rate) · chips_per_bit, with SNR the signal
    // power over the noise power in the full sample-rate bandwidth.
    let snr = 10f64.powf(ebn0_db / 10.0) / (fs / phy.chip_rate() * phy.chips_per_bit() as f64);
    let amp = 0.25f32;
    let noise_power = (amp as f64).powi(2) / snr;
    let mut noise = Noise::new(0x5EED + ebn0_db as u64 * 131 + phy as u64);
    let mut dec = AdslChannelDecoder::with_phys(fs, 0.0, &[phy]).unwrap();
    let mut ok = 0;
    for i in 0..bursts {
        // ±15 kHz of crystal error on M/HDR, scaled down for the narrow LDR.
        let span = phy.deviation_hz() * 0.3;
        let offset = ((i % 7) as f64 / 3.0 - 1.0) * span;
        let mut iq = burst_iq(phy, packet, fs, offset, amp, 600 + (i * 37) % 200);
        noise.add_to(&mut iq, noise_power);
        ok += dec
            .process(&iq)
            .iter()
            .filter(|f| f.wire_bytes == packet)
            .count();
    }
    ok as f64 / bursts as f64
}
