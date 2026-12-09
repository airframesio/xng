//! ATN Baseline 1 CPDLC message element tables.
//!
//! `UPLINK_ELEMENTS` / `DOWNLINK_ELEMENTS` give each element's name, its
//! argument type and the standard phraseology, by CHOICE index, generated
//! from the ICAO Doc 9880 module in docs/asn1/atn-cpdlc.asn. Messages are
//! decoded by the table-driven PER decoder ([`crate::asn1per`]) and turned
//! into text by [`crate::cpdlc_text`].

include!("atn_cpdlc_tables.rs");

/// Build a protected-mode downlink WILCO (dM0NULL) APDU for cross-module
/// (COTP reassembly pipeline) tests. Hand-assembled unaligned-PER per the
/// ICAO Doc 9880 module,
#[cfg(test)]
pub(crate) fn build_downlink_wilco_for_test() -> Vec<u8> {
    fn push(bits: &mut Vec<u8>, v: u64, n: usize) {
        for k in (0..n).rev() {
            bits.push(((v >> k) & 1) as u8);
        }
    }
    let mut m = Vec::new();
    push(&mut m, 0, 1); // msgRef absent
    push(&mut m, 0, 1); // logicalAck default
    push(&mut m, 12, 6); // msg id 12
    push(&mut m, (2026 - 1996) as u64, 7); // year
    push(&mut m, 6 - 1, 4); // month
    push(&mut m, 11 - 1, 5); // day
    push(&mut m, 1, 5); // hours
    push(&mut m, 22, 6); // minutes
    push(&mut m, 33, 6); // seconds
    push(&mut m, 0, 1); // no constrainedData
    push(&mut m, 0, 3); // 1 element
    push(&mut m, 0, 1); // element CHOICE not extended
    push(&mut m, 0, 7); // dM0NULL (WILCO)
    let inner_bits = m.len();
    let mut o = Vec::new();
    push(&mut o, 0, 1); // CHOICE not extended
    push(&mut o, 3, 2); // aircraft send
    push(&mut o, 0, 1); // sequence not extended
    push(&mut o, 0, 1); // no algorithmIdentifier
    push(&mut o, 1, 1); // protectedMessage present
    push(&mut o, 0, 1); // length short form
    push(&mut o, inner_bits as u64, 7);
    o.extend(&m);
    push(&mut o, 0, 1); // integrityCheck length determinant
    push(&mut o, 0, 7); // integrityCheck length 0
    o.chunks(8)
        .map(|c| {
            c.iter()
                .enumerate()
                .fold(0u8, |v, (i, &b)| v | (b << (7 - i)))
        })
        .collect()
}
