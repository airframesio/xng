//! Weak-signal benchmark for the sonde types other than RS41: frames
//! recovered vs Eb/N0 on a real capture.
//!
//! Same noise method as `ebno_sweep` (the radiosonde_auto_rx test scripts:
//! signal variance above a level threshold, noise variance = var * fs /
//! (baud * Eb/N0), output normalized to a peak of 1.0). A frame counts once
//! however many times it is received (MRZ sends each frame six times).
//!
//! ```text
//! cargo run --release -p xng-mode-sonde --example types_sweep -- \
//!     --input dfm09_96k_float.bin --kind dfm --from 4 --to 14 --step 1
//! ```
//!
//! `--baud` defaults to the type's symbol rate; `--seconds <s>` decodes only
//! the start of the file (faster sweeps), `--skip <s>` starts that far in.
//! `--format cs16` reads complex 16-bit input (default cf32); `--l-band`
//! decodes on the 1680 MHz channel (LMS6-1680, RS92-NGP).
//!
//! For running radiosonde_auto_rx on the very same samples
//! (`bench/sonde-types-autorx.sh`):
//! - `--write <dir>` writes the clean excerpt (`clean.cs16`) and every noisy
//!   file (`<kind>_<ebno>dB_s<seed>.cs16`) as cs16, peak at full scale;
//! - `--write-rate <hz>` resamples what `--write` writes to that rate
//!   (windowed sinc, for decoders that need a fixed rate);
//! - `--json` prints one JSON object per line: first the clean reference,
//!   then one per Eb/N0 point.

use num_complex::Complex;
use std::collections::BTreeSet;
use xng_mode_sonde::{SondeChannelDecoder, SondeFrame};

struct Args {
    input: String,
    kind: String,
    baud: Option<f64>,
    rate: f64,
    from: f64,
    to: f64,
    step: f64,
    seeds: u64,
    seconds: Option<f64>,
    skip: f64,
    threshold_db: f32,
    cs16: bool,
    write: Option<String>,
    write_rate: Option<f64>,
    json: bool,
    l_band: bool,
}

fn parse_args() -> Args {
    let mut a = Args {
        input: String::new(),
        kind: String::new(),
        baud: None,
        rate: 96_000.0,
        from: 4.0,
        to: 14.0,
        step: 1.0,
        seeds: 2,
        seconds: None,
        skip: 0.0,
        threshold_db: -20.0,
        cs16: false,
        write: None,
        write_rate: None,
        json: false,
        l_band: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().unwrap_or_else(|| panic!("{k} needs a value"));
        match k.as_str() {
            "--input" => a.input = v(),
            "--kind" => a.kind = v(),
            "--baud" => a.baud = Some(v().parse().unwrap()),
            "--rate" => a.rate = v().parse().unwrap(),
            "--from" => a.from = v().parse().unwrap(),
            "--to" => a.to = v().parse().unwrap(),
            "--step" => a.step = v().parse().unwrap(),
            "--seeds" => a.seeds = v().parse().unwrap(),
            "--seconds" => a.seconds = Some(v().parse().unwrap()),
            "--skip" => a.skip = v().parse().unwrap(),
            "--format" => {
                a.cs16 = match v().as_str() {
                    "cs16" => true,
                    "cf32" => false,
                    f => panic!("--format {f}: cf32 or cs16"),
                }
            }
            "--write" => a.write = Some(v()),
            "--write-rate" => a.write_rate = Some(v().parse().unwrap()),
            "--json" => a.json = true,
            "--l-band" => a.l_band = true,
            "--threshold-db" => a.threshold_db = v().parse().unwrap(),
            other => panic!("unknown option {other}"),
        }
    }
    assert!(
        !a.input.is_empty() && !a.kind.is_empty(),
        "--input and --kind are required"
    );
    assert!(a.step.is_finite() && a.step > 0.0, "--step must be above 0");
    a
}

