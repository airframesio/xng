//! Re-modulate known UAT frames into a CU8 capture with a receiver-like
//! channel, for the sensitivity bench (`bench/uat-compare.sh`, `bench/run.sh`).
//!
//! This is NOT an antenna recording. The frames are real (decoded off air,
//! dump978's `sample-data.txt.gz`); the RF is generated here: each frame gets
//! fresh Reed-Solomon parity and the 36-bit sync word, is keyed as
//! continuous-phase FSK at 16 samples/bit with a random modulation index
//! (0.60..0.68), carrier offset (±25 kHz), burst timing (1/8-sample steps),
//! a smoothed frequency pulse and a short power ramp, then low-pass filtered
//! and decimated to 2.083334 MS/s. White noise is added at a fixed level and
//! the result is quantized to 8-bit unsigned IQ, as an RTL-SDR would deliver.
//! There is no preamble before the sync word: the carrier rises over two bit
//! periods and the first sync bit starts at full power.
//!
//! SNR is burst power over noise power in the full 2.083334 MHz sample
//! bandwidth (Eb/N0 is 3 dB higher).
//!
//! Usage: uat_synth FRAMES.txt OUT.cu8 --snr DB|LO:HI [--seed N] [--limit N]
//!                  [--skip N] [--repeat N] [--ppm X] [--lead BITS] [--truth OUT.txt]
//! `--lead BITS` sets the carrier-only time before the sync word (default 2;
//! 0 puts the power ramp on the first two sync bits).
//! `--ppm X` runs the receiver's sample clock X parts per million fast.
//! FRAMES.txt holds dump978 raw lines: `-<payload hex>;` (downlink, 18 or 34
//! bytes) and `+<payload hex>;` (uplink, 432 bytes), payloads without parity.

use num_complex::Complex;
use std::f64::consts::PI;
use std::io::Write;
use xng_mode_uat::demod::{SYNC_DOWNLINK, SYNC_LEN, SYNC_UPLINK};
use xng_mode_uat::fec;

