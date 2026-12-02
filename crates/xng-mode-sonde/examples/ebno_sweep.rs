//! RS41 weak-signal benchmark: packet success vs Eb/N0 on a real capture.
//!
//! Adds calibrated white Gaussian noise to a high-SNR RS41 IQ recording at a
//! range of Eb/N0 (SNR per bit) values and counts the frames the decoder
//! recovers at each. The noise level follows the same method as the
//! radiosonde_auto_rx test scripts (variance of the samples above a level
//! threshold, noise variance = var * fs / (baud * Eb/N0), then normalized to
//! a peak of 1.0), so the numbers line up with auto_rx's published PER
//! curves and with auto_rx's decoders run on the same files.
//!
//! ```text
//! cargo run --release -p xng-mode-sonde --example ebno_sweep -- \
//!     --input bench/data/sonde_96k.cf32 --from 6 --to 14 --step 0.5 --seeds 3
//! ```
//!
//! Options:
//! - `--input <cf32>`     capture (complex f32, sonde at or near DC)
//! - `--rate <hz>`        capture rate (default 96000)
//! - `--from/--to/--step` Eb/N0 range in dB (default 6..14 step 0.5)
//! - `--seeds <n>`        noise realizations per point (default 3)
//! - `--offset-hz <hz>`   shift the signal by this much before decoding
//! - `--threshold-db <d>` level threshold for the signal variance (default -20)
//! - `--ref <n>`          reference frame count (default: decode of the clean file)
//! - `--write <dir>`      also write each noisy file as 48 kS/s cs16 (for
//!   running other decoders, e.g. fsk_demod + rs41mod, on the same samples)
//! - `--json`             print one JSON object per point
//! - `--no-hints`, `--no-erasures`  turn a soft-decision stage off

use num_complex::Complex;
use std::collections::BTreeSet;
use std::io::Write;
use xng_mode_sonde::{softdec::DecodeOptions, SondeChannelDecoder};

const BAUD: f64 = 4800.0;

struct Args {
    input: String,
    rate: f64,
    from: f64,
    to: f64,
    step: f64,
    seeds: u64,
    offset_hz: f64,
    threshold_db: f32,
    reference: Option<usize>,
    write: Option<String>,
    json: bool,
    options: DecodeOptions,
}

