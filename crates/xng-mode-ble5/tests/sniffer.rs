//! A real long-range capture, read as a sniffer delivers it.
//!
//! `fixtures/odid_bt5_lr_slice.pcapng` is the first 40 packets of
//! `odid_bt5_lr_sample.pcapng` from opendroneid/wireshark-dissector
//! (Apache-2.0): an nRF Sniffer capture (link type 272, protocol 3) of a
//! Remote ID transmitter advertising on LE Coded S=8. The sniffer itself
//! marked 6 of the 40 as damaged. The whole capture is in
//! airframesio/xng-corpus under `iq/ble5/`.

use xng_mode_ble5::capture::{Decoded, Reader, Session};
use xng_mode_ble5::ll::Phy;
use xng_mode_ble5::pdu::PduKind;
use xng_mode_ble5::{pcap, to_message};
use xng_types::{AppInfo, MessageBody, Mode, Provenance, StationIdentity};

const SLICE: &[u8] = include_bytes!("fixtures/odid_bt5_lr_slice.pcapng");

#[test]
fn real_coded_phy_packets_verify() {
    let packets = pcap::read(SLICE).unwrap();
    assert_eq!(packets.len(), 40);
    // The same 34 the sniffer's own CRC flag passes.
    assert_eq!(packets.iter().filter(|p| p.crc_ok).count(), 34);
    for p in packets.iter().filter(|p| p.crc_ok) {
        assert_eq!(p.phy, Phy::CodedS8);
        assert!(p.channel < 37, "secondary channel, got {}", p.channel);
        assert!(p.rssi_dbfs < -20.0 && p.rssi_dbfs > -110.0);
        assert_eq!(p.pdu[0] & 0x0F, 7);
    }
}

#[test]
fn real_capture_becomes_drone_messages() {
    let mut session = Session::new();
    let mut drones = 0;
    let mut empty = 0;
    let mut serial = None;
    for rec in Reader::new(SLICE) {
        let rec = rec.unwrap();
        for d in session.push(&rec) {
            let Decoded::Bt5(r) = d else {
                panic!("no Bluetooth 4 advertising in this capture")
            };
            assert_eq!(r.kind, PduKind::AuxAdvInd);
            assert!(r.remote_id().is_some());
            let source = Provenance {
                station: StationIdentity::new("T"),
                app: AppInfo::xng(),
                sdr: None,
                channel: None,
            };
            let m = to_message(&r, chrono::Utc::now(), source);
            assert_eq!(m.mode, Mode::Ble5);
            // The transmitter starts with message packs that hold no
            // messages: those stay plain advertising reports.
            let MessageBody::Drone {
                protocol, details, ..
            } = &m.body
            else {
                assert!(matches!(m.body, MessageBody::Bluetooth { .. }));
                empty += 1;
                continue;
            };
            assert_eq!(protocol, "open_drone_id");
            assert_eq!(details["link"]["phy"], "LE Coded S=8");
            if let Some(s) = details.get("serial").and_then(|s| s.as_str()) {
                serial = Some(s.to_string());
            }
            drones += 1;
        }
    }
    eprintln!("drones {drones} empty {empty}");
    assert_eq!(drones + empty, 34);
    assert_eq!(session.stats.crc_failures, 6);
    assert!(
        serial.is_some(),
        "the transmitter's serial number is decoded"
    );
}
