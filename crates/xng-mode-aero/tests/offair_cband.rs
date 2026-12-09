//! Off-air validation of the C-band burst path: JAERO's two real 1200 bps
//! T-channel burst recordings (MIT, see tests/data/README.md) must decode
//! through audio → DDC → burst gate → CFO → discriminator → UW (inverted
//! by the C-band LNB) → deinterleave → Viterbi → descramble → SU
//! reassembly across two bursts → ACARS.
//!
//! Before these fixtures the burst path decoded nothing off air: the gate
//! fired on noise and cut bursts at 4 s, the UW hunt ignored the LNB's
//! spectrum inversion, a neighbouring signal (here the audio's mirror
//! image) pulled the CFO estimate, and the Viterbi used the coded pair
//! order the P channel had already found to be wrong. Loopback tests
//! could not see any of these.

use num_complex::Complex;
use xng_mode_aero::{AeroBurstDecoder, AeroChannel};

fn load(name: &str, scale: f32, noise_sigma: f32, seed: u64) -> Vec<Complex<f32>> {
    let raw = std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR")))
        .expect("fixture present");
    // Small LCG + Box-Muller: deterministic noise without a dev-dependency.
    let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let mut uniform = move || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((state >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    };
    raw.chunks_exact(2)
        .map(|b| {
            let x = i16::from_le_bytes([b[0], b[1]]) as f32 * scale;
            let n = if noise_sigma > 0.0 {
                let (u1, u2) = (uniform(), uniform());
                ((-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()) as f32 * noise_sigma
            } else {
                0.0
            };
            Complex::new((x + n) / 32768.0, 0.0)
        })
        .collect()
}

/// (tail, label, text prefix) of every CRC-valid ACARS message decoded.
fn decode(samples: &[Complex<f32>], center_hz: f64) -> Vec<(String, String, String)> {
    let mut dec = AeroBurstDecoder::new(48_000.0, center_hz).unwrap();
    let mut out = Vec::new();
    let mut feed = |events: Vec<xng_mode_aero::AeroEvent>| {
        for e in events {
            assert_eq!(e.channel, AeroChannel::TChannel, "these recordings hold T bursts only");
            if let Some(b) = &e.acars {
                if b.crc_ok {
                    let text: String = b.core.text.chars().take(24).collect();
                    out.push((b.core.tail.clone().unwrap_or_default(), b.core.label.clone(), text));
                }
            }
        }
    };
    for chunk in samples.chunks(4_800) {
        feed(dec.process(chunk));
    }
    feed(dec.process(&vec![Complex::new(0.0, 0.0); 48_000]));
    out
}

#[test]
fn decodes_real_1200bps_burst_recordings() {
    let a = decode(&load("1200bps_burst1.i16", 1.0, 0.0, 0), 1_850.0);
    assert_eq!(
        a,
        vec![("C-GGTS".to_string(), "B6".to_string(), "/YQXE2YA.ADS.C-GGTS07224".to_string())]
    );
    let b = decode(&load("1200bps_burst2.i16", 1.0, 0.0, 0), 2_086.0);
    assert_eq!(b.len(), 1, "{b:?}");
    assert_eq!(b[0].1, "H1");
    assert!(b[0].2.starts_with("#M1B/B6 YQXE2YA.ADS."), "{b:?}");
}

/// Noise margin gate: the recording scaled by 0.25 plus white noise of
/// σ = 1000 (s16 units), three seeds per file. On 2026-12-09 every run
/// decoded (σ 1500: 4 of 6, σ 2000: none); one message needs both bursts.
#[test]
fn real_1200bps_bursts_survive_added_noise() {
    let mut ok = 0;
    for seed in 1..=3 {
        ok += decode(&load("1200bps_burst1.i16", 0.25, 1000.0, seed), 1_850.0).len();
        ok += decode(&load("1200bps_burst2.i16", 0.25, 1000.0, seed), 2_086.0).len();
    }
    assert!(ok >= 6, "only {ok} of 6 noisy runs decoded");
}
