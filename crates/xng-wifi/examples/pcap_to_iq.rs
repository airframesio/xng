//! Turn the 802.11 frames of a capture file into 802.11b DSSS baseband IQ,
//! so the SDR receive path can be exercised with real frame content when
//! no IQ recording exists.
//!
//! ```text
//! cargo run -p xng-wifi --example pcap_to_iq -- in.pcap out.cf32 \
//!     [--rate 20000000] [--snr-db 10] [--cfo-hz 40000] [--gap-ms 2] [--cs8]
//! ```
//!
//! Output is interleaved little-endian f32 I/Q (or signed 8-bit with
//! `--cs8`, the HackRF format), one PPDU per frame at 1 Mb/s with the long
//! preamble, separated by `gap-ms` of noise.

use num_complex::Complex;
use std::io::Write;
use xng_wifi::dsss::{modulate, SIGNAL_1M};
use xng_wifi::pcap::PcapReader;

struct Rng(u64);
impl Rng {
    fn uniform(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    }
    fn gauss(&mut self) -> Complex<f32> {
        let (u, v) = (self.uniform(), self.uniform());
        let r = (-2.0 * u.ln()).sqrt();
        let a = std::f32::consts::TAU * v;
        Complex::new(r * a.cos(), r * a.sin()) * std::f32::consts::FRAC_1_SQRT_2
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut pos = Vec::new();
    let (mut rate, mut snr_db, mut cfo, mut gap_ms, mut cs8) = (20e6f64, 15.0f32, 0.0f64, 2.0f64, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--rate" => rate = val()?.parse()?,
            "--snr-db" => snr_db = val()?.parse()?,
            "--cfo-hz" => cfo = val()?.parse()?,
            "--gap-ms" => gap_ms = val()?.parse()?,
            "--cs8" => cs8 = true,
            _ => pos.push(a.clone()),
        }
    }
    let [input, output] = pos.as_slice() else {
        return Err("usage: pcap_to_iq <in.pcap> <out.cf32> [--rate HZ] [--snr-db DB] \
                    [--cfo-hz HZ] [--gap-ms MS] [--cs8]"
            .into());
    };
    // Signal amplitude 0.25 (-12 dBFS) leaves headroom for noise peaks.
    let amp = 0.25f32;
    let noise = amp / 10f32.powf(snr_db / 20.0);
    let mut rng = Rng(0x5eed_1234_abcd_ef01);
    let mut out = std::io::BufWriter::new(std::fs::File::create(output)?);
    let mut n = 0u64;
    let mut emit = |x: Complex<f32>, out: &mut dyn Write| -> std::io::Result<()> {
        let ph = (std::f64::consts::TAU * cfo * n as f64 / rate) as f32;
        n += 1;
        let y = x * Complex::new(ph.cos(), ph.sin()) * amp + rng.gauss() * noise;
        if cs8 {
            out.write_all(&[(y.re * 127.0).clamp(-127.0, 127.0) as i8 as u8, (y.im * 127.0).clamp(-127.0, 127.0) as i8 as u8])
        } else {
            out.write_all(&y.re.to_le_bytes())?;
            out.write_all(&y.im.to_le_bytes())
        }
    };
    let gap = (rate * gap_ms / 1000.0) as usize;
    let mut frames = 0;
    for f in PcapReader::open(input)?.frames() {
        let f = f?;
        for _ in 0..gap {
            emit(Complex::new(0.0, 0.0), &mut out)?;
        }
        for x in modulate(&f.data, SIGNAL_1M, false, rate) {
            emit(x, &mut out)?;
        }
        frames += 1;
    }
    for _ in 0..gap {
        emit(Complex::new(0.0, 0.0), &mut out)?;
    }
    out.flush()?;
    eprintln!("{frames} frame(s), {n} samples at {rate} S/s -> {output}");
    Ok(())
}
