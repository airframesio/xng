//! Decode threshold in white noise for both generations. Run with
//! `cargo test -p xng-mode-sarsat --release --test awgn -- --ignored --nocapture`
//! to print the sweep; the non-ignored tests pin a margin.

use num_complex::Complex;
use xng_mode_sarsat::{modulate::burst_iq, sgb, SarsatChannelDecoder, CHANNEL_RATE};

/// Deterministic Gaussian noise (xorshift + Box-Muller).
struct Noise(u64);
impl Noise {
    fn uni(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }
    fn gauss(&mut self) -> Complex<f32> {
        let r = (-2.0 * self.uni().ln()).sqrt();
        let t = 2.0 * std::f64::consts::PI * self.uni();
        Complex::new((r * t.cos()) as f32, (r * t.sin()) as f32) * std::f32::consts::FRAC_1_SQRT_2
    }
}

/// Add noise so the signal-to-noise ratio over the full sample rate is `snr_db`.
fn add_noise(sig: &[Complex<f32>], snr_db: f64, pad: usize, seed: u64) -> Vec<Complex<f32>> {
    let p: f64 = sig.iter().map(|v| v.norm_sqr() as f64).sum::<f64>() / sig.len() as f64;
    let sigma = (p / 10f64.powf(snr_db / 10.0)).sqrt() as f32;
    let mut n = Noise(seed | 1);
    let mut out: Vec<Complex<f32>> = (0..pad).map(|_| n.gauss() * sigma).collect();
    out.extend(sig.iter().map(|v| v + n.gauss() * sigma));
    out.extend((0..pad).map(|_| n.gauss() * sigma));
    out
}

const SGB_MSG: &str = "00E608F4C986196188A047C000000000000FFFC0100C1A00960";

fn sgb_message() -> Vec<u8> {
    let mut bits: Vec<u8> = SGB_MSG
        .chars()
        .flat_map(|c| {
            let d = c.to_digit(16).unwrap() as u8;
            (0..4).rev().map(move |k| (d >> k) & 1)
        })
        .collect();
    bits.truncate(202);
    let par = xng_mode_sarsat::fec::sgb_parity(&bits);
    bits.extend(par);
    bits
}

fn sgb_decodes(snr_db: f64, seed: u64) -> bool {
    let sig = sgb::modulate(&sgb_message(), false, 1_234.0);
    let iq = add_noise(&sig, snr_db, 40_000, seed);
    let mut dec = SarsatChannelDecoder::new(sgb::SGB_RATE, 0.0).unwrap();
    dec.enable_second_generation().unwrap();
    let mut got = Vec::new();
    for c in iq.chunks(8192) {
        got.extend(dec.process(c));
    }
    got.extend(dec.process(&vec![Complex::new(0.0, 0.0); 100_000]));
    got.iter().filter_map(|f| f.as_second()).any(|f| f.beacon.hex_id == "9934039823D000000000000")
}

fn fgb_decodes(snr_db: f64, seed: u64) -> bool {
    let hex = "A3E7B10016150D364D8B3689C09437";
    let sig = burst_iq(hex, CHANNEL_RATE, 0.0, 0.6);
    // Residual carrier offset, as off-air.
    let sig: Vec<Complex<f32>> = sig
        .iter()
        .enumerate()
        .map(|(n, v)| v * Complex::from_polar(1.0, (2.0 * std::f64::consts::PI * 180.0 * n as f64 / CHANNEL_RATE) as f32))
        .collect();
    let iq = add_noise(&sig, snr_db, 4_000, seed);
    let mut dec = SarsatChannelDecoder::new(CHANNEL_RATE, 0.0).unwrap();
    let mut got = Vec::new();
    for c in iq.chunks(1024) {
        got.extend(dec.process(c));
    }
    got.extend(dec.process(&vec![Complex::new(0.0, 0.0); 8_000]));
    got.iter().filter_map(|f| f.as_first()).any(|f| f.hex == hex)
}

#[test]
fn sgb_decodes_well_below_zero_db() {
    // SNR over the 153.6 kHz channel; the despreading gain does the rest.
    for seed in 1..=3 {
        assert!(sgb_decodes(-12.0, seed), "seed {seed}");
    }
}

#[test]
fn fgb_decodes_at_low_snr() {
    // SNR over the 8 kHz channel, with a 180 Hz carrier offset.
    for seed in 1..=3 {
        assert!(fgb_decodes(0.0, seed), "seed {seed}");
    }
}

#[test]
#[ignore]
fn sweep() {
    for snr in [-6.0, -9.0, -12.0, -14.0, -16.0, -18.0, -20.0, -22.0] {
        let n = (1..=10).filter(|&s| sgb_decodes(snr, s)).count();
        println!("SGB  SNR {snr:6.1} dB (153.6 kHz): {n}/10");
    }
    for snr in [6.0, 4.0, 2.0, 0.0, -1.0, -2.0, -3.0, -4.0] {
        let n = (1..=10).filter(|&s| fgb_decodes(snr, s)).count();
        println!("FGB  SNR {snr:6.1} dB (8 kHz): {n}/10");
    }
}

/// Channel noise must not produce a beacon (two minutes here; the ignored
/// sweep below runs ten).
#[test]
fn noise_only_has_no_false_decodes() {
    assert_eq!(noise_decodes(120, 0x9E37_79B9_7F4A_7C15), 0);
}

#[test]
#[ignore]
fn noise_ten_minutes() {
    let got = noise_decodes(600, 0x2545_F491_4F6C_DD1D);
    println!("false decodes in 10 min of noise: {got}");
    assert_eq!(got, 0);
}

fn noise_decodes(seconds: usize, seed: u64) -> usize {
    let mut n = Noise(seed);
    let mut dec = SarsatChannelDecoder::new(CHANNEL_RATE, 0.0).unwrap();
    let mut got = 0;
    for _ in 0..(seconds * 8) {
        let block: Vec<Complex<f32>> = (0..1000).map(|_| n.gauss() * 0.1).collect();
        got += dec.process(&block).len();
    }
    got
}

