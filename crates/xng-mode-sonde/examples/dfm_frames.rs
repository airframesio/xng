//! Dump the demodulated DFM frames of a recording as `<frame index> <hex>`
//! lines (the fixture format of tests/dfm_frames.rs).
//!
//! `cargo run --release -p xng-mode-sonde --example dfm_frames -- <file.cf32> [rate] [max_frames]`

use num_complex::Complex;
use std::io::Read;
use xng_dsp::Ddc;
use xng_mode_sonde::{dfm, fsk, CHANNEL_PASSBAND_HZ, CHANNEL_RATE};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args
        .get(1)
        .expect("usage: dfm_frames <file.cf32> [rate] [max_frames]");
    let rate: f64 = args.get(2).map(|s| s.parse().unwrap()).unwrap_or(96_000.0);
    let max: usize = args
        .get(3)
        .map(|s| s.parse().unwrap())
        .unwrap_or(usize::MAX);
    let mut f = std::fs::File::open(path).unwrap();
    let mut ddc = Ddc::new(rate, CHANNEL_RATE, 0.0, CHANNEL_PASSBAND_HZ).unwrap();
    let mut disc = fsk::Discriminator::new();
    let mut slicer = fsk::SymbolSlicer::new(CHANNEL_RATE, dfm::BAUD);
    let mut dec = dfm::DfmDecoder::new();
    dec.tap = Some(Vec::new());
    let (mut ch, mut fr, mut soft) = (Vec::new(), Vec::new(), Vec::new());
    let mut buf = vec![0u8; 8 * 65536];
    let mut printed = 0;
    let mut index = 0u64;
    loop {
        let got = f.read(&mut buf).unwrap();
        if got == 0 || printed >= max {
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
        soft.clear();
        slicer.process(&fr, &mut soft);
        for s in soft.chunks(1) {
            dec.process(s);
            index += 1;
            for bits in dec.tap.as_mut().unwrap().drain(..) {
                let ok = dfm::frame::decode_bits(&bits)
                    .is_some_and(|f| f.conf.ok() && f.dat1.ok() && f.dat2.ok());
                if ok && printed < max {
                    let hex: String = bits
                        .chunks(4)
                        .map(|c| format!("{:X}", c.iter().fold(0, |v, &b| (v << 1) | b)))
                        .collect();
                    println!("{} {}", index / 560, hex);
                    printed += 1;
                }
            }
        }
    }
}
