//! Demodulator behaviour on synthesized bursts: sensitivity floors, carrier
//! error, bit repair and silence on noise.
//!
//! The bursts come from the crate's own transmit chain
//! ([`xng_mode_adsl::modulate`]); the independently generated captures are
//! covered by `tests/corpus.rs`. What is pinned here is how well the
//! receiver does, so a change that costs sensitivity fails CI.

use xng_mode_adsl::modulate::{build_packet, burst_iq, Noise};
use xng_mode_adsl::{AdslChannelDecoder, Phy};

const PHYS: [Phy; 3] = [Phy::MBand, Phy::OBandLdr, Phy::OBandHdr];

fn packet() -> Vec<u8> {
    let mut data: Vec<u8> = (0..20u8)
        .map(|i| i.wrapping_mul(37).wrapping_add(11))
        .collect();
    data[0] = 2;
    build_packet(0x00, &data)
}

/// Noise power for a wanted Eb/N0 at amplitude `amp`, sample rate `fs`.
fn noise_power(phy: Phy, fs: f64, amp: f32, ebn0_db: f64) -> f64 {
    let snr = 10f64.powf(ebn0_db / 10.0) / (fs / phy.chip_rate() * phy.chips_per_bit() as f64);
    (amp as f64).powi(2) / snr
}

/// Decode `bursts` noisy bursts; returns (packets recovered, bits repaired).
fn run(phy: Phy, ebn0_db: f64, bursts: usize, seed: u64) -> (usize, u32) {
    let fs = phy.channel_rate() * 2.0;
    let amp = 0.25;
    let pkt = packet();
    let np = noise_power(phy, fs, amp, ebn0_db);
    let mut noise = Noise::new(seed);
    let mut dec = AdslChannelDecoder::with_phys(fs, 0.0, &[phy]).unwrap();
    let (mut ok, mut repaired) = (0, 0);
    for i in 0..bursts {
        let offset = ((i % 7) as f64 / 3.0 - 1.0) * phy.deviation_hz() * 0.3;
        let mut iq = burst_iq(phy, &pkt, fs, offset, amp, 500 + (i * 37) % 200);
        noise.add_to(&mut iq, np);
        for f in dec.process(&iq) {
            // Whatever comes out must be the packet that went in: a repair
            // that produced a different CRC-valid packet would be a failure.
            assert_eq!(f.wire_bytes, pkt, "{phy:?}: wrong packet emitted");
            ok += 1;
            repaired += f.corrected_bits;
        }
    }
    (ok, repaired)
}

#[test]
fn clean_bursts_decode_on_every_band() {
    for phy in PHYS {
        let (ok, repaired) = run(phy, 30.0, 20, 1);
        assert_eq!(ok, 20, "{phy:?}");
        assert_eq!(repaired, 0, "{phy:?}: clean bursts need no repair");
    }
}

#[test]
fn sensitivity_floors() {
    // Packet success rate at a fixed Eb/N0 with carrier error up to 30 % of
    // the deviation. Measured when written: M 100 % at 11 dB, LDR 95 % at
    // 11 dB, HDR 98 % at 12 dB. The floors leave room for seed-to-seed
    // spread, not for a regression of a decibel.
    for (phy, ebn0_db, floor) in [
        (Phy::MBand, 11.0, 0.93),
        (Phy::OBandLdr, 11.0, 0.86),
        (Phy::OBandHdr, 12.0, 0.90),
    ] {
        let n = 150;
        let (ok, _) = run(phy, ebn0_db, n, 0x5EED);
        let rate = ok as f64 / n as f64;
        assert!(
            rate >= floor,
            "{phy:?} at {ebn0_db} dB: {:.1}% < {:.0}%",
            rate * 100.0,
            floor * 100.0
        );
    }
}

#[test]
fn weak_bursts_are_repaired_not_invented() {
    // Near the threshold some packets only pass after bit repair; `run`
    // asserts every one of them is still the transmitted packet.
    let (ok, repaired) = run(Phy::MBand, 9.5, 200, 7);
    assert!(ok > 60, "M-band at 9.5 dB: {ok}/200");
    assert!(
        repaired > 0,
        "expected some repaired packets near threshold"
    );
}

