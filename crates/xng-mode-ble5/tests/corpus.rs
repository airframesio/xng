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
