//! Decoder throughput on noise: seconds of CPU per second of signal for one
//! LE channel, from a capture at the given rate.
//!
//! cargo run --release -p xng-mode-ble5 --example cpu [capture MS/s]

use num_complex::Complex;
use xng_mode_ble5::{Ble5ChannelDecoder, Ble5Config};

fn main() {
    let msps: f64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(4.0);
    let rate = msps * 1e6;
    let mut s = 0x1234_5678_9ABC_DEF1u64;
    let mut r = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        ((s >> 40) as f32 / (1u64 << 24) as f32) - 0.5
    };
    let x: Vec<Complex<f32>> = (0..rate as usize)
        .map(|_| Complex::new(r() + r(), r() + r()) * 0.1)
        .collect();
    for (name, freq, uncoded) in [
        ("primary, coded only", 2_402e6, false),
        ("primary, coded + 1M", 2_402e6, true),
        ("secondary, coded + 1M + 2M", 2_404e6, true),
    ] {
        let cfg = Ble5Config {
            uncoded,
            ..Default::default()
        };
        let mut d = Ble5ChannelDecoder::with_config(rate, 0.0, freq, &cfg).unwrap();
        let t = std::time::Instant::now();
        let mut n = 0;
        for c in x.chunks(65_536) {
            n += d.process(c).len();
        }
        let dt = t.elapsed().as_secs_f64();
        println!(
            "{name:<28} {:.3} s CPU per second of signal, {n} false packets, coded stats {:?}",
            dt,
            d.coded_stats()
        );
    }
}
