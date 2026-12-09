//! IQ to drone: Bluetooth 4 Remote ID advertisements, GFSK-modulated, through
//! the LE 1M receiver and the Remote ID layer. The messages are the ones in
//! the real long range capture; the modulator is `xng-mode-bluetooth`'s, so
//! this checks the join between the crates, not the demodulator's sensitivity
//! (that is measured in `xng-mode-bluetooth`).

use num_complex::Complex;
use xng_mode_bluetooth::ble::{build_adv_pdu, demod::air_bits, PduType};
use xng_mode_bluetooth::gfsk::modulate;
use xng_mode_rid_bt::RidBtChannelDecoder;
use xng_types::{AppInfo, MessageBody, Mode, Provenance, StationIdentity};

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// A tiny deterministic noise source.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 / (1u64 << 24) as f32) - 0.5
    }
}

fn capture(events: &[(u8, Vec<u8>)], channel: u8, sps: usize) -> Vec<Complex<f32>> {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut iq = Vec::new();
    let mut gap = |iq: &mut Vec<Complex<f32>>, n: usize| {
        iq.extend((0..n).map(|_| Complex::new(rng.next() * 0.01, rng.next() * 0.01)));
    };
    gap(&mut iq, 4000 * sps);
    for (counter, msg) in events {
        let mut ad = vec![0x1E, 0x16, 0xFA, 0xFF, 0x0D, *counter];
        ad.extend_from_slice(msg);
        let pdu = build_adv_pdu(
            PduType::AdvNonconnInd,
            true,
            &[0xC0, 0xFF, 0xEE, 0x12, 0x34, 0x56],
            &ad,
        );
        iq.extend(modulate(&air_bits(channel, &pdu), sps, 0.5, 0.5));
        gap(&mut iq, 3000 * sps);
    }
    iq
}

#[test]
fn bt4_remote_id_from_iq() {
    let expected: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/tests/data/synthetic.expected.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap(),
    )
    .unwrap();
    // The seven distinct messages of the corpus: Basic ID, Location, Self ID,
    // System, Operator ID.
    let events: Vec<(u8, Vec<u8>)> = expected["bt4_legacy_btmon.btsnoop"]["frames"]
        .as_array()
        .unwrap()
        .iter()
        .take(7)
        .enumerate()
        .map(|(i, f)| (i as u8, hex(f["payload"].as_str().unwrap())))
        .collect();
    let source = Provenance {
        station: StationIdentity::new("TEST"),
        app: AppInfo::xng(),
        sdr: None,
        channel: None,
    };

    for (rate, sps) in [(4_000_000.0, 4), (2_000_000.0, 2)] {
        let iq = capture(&events, 37, sps);
        let mut dec = RidBtChannelDecoder::new(rate, 0.0, 2_402_000_000).unwrap();
        let mut msgs = Vec::new();
        // Arbitrary block sizes, as a live capture delivers them.
        for block in iq.chunks(65_536) {
            msgs.extend(dec.process(block, &source));
        }
        msgs.extend(dec.flush(&source));
        assert_eq!(msgs.len(), events.len(), "{sps} samples per symbol");
        assert_eq!(dec.stats().frames, 7);
        assert_eq!(dec.stats().missed, 0);

        let kinds: Vec<&str> = msgs
            .iter()
            .map(|m| match &m.body {
                MessageBody::Drone { kind, .. } => kind.as_str(),
                _ => panic!("not a drone message"),
            })
            .collect();
        assert_eq!(kinds[0], "basic_id");
        assert!(kinds.contains(&"location") && kinds.contains(&"operator_id"));
        let last = msgs.last().unwrap();
        assert_eq!(last.mode, Mode::RidBt);
        let MessageBody::Drone { details, .. } = &last.body else {
            unreachable!()
        };
        assert_eq!(details["id"], "SSEVTFG93700070");
        assert_eq!(details["transport"], "bt_legacy");
        assert_eq!(details["sender"], "c0:ff:ee:12:34:56");
        assert_eq!(details["link"]["channel"], 37);
        assert_eq!(details["link"]["phy"], "le_1m");
        assert_eq!(details["link"]["address_type"], "random_static");
        assert_eq!(details["operator"]["id"], "FIN87astrdge12kxyz8");
        assert!(last.signal.snr_db.is_some());
    }

    // A channel that is not Bluetooth is refused with a reason.
    assert!(RidBtChannelDecoder::new(4_000_000.0, 0.0, 2_403_000_000).is_err());
    assert!(RidBtChannelDecoder::new(1_000_000.0, 0.0, 2_402_000_000).is_err());
}
