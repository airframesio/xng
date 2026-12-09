//! Bench helper: decode a 38.4 kS/s complex-float32 file with AprsChannelDecoder.
use num_complex::Complex;
fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: aprs_iq_file <file.cf32>");
    let bytes = std::fs::read(path).unwrap();
    let iq: Vec<Complex<f32>> = bytes
        .chunks_exact(8)
        .map(|c| {
            Complex::new(
                f32::from_le_bytes(c[0..4].try_into().unwrap()),
                f32::from_le_bytes(c[4..8].try_into().unwrap()),
            )
        })
        .collect();
    let mut dec = xng_mode_aprs::AprsChannelDecoder::new(xng_mode_aprs::CHANNEL_RATE, 0.0).unwrap();
    let t = std::time::Instant::now();
    let mut n = 0;
    for chunk in iq.chunks(16384) {
        for f in dec.process(chunk) {
            n += 1;
            println!(
                "{}>{}: {}",
                f.ax25.source.display(),
                f.ax25.dest.display(),
                String::from_utf8_lossy(&f.ax25.info)
            );
        }
    }
    eprintln!("{n} frames in {:.2}s", t.elapsed().as_secs_f64());
}
