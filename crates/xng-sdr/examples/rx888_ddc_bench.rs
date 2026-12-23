//! How fast this computer converts RX-888 samples, against real time: the
//! ADC's real samples to complex baseband, at a few sample rates.
//!
//!   cargo run --release -p xng-sdr --features rx888 --example rx888_ddc_bench
//!
//! A figure well above 1x is needed: the conversion runs on one thread while
//! the decoders use the others.

use xng_sdr::rx888::{ddc::Ddc, plan};

fn main() {
    // A tone and noise-like dither, so the filters see moving data.
    let raw: Vec<i16> = (0..65_536u32)
        .map(|k| ((k as f32 * 0.37).sin() * 20_000.0) as i16 + (k.wrapping_mul(2_654_435_761) >> 22) as i16)
        .collect();
    println!("{:>12} {:>10} {:>12} {:>7} {:>10}", "sample rate", "centre", "ADC rate", "decim", "real time");
    for (rate, centre) in [(32e6, 16_000_000u64), (16e6, 12_000_000), (8e6, 10_000_000), (1e6, 10_000_000), (48e3, 8_927_000)] {
        let p = plan(rate, centre, None).expect("plan");
        let mut ddc = Ddc::new(p.decim, centre as f64 / p.adc_rate);
        let mut out = Vec::with_capacity(raw.len());
        let (start, mut samples) = (std::time::Instant::now(), 0u64);
        while start.elapsed().as_secs_f64() < 1.0 {
            out.clear();
            ddc.process(&raw, &mut out);
            samples += raw.len() as u64;
        }
        let speed = samples as f64 / start.elapsed().as_secs_f64() / p.adc_rate;
        println!(
            "{:>9.3} MS/s {:>6.2} MHz {:>7.2} MS/s {:>7} {:>9.2}x",
            rate / 1e6,
            centre as f64 / 1e6,
            p.adc_rate / 1e6,
            p.decim,
            speed
        );
    }
}