fn default_baud(kind: &str, l_band: bool) -> f64 {
    match kind {
        // LMS6-1680 (the 1680 MHz path) sends 9616 bit/s, LMS6-403 4800.
        "lms6" if l_band => 9616.0,
        "dfm" => 2500.0,
        "m10" | "m20" => 9600.0,
        "imet" | "imet4" | "mts01" => 1200.0,
        "mrz" => 2400.0,
        // Biphase-S chips (1200 bit/s of data), the rate auto_rx runs
        // fsk_demod at for these.
        "ims100" | "rs11g" => 2400.0,
        _ => 4800.0,
    }
}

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

/// Read `max` samples (all when None) after the first `skip`, as cf32 or
/// cs16 (scaled to ±1).
fn read_iq(path: &str, cs16: bool, skip: usize, max: Option<usize>) -> Vec<Complex<f32>> {
    use std::io::{Read, Seek, SeekFrom};
    let size = if cs16 { 4 } else { 8 };
    let mut f = std::fs::File::open(path).unwrap_or_else(|e| panic!("open {path}: {e}"));
    f.seek(SeekFrom::Start(skip as u64 * size as u64))
        .unwrap_or_else(|e| panic!("seek {path}: {e}"));
    let limit = max.map_or(u64::MAX, |m| (m as u64).saturating_mul(size as u64));
    let mut raw = Vec::new();
    f.take(limit)
        .read_to_end(&mut raw)
        .unwrap_or_else(|e| panic!("read {path}: {e}"));
    raw.chunks_exact(size)
        .map(|c| {
            if cs16 {
                Complex::new(
                    i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0,
                    i16::from_le_bytes([c[2], c[3]]) as f32 / 32768.0,
                )
            } else {
                Complex::new(
                    f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                    f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                )
            }
        })
        .collect()
}

/// Resample by `to / from` with a Blackman-windowed sinc (cutoff 0.45 of
/// the lower rate), evaluated at every output instant.
fn resample(x: &[Complex<f32>], from: f64, to: f64) -> Vec<Complex<f32>> {
    if (from - to).abs() < 1e-6 {
        return x.to_vec();
    }
    const HALF: i64 = 24;
    let step = from / to;
    // Cutoff in cycles per input sample.
    let fc = 0.45 * from.min(to) / from;
    let n = (x.len() as f64 / step).floor() as usize;
    let mut out = Vec::with_capacity(n);
    for k in 0..n {
        let t = k as f64 * step;
        let c = t.floor() as i64;
        let mut acc = Complex::new(0f64, 0f64);
        let mut wsum = 0f64;
        for j in c - HALF + 1..=c + HALF {
            if j < 0 || j as usize >= x.len() {
                continue;
            }
            let d = j as f64 - t;
            let sinc = if d.abs() < 1e-12 {
                2.0 * fc
            } else {
                (std::f64::consts::TAU * fc * d).sin() / (std::f64::consts::PI * d)
            };
            let u = (d + HALF as f64) / (2.0 * HALF as f64);
            let w = 0.42 - 0.5 * (std::f64::consts::TAU * u).cos()
                + 0.08 * (2.0 * std::f64::consts::TAU * u).cos();
            let h = sinc * w;
            let v = x[j as usize];
            acc += Complex::new(v.re as f64 * h, v.im as f64 * h);
            wsum += h;
        }
        let g = if wsum.abs() > 1e-12 { 1.0 / wsum } else { 0.0 };
        out.push(Complex::new((acc.re * g) as f32, (acc.im * g) as f32));
    }
    out
}

