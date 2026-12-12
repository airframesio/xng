//! Bench helper: how many synthetic ATCS bursts decode at a given SNR and
//! carrier error. `atcs_sens [trials]` prints a table over SNR (dB in the
//! 24 kHz channel) and carrier offset. The modulator is ours, so this
//! measures the demodulator against itself between versions, not against
//! real traffic.
use num_complex::Complex;
use xng_mode_atcs::modulate::burst_iq;
use xng_mode_atcs::{AtcsChannelDecoder, CHANNEL_RATE};

struct Rng(u64);
impl Rng {
    fn uniform(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    }
    fn gauss(&mut self) -> Complex<f32> {
        let r = (-2.0 * self.uniform().ln()).sqrt();
        let a = std::f32::consts::TAU * self.uniform();
        Complex::new(r * a.cos(), r * a.sin())
    }
}

fn main() {
    let trials: usize = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(200);
    // A 13-octet code line indication, the commonest message on the air.
    let ud = xng_mode_atcs::app::encode_code_line(
        12,
        xng_mode_atcs::Label::from_octets(0x12, 0x8B),
        &[0x21, 0x20, 0x00, 0x00],
        8,
    );
    let mut dg = vec![0x68, 0x00, 0x24, 0x00, 0xEA];
    dg.extend([0x28, 0xA2, 0xA1, 0x56, 0x75]);
    dg.extend([0x78, 0xA2, 0x67, 0x5A, 0x38, 0xA2, 0xA2]);
    dg.push(0);
    dg.extend(ud);
    let offsets = [0.0, 900.0, 1800.0, 2700.0];
    println!("snr_db {}", offsets.map(|o| format!("{o:>6}Hz")).join(" "));
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for snr in [20.0f32, 14.0, 12.0, 10.0, 9.0, 8.0, 7.0] {
        let mut row = format!("{snr:>6}");
        for &off in &offsets {
            let sigma = (10f32.powf(-snr / 10.0) / 2.0).sqrt();
            let mut good = 0;
            for _ in 0..trials {
                let mut iq = vec![Complex::new(0.0, 0.0); 400];
                iq.extend(burst_iq(&[(0x23, dg.clone())], CHANNEL_RATE, off, 1.0));
                iq.extend(vec![Complex::new(0.0, 0.0); 200]);
                for x in iq.iter_mut() {
                    *x += rng.gauss() * sigma;
                }
                let mut dec = AtcsChannelDecoder::new(CHANNEL_RATE, 0.0).unwrap();
                if dec.process(&iq).iter().any(|d| d.is_message()) {
                    good += 1;
                }
            }
            row.push_str(&format!(" {:>7}%", 100 * good / trials));
        }
        println!("{row}");
    }
}
