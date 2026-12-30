//! First-light check for a RigExpert Fobos SDR on the native backend: open
//! it, stream for a few seconds, and report what arrived.
//!
//! ```text
//! cargo run --release -p xng-sdr --features fobos --example fobos_probe -- \
//!     [--freq 100.1M] [--rate 8M] [--seconds 3] [--lna 33] [--vga 20] \
//!     [--serial TAIL] [--retune 131.55M] [--out capture.cf32]
//!
//! # An HF input (0.1 .. 25 MHz, direct sampling; rates 250k .. 2.5M):
//! cargo run --release -p xng-sdr --features fobos --example fobos_probe -- \
//!     --input hf1 --freq 10M --rate 1M
//! ```
//!
//! It prints the unit's hardware and firmware versions, the sample rate
//! measured against the computer's clock, the signal level, the DC offset
//! left after libfobos's own correction, and the power-weighted mean
//! frequency offset from the centre (the offset of the carrier when one
//! strong carrier dominates the capture; meaningless across several). `--retune` moves to a second
//! frequency halfway through; `--out` keeps the samples as interleaved
//! float32 IQ, which `xng iq-info` and `xng decode` read.

use num_complex::Complex;
use std::io::Write;
use std::time::Instant;
use xng_sdr::fobos::{self, FobosConfig, FobosGain, FobosInput, FobosIqSource};
use xng_sdr::{IqSource, SdrError};

fn hz(s: &str) -> Result<f64, String> {
    let (num, mul) = match s.chars().last() {
        Some('k' | 'K') => (&s[..s.len() - 1], 1e3),
        Some('M') => (&s[..s.len() - 1], 1e6),
        Some('G') => (&s[..s.len() - 1], 1e9),
        _ => (s, 1.0),
    };
    num.parse::<f64>().map(|v| v * mul).map_err(|_| format!("{s}: not a frequency (e.g. 100.1M)"))
}

#[derive(Default)]
struct Stats {
    n: u64,
    power: f64,
    dc: Complex<f64>,
    /// Sum of x[n] * conj(x[n-1]): its angle is the mean phase step.
    rot: Complex<f64>,
    last: Complex<f32>,
}

impl Stats {
    fn add(&mut self, buf: &[Complex<f32>]) {
        for &x in buf {
            self.power += x.norm_sqr() as f64;
            self.dc += Complex::new(x.re as f64, x.im as f64);
            let r = x * self.last.conj();
            self.rot += Complex::new(r.re as f64, r.im as f64);
            self.last = x;
        }
        self.n += buf.len() as u64;
    }

    fn report(&self, what: &str, rate: f64, timed: u64, secs: f64) {
        if self.n == 0 {
            println!("{what}: no samples");
            return;
        }
        let n = self.n as f64;
        let db = |p: f64| 10.0 * p.max(1e-20).log10();
        println!(
            "{what}: {} samples, {:.4} MS/s over {secs:.2} s (asked {:.4}); level {:.1} dBFS, DC {:.1} dBFS, mean offset {:+.1} kHz",
            self.n,
            timed as f64 / secs.max(1e-9) / 1e6,
            rate / 1e6,
            db(self.power / n),
            db((self.dc / n).norm_sqr()),
            self.rot.arg() / std::f64::consts::TAU * rate / 1e3,
        );
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (mut freq, mut rate, mut seconds, mut lna, mut vga) = (100.1e6, 8e6, 3.0, 33.0, 20.0);
    let (mut serial, mut retune, mut out) = (None, None, None);
    let mut input = FobosInput::Rf;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--freq" => freq = hz(&val()?)?,
            "--rate" => rate = hz(&val()?)?,
            "--seconds" => seconds = val()?.parse()?,
            "--lna" => lna = val()?.parse()?,
            "--vga" => vga = val()?.parse()?,
            "--serial" => serial = Some(val()?),
            "--input" => {
                input = match val()?.to_ascii_lowercase().as_str() {
                    "rf" => FobosInput::Rf,
                    "hf1" => FobosInput::Hf1,
                    "hf2" => FobosInput::Hf2,
                    other => return Err(format!("--input {other}: rf, hf1 or hf2").into()),
                }
            }
            "--retune" => retune = Some(hz(&val()?)?),
            "--out" => out = Some(val()?),
            _ => return Err(format!("unknown argument {a} (see the top of examples/fobos_probe.rs)").into()),
        }
    }

    println!("libfobos {}", fobos::lib_version()?);
    let found = fobos::enumerate()?;
    println!("{} Fobos SDR(s): {}", found.len(), found.join(", "));
    let gain = FobosGain::from_stages(lna, vga);
    let mut src = FobosIqSource::open(&FobosConfig {
        serial,
        input,
        sample_rate: rate,
        center_freq_hz: freq as u64,
        gain,
        external_clock: false,
        ppm: 0.0,
    })?;
    let info = src.board_info().clone();
    let front = if input.is_direct() { format!("{input:?} (fixed gain)") } else { gain.to_string() };
    println!("opened {} serial {}, hw {}, fw {}; {front}", info.product, info.serial, info.hw_revision, info.fw_version);

    let mut file = out.as_deref().map(std::fs::File::create).transpose()?.map(std::io::BufWriter::new);
    let mut buf = vec![Complex::new(0.0f32, 0.0); 1 << 16];
    let legs: Vec<(f64, f64)> = match retune {
        Some(second) => vec![(freq, seconds / 2.0), (second, seconds / 2.0)],
        None => vec![(freq, seconds)],
    };
    for (k, &(f, secs)) in legs.iter().enumerate() {
        if k > 0 {
            src.retune(f as u64)?;
        }
        let mut stats = Stats::default();
        let start = Instant::now();
        // The rate is timed from the first samples to the last, so stream
        // start-up and the transfers a retune discards don't count.
        let mut timed: Option<(Instant, u64)> = None;
        while start.elapsed().as_secs_f64() < secs {
            let n = match src.read(&mut buf) {
                Ok(n) => n,
                Err(SdrError::EndOfStream) => break,
                Err(e) => return Err(e.into()),
            };
            stats.add(&buf[..n]);
            timed.get_or_insert((Instant::now(), stats.n));
            if let Some(w) = file.as_mut() {
                for x in &buf[..n] {
                    w.write_all(&x.re.to_le_bytes())?;
                    w.write_all(&x.im.to_le_bytes())?;
                }
            }
        }
        let (since, before) = timed.unwrap_or((start, 0));
        stats.report(&format!("{:.4} MHz", f / 1e6), rate, stats.n - before, since.elapsed().as_secs_f64());
    }
    if let Some(h) = src.stream_health() {
        println!("dropped {} samples ({})", h.dropped_samples, h.detail.unwrap_or_default());
    }
    if let Some(mut w) = file {
        w.flush()?;
    }
    drop(src);
    println!("closed");
    Ok(())
}
