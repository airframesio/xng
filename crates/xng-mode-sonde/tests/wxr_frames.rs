//! WxR-301D frame test on real frames.
//!
//! `tests/data/wxr301d_frames.txt` holds 160 checked frames (hex, id 1 and
//! id 2 in turn) that `examples/audio_file.rs` decodes from two FM audio
//! recordings of Weathex WxR-301D sondes in Malaysia (401.1 MHz,
//! 2023-08-13 and 2023-08-15), shared for decoder development in rs1729/RS
//! issue #55 (xng-corpus `sonde-samples-v2`). The whole recordings give
//! 189 and 174 positions from the audio, and 189 through the channel
//! decoder from the first one modulated as FM IQ.

use chrono::NaiveDate;
use xng_mode_sonde::wxr::{decode, frame_ok, head, Variant, FRAME_LEN};

fn frames() -> Vec<Vec<u8>> {
    include_str!("data/wxr301d_frames.txt")
        .lines()
        .map(|l| {
            (0..l.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&l[i..i + 2], 16).unwrap())
                .collect()
        })
        .collect()
}

#[test]
fn every_frame_passes_its_check_bytes() {
    let fs = frames();
    assert_eq!(fs.len(), 160);
    assert!(fs
        .iter()
        .all(|f| f.len() == FRAME_LEN && frame_ok(f, Variant::Plain)));
}

#[test]
fn gps_frames_give_positions_in_malaysia() {
    let day = NaiveDate::from_ymd_opt(2023, 8, 14);
    let mut serials = std::collections::BTreeSet::new();
    let mut n = 0;
    let mut last: Option<(u32, u16, i64)> = None;
    for f in frames() {
        let h = head(&f, Variant::Plain);
        serials.insert(h.serial);
        if h.id != 2 {
            continue;
        }
        let r = decode(&f, Variant::Plain, day).unwrap();
        let p = r.gps_pos.expect("position");
        assert!((2.0..4.0).contains(&p.lat), "{}", p.lat);
        assert!((101.0..102.0).contains(&p.lon), "{}", p.lon);
        assert!((0.0..40_000.0).contains(&p.alt_m), "{}", p.alt_m);
        // One GPS frame per second: counter and time step together.
        let t = r.datetime.unwrap().timestamp();
        if let Some((s, c, lt)) = last {
            if s == h.serial && h.counter == c + 1 {
                assert_eq!((t - lt).rem_euclid(86_400), 1);
            }
        }
        last = Some((h.serial, h.counter, t));
        n += 1;
    }
    assert_eq!(n, 80);
    assert_eq!(
        serials.into_iter().collect::<Vec<_>>(),
        [2302105653, 2302105671]
    );
}