const OS: usize = 8; // oversampling over the 2 samples/bit output
const NOISE_SIGMA: f64 = 4.0; // LSB per I/Q component

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn uniform(&mut self) -> f64 {
        ((self.next() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }
    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.uniform()
    }
    fn gauss(&mut self) -> (f64, f64) {
        let r = (-2.0 * self.uniform().ln()).sqrt();
        let a = 2.0 * PI * self.uniform();
        (r * a.cos(), r * a.sin())
    }
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Payload → with-parity wire bytes.
fn wire(payload: &[u8], downlink: bool) -> Option<Vec<u8>> {
    if downlink {
        let parity = match payload.len() {
            fec::DOWNLINK_SHORT_DATA => fec::encode_downlink_short(payload),
            fec::DOWNLINK_LONG_DATA => fec::encode_downlink_long(payload),
            _ => return None,
        };
        Some(payload.iter().chain(parity.iter()).copied().collect())
    } else {
        if payload.len() != fec::UPLINK_DATA_BYTES {
            return None;
        }
        let mut blocks = [[0u8; fec::UPLINK_BLOCK]; fec::UPLINK_BLOCKS_PER_FRAME];
        for (b, block) in blocks.iter_mut().enumerate() {
            let data = &payload[b * fec::UPLINK_BLOCK_DATA..(b + 1) * fec::UPLINK_BLOCK_DATA];
            block[..fec::UPLINK_BLOCK_DATA].copy_from_slice(data);
            block[fec::UPLINK_BLOCK_DATA..].copy_from_slice(&fec::encode_uplink_block(data));
        }
        Some(fec::interleave_uplink(&blocks))
    }
}

fn lowpass_taps() -> Vec<f64> {
    // Hamming-windowed sinc, cutoff 0.9 MHz at 16.67 MS/s.
    let n = 65usize;
    let fc = 0.9e6 / (2_083_334.0 * OS as f64);
    let mut taps: Vec<f64> = (0..n)
        .map(|i| {
            let m = i as f64 - (n - 1) as f64 / 2.0;
            let sinc = if m == 0.0 {
                2.0 * fc
            } else {
                (2.0 * PI * fc * m).sin() / (PI * m)
            };
            sinc * (0.54 - 0.46 * (2.0 * PI * i as f64 / (n - 1) as f64).cos())
        })
        .collect();
    let sum: f64 = taps.iter().sum();
    taps.iter_mut().for_each(|t| *t /= sum);
    taps
}

/// One burst at 2 samples/bit, unit amplitude.
fn burst(
    bytes: &[u8],
    downlink: bool,
    rng: &mut Rng,
    taps: &[f64],
    ppm: f64,
    lead_bits: usize,
) -> Vec<Complex<f64>> {
    let word = if downlink { SYNC_DOWNLINK } else { SYNC_UPLINK };
    let mut bits: Vec<f64> = (0..SYNC_LEN)
        .rev()
        .map(|i| ((word >> i) & 1) as f64)
        .collect();
    for &b in bytes {
        bits.extend((0..8).rev().map(|i| ((b >> i) & 1) as f64));
    }
    let h = rng.range(0.60, 0.68);
    let cfo = rng.range(-25_000.0, 25_000.0);
    let spb = 2 * OS;
    let fs = 2_083_334.0 * OS as f64;
    // By default the carrier is on only for the power ramp (two bit periods)
    // before the first sync bit. With `--lead 0` the ramp falls on the first
    // two sync bits instead. Two bit periods always follow the last bit.
    let lead = lead_bits * spb;
    let n = lead + 2 * spb + bits.len() * spb;
    // Frequency per sample (rad/sample), NRZ then a moving average.
    let dev = PI * h / spb as f64;
    let mut freq = vec![0.0f64; n];
    for (i, &b) in bits.iter().enumerate() {
        let v = if b > 0.5 { dev } else { -dev };
        freq[lead + i * spb..lead + (i + 1) * spb]
            .iter_mut()
            .for_each(|f| *f = v);
    }
    let w = spb / 3;
    let mut smooth = vec![0.0f64; n];
    for (i, s) in smooth.iter_mut().enumerate() {
        let lo = i.saturating_sub(w / 2);
        let hi = (i + w / 2 + 1).min(n);
        *s = freq[lo..hi].iter().sum::<f64>() / (hi - lo) as f64;
    }
    let step = 2.0 * PI * cfo / fs;
    let mut phase = rng.range(0.0, 2.0 * PI);
    let ramp = 2 * spb;
    let hi_rate: Vec<Complex<f64>> = (0..n)
        .map(|i| {
            phase += smooth[i] + step;
            let edge = (i.min(n - 1 - i) as f64 / ramp as f64).min(1.0);
            let amp = 0.5 - 0.5 * (PI * edge).cos();
            Complex::new(phase.cos(), phase.sin()) * amp
        })
        .collect();
    // Low-pass and decimate at a random phase. A receiver clock that is
    // `ppm` fast takes its samples that much closer together, so the burst
    // drifts against the 2 samples/bit grid (linear interpolation between
    // the 16 samples/bit points).
    let off = (rng.next() % OS as u64) as f64;
    let stride = OS as f64 / (1.0 + ppm * 1e-6);
    let half = taps.len() / 2;
    let filtered = |c: usize| {
        let mut acc = Complex::new(0.0, 0.0);
        for (j, &t) in taps.iter().enumerate() {
            let idx = c + j;
            if idx >= half && idx - half < n {
                acc += hi_rate[idx - half] * t;
            }
        }
        acc
    };
    let count = ((n as f64 - off - 1.0) / stride) as usize;
    (0..count)
        .map(|k| {
            let pos = off + k as f64 * stride;
            let (c, frac) = (pos.floor() as usize, pos.fract());
            if frac == 0.0 {
                filtered(c)
            } else {
                filtered(c) * (1.0 - frac) + filtered(c + 1) * frac
            }
        })
        .collect()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!(
            "usage: uat_synth FRAMES.txt OUT.cu8 --snr DB|LO:HI [--seed N] [--limit N] [--skip N] [--repeat N] [--ppm X] [--lead BITS] [--truth OUT.txt]"
        );
        std::process::exit(2);
    }
    let (mut snr_lo, mut snr_hi, mut seed, mut limit, mut skip) =
        (20.0f64, 20.0f64, 1u64, usize::MAX, 0usize);
    let mut repeat = 1usize;
    let mut ppm = 0.0f64;
    let mut lead_bits = 2usize;
    let mut truth_path: Option<String> = None;
    let mut i = 2;
    while i + 1 < args.len() {
        let v = &args[i + 1];
        match args[i].as_str() {
            "--snr" => match v.split_once(':') {
                Some((a, b)) => {
                    snr_lo = a.parse().expect("snr");
                    snr_hi = b.parse().expect("snr");
                }
                None => {
                    snr_lo = v.parse().expect("snr");
                    snr_hi = snr_lo;
                }
            },
            "--seed" => seed = v.parse().expect("seed"),
            "--limit" => limit = v.parse().expect("limit"),
            "--skip" => skip = v.parse().expect("skip"),
            "--repeat" => repeat = v.parse().expect("repeat"),
            "--ppm" => ppm = v.parse().expect("ppm"),
            "--lead" => lead_bits = v.parse().expect("lead"),
            "--truth" => truth_path = Some(v.clone()),
            other => panic!("unknown option {other}"),
        }
        i += 2;
    }
    let text = std::fs::read_to_string(&args[0]).expect("read frames");
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let taps = lowpass_taps();
    let mut iq: Vec<Complex<f64>> = Vec::new();
    let mut truth = String::new();
    let gap = |iq: &mut Vec<Complex<f64>>, rng: &mut Rng| {
        let n = rng.range(1500.0, 5000.0) as usize;
        iq.extend(std::iter::repeat_n(Complex::new(0.0, 0.0), n));
    };
    gap(&mut iq, &mut rng);
    let mut count = 0usize;
    let all: Vec<&str> = text.lines().skip(skip).collect();
    for line in (0..repeat).flat_map(|_| all.iter().copied()) {
        if count >= limit {
            break;
        }
        let downlink = match line.as_bytes().first() {
            Some(b'-') => true,
            Some(b'+') => false,
            _ => continue,
        };
        let hexpart = line[1..].split(';').next().unwrap_or("");
        let Some(payload) = unhex(hexpart) else {
            continue;
        };
        let Some(bytes) = wire(&payload, downlink) else {
            continue;
        };
        let snr = rng.range(snr_lo, snr_hi);
        let amp = NOISE_SIGMA * 2f64.sqrt() * 10f64.powf(snr / 20.0);
        let b = burst(&bytes, downlink, &mut rng, &taps, ppm, lead_bits);
        iq.extend(b.iter().map(|s| s * amp));
        gap(&mut iq, &mut rng);
        truth.push_str(&format!(
            "{}{};snr={:.1};\n",
            if downlink { '-' } else { '+' },
            hexpart,
            snr
        ));
        count += 1;
    }
    let mut out = Vec::with_capacity(iq.len() * 2);
    for s in &iq {
        let (a, b) = rng.gauss();
        for v in [s.re + a * NOISE_SIGMA, s.im + b * NOISE_SIGMA] {
            out.push((127.5 + v).round().clamp(0.0, 255.0) as u8);
        }
    }
    std::fs::File::create(&args[1])
        .expect("create")
        .write_all(&out)
        .expect("write");
    if let Some(p) = truth_path {
        std::fs::write(p, truth).expect("write truth");
    }
    eprintln!("{count} frames, {} samples", iq.len());
}
