//! Dump the CRC-checked iMet packets of a recording as hex lines (the
//! fixture format of tests/imet_packets.rs).
//!
//! `cargo run --release -p xng-mode-sonde --example imet_packets -- <file.cf32> [rate] [max]`

use num_complex::Complex;
use std::io::Read;
use xng_dsp::Ddc;
use xng_mode_sonde::{fsk, imet, OTHER_PASSBAND_HZ, OTHER_RATE};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args
        .get(1)
        .expect("usage: imet_packets <file.cf32> [rate] [max]");
    let rate: f64 = args.get(2).map(|s| s.parse().unwrap()).unwrap_or(96_000.0);
    let max: usize = args
        .get(3)
        .map(|s| s.parse().unwrap())
        .unwrap_or(usize::MAX);
    let mut f = std::fs::File::open(path).unwrap();
    let mut ddc = Ddc::new(rate, OTHER_RATE, 0.0, OTHER_PASSBAND_HZ).unwrap();
    let mut disc = fsk::Discriminator::new();
    let mut dec = imet::ImetDecoder::new(OTHER_RATE);
    dec.tap = Some(Vec::new());
    let (mut ch, mut fr) = (Vec::new(), Vec::new());
    let mut buf = vec![0u8; 8 * 65536];
    let mut printed = 0;
    while printed < max {
        let got = f.read(&mut buf).unwrap();
        if got == 0 {
            break;
        }
        let iq: Vec<Complex<f32>> = buf[..got - got % 8]
            .chunks_exact(8)
            .map(|c| {
                Complex::new(
                    f32::from_le_bytes(c[0..4].try_into().unwrap()),
                    f32::from_le_bytes(c[4..8].try_into().unwrap()),
                )
            })
            .collect();
        ch.clear();
        ddc.process(&iq, &mut ch);
        disc.process(&ch, &mut fr);
        dec.process(&fr);
        for p in dec.tap.as_mut().unwrap().drain(..) {
            if printed < max {
                println!(
                    "{}",
                    p.iter().map(|b| format!("{b:02X}")).collect::<String>()
                );
                printed += 1;
            }
        }
    }
}
