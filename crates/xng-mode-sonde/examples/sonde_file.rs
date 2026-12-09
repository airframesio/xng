//! Decode a sonde IQ recording and print one line per frame.
//!
//! `cargo run --release -p xng-mode-sonde --example sonde_file -- <file.cf32> [rate] [offset_hz]`
//! Set `HEX=1` to print the frame bytes of checksummed types (fixture dumps).
//! (cf32 = interleaved little-endian f32 I/Q, the radiosonde_auto_rx sample format).
//! Set `CS16=1` for interleaved little-endian i16 I/Q, `LBAND=1` for a
//! 1680 MHz capture (LMS6-1680).

use num_complex::Complex;
use std::io::Read;
use xng_mode_sonde::{SondeChannelDecoder, SondeFrame};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args
        .get(1)
        .expect("usage: sonde_file <file.cf32> [rate] [offset_hz]");
    let rate: f64 = args.get(2).map(|s| s.parse().unwrap()).unwrap_or(96_000.0);
    let offset: f64 = args.get(3).map(|s| s.parse().unwrap()).unwrap_or(0.0);
    // `HEX=1`: print each non-RS41 frame's bytes instead (fixture dumps).
    let hex = std::env::var("HEX").is_ok();
    let cs16 = std::env::var("CS16").is_ok();
    let mut f = std::fs::File::open(path).unwrap();
    let mut dec = if std::env::var("LBAND").is_ok() {
        SondeChannelDecoder::new_l_band(rate, offset).unwrap()
    } else {
        SondeChannelDecoder::new(rate, offset).unwrap()
    };
    let mut buf = vec![0u8; 8 * 65536];
    let mut n = 0;
    loop {
        let got = read_full(&mut f, &mut buf);
        if got == 0 {
            break;
        }
        let iq: Vec<Complex<f32>> = if cs16 {
            buf[..got - got % 4]
                .chunks_exact(4)
                .map(|c| {
                    let v = |k: usize| i16::from_le_bytes([c[k], c[k + 1]]) as f32 / 32768.0;
                    Complex::new(v(0), v(2))
                })
                .collect()
        } else {
            buf[..got - got % 8]
                .chunks_exact(8)
                .map(|c| {
                    Complex::new(
                        f32::from_le_bytes(c[0..4].try_into().unwrap()),
                        f32::from_le_bytes(c[4..8].try_into().unwrap()),
                    )
                })
                .collect()
        };
        for fr in dec.process_frames(&iq) {
            n += 1;
            match fr {
                SondeFrame::Rs41(d) => {
                    println!("rs41 {} frame {}", d.frame.serial, d.frame.frame_num)
                }
                SondeFrame::Report(r) if hex => {
                    println!(
                        "{}",
                        r.raw.iter().map(|b| format!("{b:02X}")).collect::<String>()
                    )
                }
                SondeFrame::Report(r) => println!("{} {}", r.kind, r.details()),
            }
        }
    }
    eprintln!("{n} frames");
}

/// Fill `buf` unless the file ends first, so a read never splits a sample
/// except at the end of the file.
fn read_full(f: &mut impl Read, buf: &mut [u8]) -> usize {
    let mut got = 0;
    while got < buf.len() {
        match f.read(&mut buf[got..]).unwrap() {
            0 => break,
            n => got += n,
        }
    }
    got
}