#[test]
fn large_carrier_error_and_inverted_spectrum() {
    let pkt = packet();
    // ±20 kHz is about 23 ppm at 868 MHz, more than a decent crystal drifts.
    for (phy, offset) in [
        (Phy::MBand, 20_000.0),
        (Phy::MBand, -20_000.0),
        (Phy::OBandHdr, 20_000.0),
        (Phy::OBandHdr, -20_000.0),
        (Phy::OBandLdr, 5_000.0),
        (Phy::OBandLdr, -5_000.0),
    ] {
        let fs = phy.channel_rate() * 2.0;
        let mut dec = AdslChannelDecoder::with_phys(fs, 0.0, &[phy]).unwrap();
        let mut iq = burst_iq(phy, &pkt, fs, offset, 0.25, 800);
        Noise::new(3).add_to(&mut iq, noise_power(phy, fs, 0.25, 20.0));
        let got = dec.process(&iq);
        assert_eq!(got.len(), 1, "{phy:?} at {offset} Hz");
        let err = (got[0].freq_offset_hz as f64 - offset).abs();
        assert!(
            err < phy.deviation_hz() * 0.1,
            "{phy:?}: measured {} Hz",
            got[0].freq_offset_hz
        );

        // The same burst with I and Q swapped (inverted spectrum).
        let mut dec = AdslChannelDecoder::with_phys(fs, 0.0, &[phy]).unwrap();
        let swapped: Vec<_> = iq
            .iter()
            .map(|x| num_complex::Complex::new(x.im, x.re))
            .collect();
        assert_eq!(
            dec.process(&swapped).len(),
            1,
            "{phy:?} inverted at {offset} Hz"
        );
    }
}

#[test]
fn noise_alone_decodes_nothing() {
    // Two seconds of channel noise per band. A sync hit on noise is common;
    // a CRC-24 pass on one must not happen here.
    for phy in PHYS {
        let fs = phy.channel_rate() * 2.0;
        let mut dec = AdslChannelDecoder::with_phys(fs, 0.0, &[phy]).unwrap();
        let mut noise = Noise::new(0xADC1 + phy as u64);
        let mut block = vec![num_complex::Complex::new(0.0f32, 0.0); 65_536];
        let blocks = (2.0 * fs / block.len() as f64) as usize;
        for _ in 0..blocks {
            block.fill(num_complex::Complex::new(0.0, 0.0));
            noise.add_to(&mut block, 0.01);
            assert!(
                dec.process(&block).is_empty(),
                "{phy:?}: packet out of noise"
            );
        }
    }
}

#[test]
fn back_to_back_bursts_all_decode() {
    // Bursts 1 ms apart, alternating the two packet sizes.
    let traffic = packet();
    let mut status_data = vec![0u8; 12];
    status_data[0] = 3;
    let status = build_packet(0x01, &status_data);
    for phy in [Phy::MBand, Phy::OBandHdr] {
        let fs = phy.channel_rate() * 2.0;
        let gap = (fs * 0.0005) as usize;
        let mut iq = Vec::new();
        for i in 0..10 {
            let pkt = if i % 2 == 0 { &traffic } else { &status };
            iq.extend(burst_iq(phy, pkt, fs, 0.0, 0.25, gap));
        }
        Noise::new(11).add_to(&mut iq, noise_power(phy, fs, 0.25, 22.0));
        let mut dec = AdslChannelDecoder::with_phys(fs, 0.0, &[phy]).unwrap();
        let got = dec.process(&iq);
        assert_eq!(got.len(), 10, "{phy:?}");
        assert_eq!(
            got.iter().filter(|f| f.wire_bytes.len() == 16).count(),
            5,
            "{phy:?}"
        );
    }
}

#[test]
fn reed_solomon_packets_decode_and_correct_byte_errors() {
    // A 64-byte payload with Reed-Solomon parity (Issue 2 long packet), at
    // an Eb/N0 where a 97-byte CRC packet would mostly be lost.
    let mut data: Vec<u8> = (0..64u8)
        .map(|i| i.wrapping_mul(29).wrapping_add(3))
        .collect();
    data[0] = 4;
    let pkt = build_packet(0x81, &data);
    assert_eq!(pkt.len(), 97);
    for (phy, ebn0, floor) in [(Phy::MBand, 9.0, 36), (Phy::OBandHdr, 10.0, 36)] {
        let fs = phy.channel_rate() * 2.0;
        let amp = 0.25;
        let np = noise_power(phy, fs, amp, ebn0);
        let mut noise = Noise::new(97);
        let mut dec = AdslChannelDecoder::with_phys(fs, 0.0, &[phy]).unwrap();
        let (mut ok, mut fixed) = (0, 0);
        for i in 0..40 {
            let mut iq = burst_iq(phy, &pkt, fs, 0.0, amp, 500 + (i * 37) % 200);
            noise.add_to(&mut iq, np);
            for f in dec.process(&iq) {
                assert_eq!(f.wire_bytes, pkt, "{phy:?}: wrong packet emitted");
                ok += 1;
                fixed += f.corrected_bits;
            }
        }
        assert!(ok >= floor, "{phy:?}: {ok}/40 Reed-Solomon packets");
        assert!(fixed > 0, "{phy:?}: no byte errors met at {ebn0} dB");
    }
}
