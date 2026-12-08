//! VHF DSC in white noise: a synthetic channel 70 call (M.493 sequence: dot
//! pattern, DX/RX phasing, DX/RX data), AFSK on FM (±3 kHz), plus Gaussian
//! noise. SNR is the carrier to noise ratio in a 25 kHz channel.

use num_complex::Complex;
use xng_mode_dsc::modulate::symbol_to_bits;
use xng_mode_dsc::vhf::{VhfDscDecoder, B_HZ, BAUD, Y_HZ};

const IQ_RATE: f64 = 48_000.0;
const OFFSET: f64 = 6_000.0;
/// The urgency all-ships call from `all_ships_call.wav`.
const CALL: &[i32] = &[116, 116, 110, 0, 23, 20, 1, 40, 100, 126, 90, 0, 16, 90, 0, 16, 127, 85];

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn gauss(&mut self) -> f64 {
        let (u, v) = (self.next().max(1e-300), self.next());
        (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()
    }
}

fn call_bits() -> Vec<u8> {
    let mut dx = vec![125; 6];
    dx.extend_from_slice(CALL);
    dx.extend_from_slice(&[127, 127]);
    let mut rx: Vec<i32> = (104..=111).rev().collect();
    rx.extend_from_slice(CALL);
    let mut bits: Vec<u8> = (0..20).map(|i| (i % 2 == 0) as u8).collect();
    for k in 0..dx.len() {
        symbol_to_bits(dx[k], &mut bits);
        symbol_to_bits(rx[k], &mut bits);
    }
    bits
}

/// `lead` seconds of noise, the call, then a second of noise.
fn signal(snr_db: f64, lead: f64, seed: u64) -> Vec<Complex<f32>> {
    let bits = call_bits();
    let spb = IQ_RATE / BAUD;
    let lead_n = (lead * IQ_RATE) as usize;
    let call_n = (bits.len() as f64 * spb) as usize;
    let n = lead_n + call_n + IQ_RATE as usize;
    // Noise variance per complex sample for the CNR in 25 kHz.
    let sigma = (10f64.powf(-snr_db / 10.0) * IQ_RATE / 25_000.0 / 2.0).sqrt();
    let mut rng = Rng(seed | 1);
    let (mut ph_rf, mut ph_audio) = (0f64, 0f64);
    (0..n)
        .map(|i| {
            let mut f = OFFSET;
            if i >= lead_n && i < lead_n + call_n {
                let b = bits[((i - lead_n) as f64 / spb) as usize];
                let tone = if b == 1 { Y_HZ } else { B_HZ };
                ph_audio += 2.0 * std::f64::consts::PI * tone / IQ_RATE;
                f += 3_000.0 * ph_audio.sin();
            }
            ph_rf += 2.0 * std::f64::consts::PI * f / IQ_RATE;
            let s = Complex::from_polar(1.0, ph_rf);
            let w = Complex::new(rng.gauss() * sigma, rng.gauss() * sigma);
            Complex::new((s.re + w.re) as f32, (s.im + w.im) as f32)
        })
        .collect()
}

fn decodes(iq: &[Complex<f32>]) -> usize {
    let mut d = VhfDscDecoder::new(IQ_RATE, OFFSET).unwrap();
    let mut out = Vec::new();
    for c in iq.chunks(4800) {
        out.extend(d.process(c));
    }
    out.extend(d.flush());
    for m in &out {
        assert_eq!(m.from.as_deref(), Some("002320014"), "wrong decode: {}", m.to_json());
    }
    out.len()
}

#[test]
fn vhf_call_decodes_at_8_db() {
    let ok = (0..10).filter(|&s| decodes(&signal(8.0, 0.3 + 0.01 * s as f64, s + 1)) == 1).count();
    assert!(ok >= 9, "{ok}/10 at 8 dB");
}

#[test]
fn vhf_noise_decodes_nothing() {
    // 60 s of channel noise only.
    let iq = signal(-100.0, 60.0, 7);
    assert_eq!(decodes(&iq[..(60.0 * IQ_RATE) as usize]), 0);
}

#[test]
#[ignore]
fn vhf_sweep() {
    for snr in [14.0, 10.0, 8.0, 6.0, 5.0, 4.0, 3.0, 2.0] {
        let ok = (0..20).filter(|&s| decodes(&signal(snr, 0.3 + 0.013 * s as f64, s + 11)) == 1).count();
        eprintln!("VHF DSC CNR {snr:5.1} dB (25 kHz): {ok}/20");
    }
}
