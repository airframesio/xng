//! SRS-C50 packet test on real packets.
//!
//! `tests/data/srsc50_packets.txt` holds 151 checked packets (hex) that
//! `examples/audio_file.rs` decodes from `SRSC50.wav`, FM audio of a
//! Meteolabor SRS-C50 launched from Payerne on 2019-07-18, posted to
//! projecthorus/radiosonde_auto_rx issue #170 (xng-corpus
//! `sonde-samples-v2`). The whole recording gives 1031 packets and 60
//! positions from the audio, 64 through the channel decoder.

use xng_mode_sonde::srs::{packet_ok, SrsDecoder};

fn packets() -> Vec<Vec<u8>> {
    include_str!("data/srsc50_packets.txt")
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
fn every_packet_passes_its_checksum() {
    let ps = packets();
    assert_eq!(ps.len(), 151);
    assert!(ps.iter().all(|p| packet_ok(p)));
}

#[test]
fn positions_follow_the_balloon() {
    let mut d = SrsDecoder::new(48_000.0);
    let rs: Vec<_> = packets()
        .iter()
        .filter_map(|p| d.handle_packet(p))
        .collect();
    assert!(rs.len() >= 8, "{}", rs.len());
    for r in &rs {
        assert_eq!(r.kind, "srsc50");
        let g = r.gps_pos.as_ref().unwrap();
        // About 40 km northeast of Payerne at 24-25 km altitude.
        assert!(
            (47.0..47.3).contains(&g.lat) && (9.0..9.2).contains(&g.lon),
            "{g:?}"
        );
        assert!((24_000.0..26_000.0).contains(&g.alt_m), "{g:?}");
        assert_eq!(
            r.datetime.unwrap().format("%Y-%m-%d").to_string(),
            "2019-07-18"
        );
        let t = r.temp_c.unwrap();
        assert!((-55.0..-40.0).contains(&t), "{t}");
    }
    // The serial (packet 0x64, 0x09A4) arrives partway through.
    assert!(rs.iter().any(|r| r.serial.as_deref() == Some("2468")));
}
