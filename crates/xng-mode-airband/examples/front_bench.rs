//! CPU cost of the multichannel front end and demods per second of capture,
//! 12 channels on the 8.33 kHz raster over 80% of the capture.
//!
//! `cargo run --release -p xng-mode-airband --example front_bench [rate_mhz...]`
use num_complex::Complex;
use std::time::Instant;
use xng_mode_airband::{modulate::Noise, AirbandMultiChannelDecoder, ChannelConfig};

fn main() {
    let rates: Vec<f64> = std::env::args().skip(1).map(|s| s.parse::<f64>().unwrap() * 1e6).collect();
    let rates = if rates.is_empty() { vec![2.4e6, 6e6, 10e6, 16e6, 20e6, 25e6, 40e6, 50e6, 80e6] } else { rates };
    let step = 25_000.0 / 3.0;
    let mut noise = Noise::new(1);
    let block: Vec<Complex<f32>> = (0..262_144).map(|_| noise.complex(1e-4)).collect();
    println!("{:>9}  {:<52} {:>10} {:>9}", "rate", "front end", "cpu/s", "x realtime");
    for fs in rates {
        let w = 0.8 * fs;
        let offsets: Vec<f64> = (0..12).map(|i| ((-w / 2.0 + w * i as f64 / 11.0) / step).round() * step).collect();
        let mut m = match AirbandMultiChannelDecoder::new(fs, &offsets, vec![ChannelConfig::default(); 12]) {
            Ok(m) => m,
            Err(e) => {
                println!("{:>6.2} MS/s  rejected: {e}", fs / 1e6);
                continue;
            }
        };
        // Warm up, then time two seconds of capture.
        m.process(&block);
        let need = (2.0 * fs) as usize;
        let t = Instant::now();
        let mut done = 0;
        while done < need {
            m.process(&block);
            done += block.len();
        }
        let cpu = t.elapsed().as_secs_f64() / (done as f64 / fs);
        println!("{:>6.2} MS/s  {:<52} {:>9.3}s {:>9.1}", fs / 1e6, m.describe_front(), cpu, 1.0 / cpu);
    }
}
