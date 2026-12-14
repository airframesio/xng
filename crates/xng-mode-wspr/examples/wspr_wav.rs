//! Decode WSPR recordings (12 kHz 16-bit mono WAV, one two-minute period
//! each, starting at the even minute) and print one line per decode in the
//! layout `wsprd` uses.
//!
//! `wspr_wav [--live] [--no-history] [-v] [-f DIAL_MHZ] FILE.wav...`
//!
//! The files are decoded in the order given, with memory of earlier ones;
//! a line `<DecodeFinished>` ends each file's output.

use xng_mode_wspr::{Aid, Decoder, Options, Session};

fn read_wav(path: &str) -> Vec<f32> {
    let b = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let mut pos = 12;
    while pos + 8 <= b.len() {
        let len = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if &b[pos..pos + 4] == b"data" {
            let end = (pos + 8 + len).min(b.len());
            return b[pos + 8..end]
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                .collect();
        }
        pos += 8 + len + (len & 1);
    }
    panic!("{path}: no data chunk");
}

fn main() {
    let mut options = Options::max();
    let (mut verbose, mut history, mut dial) = (false, true, 0f64);
    let mut files = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--live" => options = Options::live(),
            "--no-history" => history = false,
            "-v" => verbose = true,
            "-f" => {
                dial = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .expect("-f DIAL_MHZ")
            }
            s if s.starts_with("--passes=") => options.max_passes = s[9..].parse().unwrap(),
            s if s.starts_with("--cands=") => options.max_candidates = s[8..].parse().unwrap(),
            s if s.starts_with("--moves=") => options.max_moves = s[8..].parse().unwrap(),
            s if s.starts_with("--sync-deep=") => options.sync_deep = s[12..].parse().unwrap(),
            s if s.starts_with("--sync-min=") => options.sync_min = s[11..].parse().unwrap(),
            s if s.starts_with("--decoys=") => options.decoys = s[9..].parse().unwrap(),
            "--scramble" => options.scramble = true,
            s if s.starts_with("--history-z=") => options.history_z = s[12..].parse().unwrap(),
            s if s.starts_with("--blocks=") => {
                options.blocks = s[9..]
                    .split(',')
                    .map(|x| x.parse::<usize>().unwrap())
                    .map(|v| {
                        if (10..20).contains(&v) {
                            (v - 10, true)
                        } else {
                            (v, false)
                        }
                    })
                    .collect()
            }
            _ => files.push(a),
        }
    }
    let decoder = Decoder::new(options);
    let mut session = Session::new();
    for (k, f) in files.iter().enumerate() {
        let audio = read_wav(f);
        let stem = std::path::Path::new(f)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let tag = stem.rsplit('_').next().unwrap_or("0000");
        let out = decoder.decode_period(&audio, history.then_some(k as i64), &mut session);
        for d in &out {
            let extra = if verbose {
                format!(
                    "  [p{} b{} sync {:.2} z {:.1} z1 {:.1} zmin {:.1} moves {}{}]",
                    d.pass,
                    d.block,
                    d.sync,
                    d.z,
                    d.z1,
                    d.zmin,
                    d.moves,
                    if d.aid == Aid::History { " hist" } else { "" }
                )
            } else {
                String::new()
            };
            println!(
                "{tag} {:3.0} {:4.1} {:10.6} {:2.0}  {}{extra}",
                d.snr_db,
                d.dt_s,
                dial + d.freq_hz / 1e6,
                d.drift_hz,
                d.message.text
            );
        }
        println!("<DecodeFinished> {}", out.len());
    }
}