fn parse_args() -> Args {
    let mut a = Args {
        input: "bench/data/sonde_96k.cf32".into(),
        rate: 96_000.0,
        from: 6.0,
        to: 14.0,
        step: 0.5,
        seeds: 3,
        offset_hz: 0.0,
        threshold_db: -20.0,
        reference: None,
        write: None,
        json: false,
        options: DecodeOptions::default(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().unwrap_or_else(|| panic!("{k} needs a value"));
        match k.as_str() {
            "--input" => a.input = v(),
            "--rate" => a.rate = v().parse().unwrap(),
            "--from" => a.from = v().parse().unwrap(),
            "--to" => a.to = v().parse().unwrap(),
            "--step" => a.step = v().parse().unwrap(),
            "--seeds" => a.seeds = v().parse().unwrap(),
            "--offset-hz" => a.offset_hz = v().parse().unwrap(),
            "--threshold-db" => a.threshold_db = v().parse().unwrap(),
            "--ref" => a.reference = Some(v().parse().unwrap()),
            "--write" => a.write = Some(v()),
            "--json" => a.json = true,
            "--no-hints" => a.options.hints = false,
            "--no-erasures" => a.options.erasures = false,
            other => panic!("unknown option {other}"),
        }
    }
    a
}

/// xorshift64* + Box-Muller: deterministic Gaussian noise without a crate.
struct Gauss {
    s: u64,
    spare: Option<f64>,
}

impl Gauss {
    fn new(seed: u64) -> Self {
        Gauss {
            s: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            spare: None,
        }
    }
    fn uniform(&mut self) -> f64 {
        self.s ^= self.s >> 12;
        self.s ^= self.s << 25;
        self.s ^= self.s >> 27;
        let r = self.s.wrapping_mul(0x2545_F491_4F6C_DD1D);
        ((r >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }
    fn next(&mut self) -> f64 {
        if let Some(s) = self.spare.take() {
            return s;
        }
        let u1 = self.uniform();
        let u2 = self.uniform();
        let r = (-2.0 * u1.ln()).sqrt();
        let t = std::f64::consts::TAU * u2;
        self.spare = Some(r * t.sin());
        r * t.cos()
    }
}

fn read_cf32(path: &str) -> Vec<Complex<f32>> {
    let raw = std::fs::read(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    raw.chunks_exact(8)
        .map(|c| {
            Complex::new(
                f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
            )
        })
        .collect()
}

/// Variance of the samples whose level is above `threshold_db` (dB re 1.0),
/// as complex variance E|x - mean|^2.
fn signal_variance(x: &[Complex<f32>], threshold_db: f32) -> f64 {
    let thr = 10f32.powf(threshold_db / 20.0);
    let sel: Vec<Complex<f64>> = x
        .iter()
        .filter(|v| v.norm() > thr)
        .map(|v| Complex::new(v.re as f64, v.im as f64))
        .collect();
    let n = sel.len().max(1) as f64;
    let mean = sel.iter().sum::<Complex<f64>>() / n;
    sel.iter().map(|v| (v - mean).norm_sqr()).sum::<f64>() / n
}

fn add_noise(x: &[Complex<f32>], var: f64, ebno_db: f64, fs: f64, seed: u64) -> Vec<Complex<f32>> {
    let ebno = 10f64.powf(ebno_db / 10.0);
    let nvar = var * fs / (BAUD * ebno);
    let sd = (nvar / 2.0).sqrt();
    let mut g = Gauss::new(seed);
    let mut out: Vec<Complex<f32>> = x
        .iter()
        .map(|v| {
            Complex::new(
                (v.re as f64 + sd * g.next()) as f32,
                (v.im as f64 + sd * g.next()) as f32,
            )
        })
        .collect();
    let peak = out.iter().map(|v| v.norm()).fold(0f32, f32::max).max(1e-12);
    for v in &mut out {
        *v /= peak;
    }
    out
}

fn shift(x: &mut [Complex<f32>], hz: f64, fs: f64) {
    if hz == 0.0 {
        return;
    }
    let w = std::f64::consts::TAU * hz / fs;
    for (n, v) in x.iter_mut().enumerate() {
        let p = w * n as f64;
        *v *= Complex::new(p.cos() as f32, p.sin() as f32);
    }
}

/// Distinct CRC-good frame numbers the decoder recovers from `x`.
fn decode_count(x: &[Complex<f32>], fs: f64, options: DecodeOptions) -> usize {
    let mut dec = SondeChannelDecoder::with_options(fs, 0.0, options).expect("decoder");
    let mut seen = BTreeSet::new();
    for chunk in x.chunks(8192) {
        for d in dec.process(chunk) {
            if d.frame.crc.status {
                seen.insert(d.frame.frame_num);
            }
        }
    }
    seen.len()
}

/// Halve the rate with a windowed-sinc low-pass (cutoff 0.4 of the output
/// Nyquist band edge) and write cs16, for the external decoders.
fn write_cs16_half(x: &[Complex<f32>], path: &str) {
    const TAPS: usize = 63;
    let fc = 0.2; // cycles/sample at the input rate (19.2 kHz at 96 kS/s)
    let m = (TAPS - 1) as f64 / 2.0;
    let h: Vec<f32> = (0..TAPS)
        .map(|i| {
            let t = i as f64 - m;
            let sinc = if t == 0.0 {
                2.0 * fc
            } else {
                (std::f64::consts::TAU * fc * t).sin() / (std::f64::consts::PI * t)
            };
            let w = 0.54 - 0.46 * (std::f64::consts::TAU * i as f64 / (TAPS - 1) as f64).cos();
            (sinc * w) as f32
        })
        .collect();
    let mut out = Vec::with_capacity(x.len() * 2);
    let mut i = 0;
    while i + TAPS <= x.len() {
        let mut acc = Complex::new(0f32, 0f32);
        for (k, &c) in h.iter().enumerate() {
            acc += x[i + k] * c;
        }
        for v in [acc.re, acc.im] {
            let s = (v * 32767.0).clamp(-32768.0, 32767.0) as i16;
            out.extend_from_slice(&s.to_le_bytes());
        }
        i += 2;
    }
    std::fs::File::create(path)
        .and_then(|mut f| f.write_all(&out))
        .expect("write");
}

fn main() {
    let a = parse_args();
    let mut clean = read_cf32(&a.input);
    shift(&mut clean, a.offset_hz, a.rate);
    let var = signal_variance(&clean, a.threshold_db);
    let reference = a
        .reference
        .unwrap_or_else(|| decode_count(&clean, a.rate, a.options));
    if !a.json {
        println!(
            "# {} ({} samples, var {:.5}), reference {} frames, offset {} Hz, {} seeds",
            a.input,
            clean.len(),
            var,
            reference,
            a.offset_hz,
            a.seeds
        );
        println!("# ebno_db  frames(avg)  per");
    }
    if let Some(dir) = &a.write {
        std::fs::create_dir_all(dir).expect("mkdir");
    }

    let mut points = Vec::new();
    let mut e = a.from;
    while e <= a.to + 1e-9 {
        let mut total = 0usize;
        for s in 0..a.seeds {
            let seed = 1 + s * 1000 + (e * 10.0).round() as u64;
            let noisy = add_noise(&clean, var, e, a.rate, seed);
            if let Some(dir) = &a.write {
                write_cs16_half(&noisy, &format!("{dir}/rs41_{e:04.1}dB_s{s}.cs16"));
            }
            total += decode_count(&noisy, a.rate, a.options);
        }
        let avg = total as f64 / a.seeds as f64;
        let per = 1.0 - (avg / reference as f64).min(1.0);
        if a.json {
            println!("{{\"ebno_db\":{e:.1},\"frames\":{avg:.2},\"reference\":{reference},\"per\":{per:.4}}}");
        } else {
            println!("{e:7.1}  {avg:11.2}  {per:.3}");
        }
        points.push((e, per));
        e += a.step;
    }

    // Eb/N0 where PER crosses 0.5 (linear interpolation), the figure of
    // merit auto_rx's notes compare decoders by.
    if !a.json {
        let cross = points.windows(2).find_map(|w| {
            let ((e0, p0), (e1, p1)) = (w[0], w[1]);
            (p0 >= 0.5 && p1 < 0.5).then(|| e0 + (p0 - 0.5) / (p0 - p1) * (e1 - e0))
        });
        match cross {
            Some(c) => println!("# PER 0.5 at Eb/N0 {c:.2} dB"),
            None => println!("# PER 0.5 crossing not in range"),
        }
    }
}