/// Write cs16 with the peak at 0.9 of full scale.
fn write_cs16(x: &[Complex<f32>], path: &str) {
    use std::io::Write;
    let peak = x
        .iter()
        .map(|v| v.re.abs().max(v.im.abs()))
        .fold(0f32, f32::max)
        .max(1e-12);
    let g = 0.9 * 32767.0 / peak;
    let mut out = Vec::with_capacity(x.len() * 4);
    for v in x {
        for c in [v.re, v.im] {
            out.extend_from_slice(&((c * g).round().clamp(-32768.0, 32767.0) as i16).to_le_bytes());
        }
    }
    std::fs::File::create(path)
        .and_then(|mut f| f.write_all(&out))
        .unwrap_or_else(|e| panic!("write {path}: {e}"));
}

fn signal_variance(x: &[Complex<f32>], threshold_db: f32) -> f64 {
    let thr = 10f32.powf(threshold_db / 20.0);
    let sel: Vec<Complex<f64>> = x
        .iter()
        .filter(|v| v.norm() > thr)
        .map(|v| Complex::new(v.re as f64, v.im as f64))
        .collect();
    assert!(
        !sel.is_empty(),
        "no samples above --threshold-db {threshold_db}; lower it"
    );
    let n = sel.len() as f64;
    let mean = sel.iter().sum::<Complex<f64>>() / n;
    let var = sel.iter().map(|v| (v - mean).norm_sqr()).sum::<f64>() / n;
    assert!(
        var.is_finite() && var > 0.0,
        "signal variance {var}; adjust --threshold-db"
    );
    var
}

