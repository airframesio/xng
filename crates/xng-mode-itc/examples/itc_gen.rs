//! Writes a cf32 baseband file (96 kS/s) holding the bursts listed on
//! standard input, one per line: `TT HEX` (link packet type and the
//! data without CRC, both hex). For feeding generated packets to a
//! reference receiver.
//!
//!     cargo run --release --example itc_gen -- out.cf32 [HR|FR] [gap_s] < packets.txt
use std::io::{BufRead, Write};

use num_complex::Complex;
use xng_mode_itc::link::burst_bits;
use xng_mode_itc::modulate::modulate_iq;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).expect("output file");
    let full = args.get(2).is_some_and(|r| r == "FR");
    let gap: f64 = args.get(3).and_then(|g| g.parse().ok()).unwrap_or(0.25);
    let rate = 96_000.0;
    let symbols = if full { 16_000.0 } else { 8_000.0 };
    let silence = vec![Complex::new(0f32, 0f32); (gap * rate) as usize];
    let mut iq = silence.clone();
    for line in std::io::stdin().lock().lines() {
        let line = line.expect("read");
        let mut parts = line.split_whitespace();
        let (Some(t), Some(h)) = (parts.next(), parts.next()) else {
            continue;
        };
        if t.starts_with('#') {
            continue;
        }
        let ptype = u8::from_str_radix(t, 16).expect("type");
        let data: Vec<u8> = (0..h.len() / 2)
            .map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).expect("hex"))
            .collect();
        let bits = burst_bits(ptype, &data, [0; 4]);
        iq.extend(modulate_iq(&bits, symbols, rate, 0.0, 0.5));
        iq.extend_from_slice(&silence);
    }
    let mut out = std::io::BufWriter::new(std::fs::File::create(path).expect("create"));
    for s in iq {
        out.write_all(&s.re.to_le_bytes()).unwrap();
        out.write_all(&s.im.to_le_bytes()).unwrap();
    }
}
