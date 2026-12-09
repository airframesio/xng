//! Off-air corpus gate: decode every recording listed in
//! `tests/corpus.tsv` that is present and require at least the listed
//! number of checked records.
//!
//! The recordings are not in the repository. They live in the corpus
//! repo (airframesio/xng-corpus, `iq/dji-droneid/`): set `XNG_CORPUS` to
//! a clone of it and they are read from there. Without it,
//! `bench/fetch-droneid.sh` downloads the public ones into
//! `bench/data/droneid/`. `XNG_DRONEID_CORPUS` names any other folder.
//! Recordings that are absent are skipped, so this passes (vacuously) on
//! a fresh checkout; set `XNG_DRONEID_CORPUS_REQUIRED=1` to fail instead.
//! The checks that always run in CI are the off-air frames in
//! `tests/vectors.rs` and the modem loopback in `tests/loopback.rs`.

use num_complex::Complex;
use std::path::PathBuf;
use xng_mode_droneid::{scan, DroneIdDecoder};

type C32 = Complex<f32>;

struct Entry {
    file: String,
    rate: f64,
    /// Channel offset from the recording's center, or None to search.
    offset: Option<f64>,
    min_records: usize,
    serial: String,
}

fn manifest() -> Vec<Entry> {
    include_str!("corpus.tsv")
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            assert!(c.len() >= 6, "bad corpus line: {l}");
            Entry {
                file: c[0].to_string(),
                rate: c[2].parse().expect("rate"),
                offset: (c[3] != "auto").then(|| c[3].parse().expect("offset")),
                min_records: c[4].parse().expect("count"),
                serial: c[5].to_string(),
            }
        })
        .collect()
}

fn corpus_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("XNG_DRONEID_CORPUS") {
        return PathBuf::from(d);
    }
    if let Some(d) = std::env::var_os("XNG_CORPUS") {
        return PathBuf::from(d).join("iq/dji-droneid");
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bench/data/droneid")
}

fn load_cf32(path: &std::path::Path) -> Vec<C32> {
    std::fs::read(path)
        .unwrap()
        .chunks_exact(8)
        .map(|c| {
            C32::new(
                f32::from_le_bytes(c[..4].try_into().unwrap()),
                f32::from_le_bytes(c[4..].try_into().unwrap()),
            )
        })
        .collect()
}

#[test]
fn corpus_decode_counts() {
    let required = std::env::var_os("XNG_DRONEID_CORPUS_REQUIRED").is_some();
    let dir = corpus_dir();
    for e in manifest() {
        let path = dir.join(&e.file);
        if !path.exists() {
            assert!(!required, "corpus recording missing: {}", path.display());
            eprintln!("skipping {} (not fetched)", e.file);
            continue;
        }
        let iq = load_cf32(&path);
        let offsets = match e.offset {
            Some(o) => vec![o],
            None => scan::find_offsets(&iq, e.rate, 4),
        };
        let mut records = 0;
        for off in offsets {
            let Ok(mut dec) = DroneIdDecoder::new(e.rate, off) else {
                continue;
            };
            let mut bursts = Vec::new();
            for chunk in iq.chunks(1 << 18) {
                bursts.extend(dec.process(chunk));
            }
            bursts.extend(dec.flush());
            for b in bursts.iter().filter(|b| b.decoded()) {
                let json = b
                    .record
                    .as_ref()
                    .unwrap()
                    .to_json(xng_mode_droneid::frame::Transport::OcuSync);
                assert_eq!(
                    json["serial"],
                    e.serial.as_str(),
                    "{}: unexpected serial",
                    e.file
                );
                records += 1;
            }
        }
        eprintln!("{}: {records} record(s), floor {}", e.file, e.min_records);
        assert!(
            records >= e.min_records,
            "{}: decoded {records}, expected at least {}",
            e.file,
            e.min_records
        );
    }
}