fn add_noise(
    x: &[Complex<f32>],
    var: f64,
    ebno_db: f64,
    fs: f64,
    baud: f64,
    seed: u64,
) -> Vec<Complex<f32>> {
    let ebno = 10f64.powf(ebno_db / 10.0);
    let sd = (var * fs / (baud * ebno) / 2.0).sqrt();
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

/// Distinct frames of `kind` the decoder recovers.
fn decode_set(x: &[Complex<f32>], fs: f64, kind: &str, l_band: bool) -> BTreeSet<Vec<u8>> {
    let mut dec = if l_band {
        SondeChannelDecoder::new_l_band(fs, 0.0)
    } else {
        SondeChannelDecoder::new(fs, 0.0)
    }
    .expect("decoder");
    let mut seen = BTreeSet::new();
    // Frames still being read when the capture ends count too.
    let mut frames: Vec<SondeFrame> = x.chunks(8192).flat_map(|c| dec.process_frames(c)).collect();
    frames.extend(dec.finish());
    for f in frames {
        match f {
            SondeFrame::Report(r) if r.kind.starts_with(kind) => {
                // DFM keeps no raw bytes: its time and fix tell frames
                // apart (slow fields such as the battery voltage come
                // from whichever configuration block arrived last).
                // RS92 reports a frame Reed-Solomon could not rebuild by
                // the blocks that check: the bytes of the others are noise,
                // so its key is the checked frame number.
                let mut key = if kind == "rs92" {
                    format!("{:?} {:?}", r.serial, r.frame_num).into_bytes()
                } else if kind == "mrz" {
                    // Only the bytes the CRC covers (and the CRC): noise
                    // in the others changes nothing.
                    match xng_mode_sonde::mrz::crc_len(&r.raw) {
                        Some(n) => r.raw[..n + 5].to_vec(),
                        None => r.raw.clone(),
                    }
                } else if kind == "lms6" && r.raw.starts_with(&[0x24, 0x52]) && r.raw.len() > 3 {
                    // LMS6-1680 sends each subframe twice, byte 3 counting
                    // the copy (31, 32): either copy is the frame.
                    let mut k = r.raw.clone();
                    k[3] = 0;
                    k
                } else if kind == "mts01" && r.raw.len() > 1 {
                    // The byte after the sync is not covered by the CRC.
                    r.raw[1..].to_vec()
                } else {
                    r.raw.clone()
                };
                if key.is_empty() {
                    let fix = r.gps_pos.as_ref().map(|g| (g.lat, g.lon, g.alt_m));
                    // Not the serial: a noisy run may miss the
                    // configuration blocks that carry it.
                    key = format!("{:?} {:?}", r.datetime, fix).into_bytes();
                }
                seen.insert(key);
            }
            SondeFrame::Rs41(d) if kind == "rs41" && d.frame.crc.status => {
                seen.insert(d.frame.frame_num.to_le_bytes().to_vec());
            }
            _ => {}
        }
    }
    seen
}

fn main() {
    let a = parse_args();
    let baud = a.baud.unwrap_or_else(|| default_baud(&a.kind, a.l_band));
    let clean = read_iq(
        &a.input,
        a.cs16,
        (a.skip * a.rate) as usize,
        a.seconds.map(|s| (s * a.rate) as usize),
    );
    let var = signal_variance(&clean, a.threshold_db);
    let ref_set = decode_set(&clean, a.rate, &a.kind, a.l_band);
    let reference = ref_set.len();
    if std::env::var_os("TYPES_SWEEP_DUMP").is_some() {
        for f in &ref_set {
            eprintln!("ref: {}", String::from_utf8_lossy(f));
        }
    }
    let write = |x: &[Complex<f32>], name: &str| {
        if let Some(dir) = &a.write {
            let out = match a.write_rate {
                Some(r) => resample(x, a.rate, r),
                None => x.to_vec(),
            };
            write_cs16(&out, &format!("{dir}/{name}"));
        }
    };
    if let Some(dir) = &a.write {
        std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("mkdir {dir}: {e}"));
    }
    write(&clean, "clean.cs16");
    let seconds = clean.len() as f64 / a.rate;
    if a.json {
        println!(
            "{{\"reference\":{reference},\"seconds\":{seconds:.1},\"kind\":\"{}\",\"baud\":{baud}}}",
            a.kind
        );
    } else {
        println!(
            "# {} kind {} baud {} ({:.0} s), reference {} frames, {} seeds",
            a.input, a.kind, baud, seconds, reference, a.seeds
        );
    }
    let mut points = Vec::new();
    let mut e = a.from;
    while e <= a.to + 1e-9 {
        // Only frames the clean capture also gave count; any other frame
        // the noisy run reports is a miscorrection or a false decode.
        let (mut total, mut wrong) = (0usize, 0usize);
        for s in 0..a.seeds {
            let seed = 1 + s * 1000 + (e * 10.0).round() as u64;
            let noisy = add_noise(&clean, var, e, a.rate, baud, seed);
            write(&noisy, &format!("{}_{e:04.1}dB_s{s}.cs16", a.kind));
            for f in decode_set(&noisy, a.rate, &a.kind, a.l_band) {
                if ref_set.contains(&f) {
                    total += 1;
                } else {
                    wrong += 1;
                    if std::env::var_os("TYPES_SWEEP_DUMP").is_some() {
                        eprintln!("wrong {e}: {}", String::from_utf8_lossy(&f));
                    }
                }
            }
        }
        let avg = total as f64 / a.seeds as f64;
        let per = 1.0 - (avg / reference.max(1) as f64).min(1.0);
        let bad = wrong as f64 / a.seeds as f64;
        if a.json {
            println!(
                "{{\"ebno_db\":{e:.1},\"frames\":{avg:.2},\"reference\":{reference},\"per\":{per:.4},\"wrong\":{bad:.2}}}"
            );
        } else {
            println!("{e:7.1}  {avg:9.2}  {per:.3}  wrong {bad:.2}");
        }
        points.push((e, per));
        e += a.step;
    }
    if a.json {
        return;
    }
    let cross = points.windows(2).find_map(|w| {
        let ((e0, p0), (e1, p1)) = (w[0], w[1]);
        (p0 >= 0.5 && p1 < 0.5).then(|| e0 + (p0 - 0.5) / (p0 - p1) * (e1 - e0))
    });
    match cross {
        Some(c) => println!("# PER 0.5 at Eb/N0 {c:.2} dB"),
        None => println!("# PER 0.5 crossing not in range"),
    }
}
