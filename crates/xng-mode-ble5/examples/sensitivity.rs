//! Packet success rate against SNR for each PHY, from the crate's own
//! modulator through white noise. SNR is quoted as Es/N0 (per GFSK symbol).
//!
//! cargo run --release -p xng-mode-ble5 --example sensitivity [packets]

use num_complex::Complex;
use xng_mode_ble5::ll::{self, Phy};
use xng_mode_ble5::pdu::ExtPayload;
use xng_mode_ble5::{modulate, Ble5ChannelDecoder, Ble5Config};

const RATE: f64 = 4e6;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn gauss(&mut self) -> f64 {
        let u = self.next().max(1e-12);
        (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * self.next()).cos()
    }
}

fn main() {
    let n: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(100);
    let ch = 20u8;
    println!("Es/N0 dB   S=8     S=2     1M      2M     ({n} packets each, 37-byte payload)");
    let list: Vec<i32> = match std::env::var("ESN0") {
        Ok(v) => v.split(',').map(|x| x.parse().unwrap()).collect(),
        _ => vec![-6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 6, 8, 10, 12, 14, 16],
    };
    for esn0 in list {
        let mut row = format!("{esn0:>6}  ");
        for phy in [Phy::CodedS8, Phy::CodedS2, Phy::Le1M, Phy::Le2M] {
            let sps = if phy == Phy::Le2M { 2.0 } else { 4.0 };
            // Noise variance per sample for unit signal power.
            let sigma = (sps * 10f64.powf(-esn0 as f64 / 10.0) / 2.0).sqrt();
            let mut rng = Rng(0xC0FFEE ^ ((esn0 + 100) as u64) << 8 ^ phy as u64);
            let mut ok = 0;
            let freq = ll::channel_freq_hz(ch).unwrap() as f64;
            let mut dec =
                Ble5ChannelDecoder::with_config(RATE, 0.0, freq, &Ble5Config::default()).unwrap();
            for k in 0..n {
                let e = ExtPayload {
                    adv_a: Some([0xC0, 1, 2, 3, (k >> 8) as u8, k as u8]),
                    adv_data: (0..26).map(|i| (i as u64 * 7 + k) as u8).collect(),
                    ..Default::default()
                };
                let mut sig = modulate::modulate_adv(&e.to_pdu(true, false), phy, ch, RATE);
                modulate::frequency_shift(&mut sig, (k as f64 * 37e3) % 200e3 - 100e3, RATE);
                let mut x = vec![Complex::new(0.0f32, 0.0); 3000];
                x.extend(sig);
                x.extend(vec![Complex::new(0.0f32, 0.0); 3000]);
                for s in &mut x {
                    *s += Complex::new((sigma * rng.gauss()) as f32, (sigma * rng.gauss()) as f32);
                }
                let mut r = dec.process(&x);
                r.extend(dec.flush());
                if r.iter().any(|r| r.ext.as_ref() == Some(&e)) {
                    ok += 1;
                }
            }
            row += &format!("{:>5.0}%  ", 100.0 * ok as f64 / n as f64);
            if phy == Phy::CodedS8 && std::env::var("STATS").is_ok() {
                row += &format!("{:?} ", dec.coded_stats());
            }
        }
        println!("{row}");
    }
}
