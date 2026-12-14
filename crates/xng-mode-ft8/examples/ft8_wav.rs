//! Decode 12 kHz mono 16-bit WAV files, one period each, printing the
//! decodes in the layout of WSJT-X's `jt9`.
//!
//! `cargo run --release -p xng-mode-ft8 --example ft8_wav -- [--ft4] [--live] FILE.wav ...`

use xng_mode_ft8::{Aid, Options, Protocol, Session, SlotDecoder};

fn read_wav(path: &str) -> Vec<f32> {
    let b = std::fs::read(path).expect("read wav");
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
    Vec::new()
}

fn main() {
    let mut protocol = Protocol::Ft8;
    let ft4 = std::env::args().any(|a| a == "--ft4");
    let mut options = Options::max_for(if ft4 { Protocol::Ft4 } else { Protocol::Ft8 });
    let mut files = Vec::new();
    let mut verbose = false;
    let mut no_history = false;
    let mut seq = false;
    for a in std::env::args().skip(1) {
        if let Some((k, v)) = a.strip_prefix("--").and_then(|x| x.split_once('=')) {
            match k {
                "osd-sets" => options.osd_sets = v.parse().unwrap(),
                "snaps" => options.osd_snapshots = v.parse().unwrap(),
                "osd" => options.osd_order = v.parse().unwrap(),
                "cands" => options.max_candidates = v.parse().unwrap(),
                "passes" => options.max_passes = v.parse().unwrap(),
                "sync-min" => options.sync_min = v.parse().unwrap(),
                _ => panic!("unknown option {k}"),
            }
            continue;
        }
        match a.as_str() {
            "--ft4" => protocol = Protocol::Ft4,
            "--live" => options = Options::live(),
            "-v" => verbose = true,
            "--no-history" => no_history = true,
            "--seq" => seq = true,
            _ => files.push(a),
        }
    }
    let dec = SlotDecoder::new(protocol, options);
    let mut session = Session::new();
    let mut next_slot = 0i64;
    for f in &files {
        let audio = read_wav(f);
        let stem = std::path::Path::new(f)
            .file_stem()
            .unwrap()
            .to_string_lossy();
        let tag = stem.rsplit('_').next().unwrap_or("000000").to_string();
        // Consecutive periods when the file names are WSJT-X times
        // (YYMMDD_HHMMSS); otherwise every file stands alone.
        let slot = match (stem.len() == 13 && !seq, tag.parse::<u64>()) {
            (true, Ok(t)) => {
                let secs = (t / 10000) * 3600 + (t / 100 % 100) * 60 + t % 100;
                (secs as f64 / protocol.period_s()).floor() as i64
            }
            _ => {
                next_slot += if seq { 1 } else { 10 };
                next_slot
            }
        };
        let mut d = dec.decode_slot(
            &audio,
            if no_history { None } else { Some(slot) },
            &mut session,
        );
        d.sort_by(|a, b| a.freq_hz.total_cmp(&b.freq_hz));
        for x in &d {
            let extra = if verbose {
                format!(
                    "  [p{} e{} d{:.3} m{:.2} s{} {}{}]",
                    x.pass,
                    x.hard_errors,
                    x.distance,
                    x.margin.min(99.0),
                    x.sync_ok,
                    if x.osd { "osd" } else { "bp" },
                    match x.aid {
                        Aid::None => "",
                        Aid::Cq => " ap",
                        Aid::History => " hist",
                    }
                )
            } else {
                String::new()
            };
            println!(
                "{tag} {:3.0} {:4.1} {:4.0} ~  {}{extra}",
                x.snr_db, x.dt_s, x.freq_hz, x.message.text
            );
        }
        println!("<DecodeFinished> {}", d.len());
    }
}
