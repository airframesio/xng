//! The PDU layer against Wireshark.
//!
//! `fixtures/ext_adv_corpus.pcap` holds 400 extended advertising packets on
//! all four PHYs (written by `examples/ble5_corpus.rs gen`), and
//! `fixtures/ext_adv_corpus.tshark.tsv` is what tshark 4.2.2 dissected from
//! that file (`bench/ble5/compare.sh --expected`). xng must read every
//! field the same way, and agree on which CRCs are wrong.

use xng_mode_ble5::ll::Phy;
use xng_mode_ble5::pdu::PduKind;
use xng_mode_ble5::{pcap, ExtAdvReport};

const PCAP: &[u8] = include_bytes!("fixtures/ext_adv_corpus.pcap");
const TSHARK: &str = include_str!("fixtures/ext_adv_corpus.tshark.tsv");

#[test]
fn every_field_matches_tshark() {
    let packets = pcap::read(PCAP).unwrap();
    let expected: Vec<&str> = TSHARK.lines().collect();
    assert_eq!(packets.len(), 400);
    assert_eq!(packets.len(), expected.len());
    let mut wrong = Vec::new();
    for (i, (p, want)) in packets.iter().zip(&expected).enumerate() {
        let got = pcap::summary_row(i + 1, p);
        if got != *want {
            wrong.push(format!("tshark: {want}\n   xng: {got}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of 400 differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn corpus_covers_the_format() {
    let packets = pcap::read(PCAP).unwrap();
    let bad_crc = packets.iter().filter(|p| !p.crc_ok).count();
    assert!(bad_crc >= 5, "bad CRCs in the corpus: {bad_crc}");
    let reports: Vec<ExtAdvReport> = packets
        .into_iter()
        .filter(|p| p.crc_ok)
        .map(|p| ExtAdvReport::from_packet(p).expect("every good packet parses"))
        .collect();
    for phy in [Phy::Le1M, Phy::Le2M, Phy::CodedS2, Phy::CodedS8] {
        assert!(
            reports.iter().filter(|r| r.packet.phy == phy).count() > 40,
            "{phy:?}"
        );
    }
    for kind in [PduKind::AdvExtInd, PduKind::AuxAdvInd, PduKind::AuxChainInd] {
        assert!(reports.iter().any(|r| r.kind == kind), "{kind:?}");
    }
    let ext = |f: fn(&xng_mode_ble5::pdu::ExtPayload) -> bool| {
        reports
            .iter()
            .filter(|r| r.ext.as_ref().is_some_and(f))
            .count()
    };
    assert!(ext(|e| e.sync_info.is_some()) >= 10);
    assert!(ext(|e| e.target_a.is_some()) >= 20);
    assert!(ext(|e| e.cte_info.is_some()) >= 5);
    assert!(
        ext(|e| e.aux_ptr.is_some_and(|p| p.offset_us > 245_700)) >= 20,
        "300 µs offset units"
    );
    // Every report turns into message details without panicking.
    for r in &reports {
        assert!(r.details().is_object());
    }
}

/// The full corpus lives in airframesio/xng-corpus under `iq/ble5/`: every
/// `NAME.pcap` or `NAME.pcapng` there with a `NAME.tshark.tsv` beside it must read the same
/// way. Skipped unless `XNG_CORPUS` points at a clone of that repo.
#[test]
fn xng_corpus_pcaps_match_tshark() {
    let Some(root) = std::env::var_os("XNG_CORPUS") else {
        eprintln!("XNG_CORPUS not set: skipping the full corpus");
        return;
    };
    let dir = std::path::Path::new(&root).join("iq/ble5");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        eprintln!("{} not found: skipping", dir.display());
        return;
    };
    let mut checked = 0;
    let mut damaged = 0;
    for path in entries.flatten().map(|e| e.path()) {
        let ext = path.extension().and_then(|e| e.to_str());
        if !matches!(ext, Some("pcap" | "pcapng")) {
            continue;
        }
        let Ok(want) = std::fs::read_to_string(path.with_extension("tshark.tsv")) else {
            continue;
        };
        let bytes = std::fs::read(&path).unwrap();
        assert!(
            !bytes.starts_with(b"version https://git-lfs"),
            "{} is an LFS pointer (run git lfs pull)",
            path.display()
        );
        let packets = pcap::read(&bytes).unwrap();
        let want: Vec<&str> = want.lines().collect();
        assert_eq!(packets.len(), want.len(), "{}", path.display());
        for (i, (p, w)) in packets.iter().zip(&want).enumerate() {
            let got = pcap::summary_row(i + 1, p);
            // A packet whose CRC fails here has no right reading: tshark
            // trusts an nRF Sniffer's own verdict instead of recomputing,
            // and dissects the damaged bytes anyway.
            if got != *w && !p.crc_ok {
                damaged += 1;
                continue;
            }
            assert_eq!(got, *w, "{} packet {}", path.display(), i + 1);
        }
        checked += packets.len();
    }
    eprintln!(
        "checked {checked} corpus packets against tshark ({damaged} damaged ones read differently)"
    );
}
