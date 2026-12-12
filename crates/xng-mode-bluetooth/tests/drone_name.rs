//! A drone flown over Bluetooth LE is named from the device name it
//! advertises. The first PDU is a real one: a Parrot Mambo, demodulated by
//! this crate from the Tampere University recording
//! `Parrot_mambo_control_2G` (doi:10.5281/zenodo.4264467, CC BY 4.0). The
//! second, from the same recording, is a Windows PC nearby.

use xng_mode_bluetooth::ble::{AdvReport, Phy};
use xng_mode_bluetooth::{ble_drone_sighting, PROTOCOL_BLE_DRONE};
use xng_types::{AppInfo, MessageBody, Provenance, SignalQuality, StationIdentity};

const MAMBO: &str = "422322e6a5a83ad00201060bff4300cf190b09030001000d094d616d626f5f363735333933";
const WINDOWS_PC: &str = "4225b451da40f52c1eff060001092002f0ebe64d9853d9f429f66a84ea01a3a898ee782094f5ae";

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn sighting(pdu: &str, crc_ok: bool) -> Option<xng_types::Message> {
    let report = AdvReport::from_pdu(&unhex(pdu), 37, Phy::Le1M, crc_ok, Some(-20.0)).unwrap();
    let source = Provenance { station: StationIdentity::new("TEST"), app: AppInfo::xng(), sdr: None, channel: None };
    ble_drone_sighting(&report, 2_402_000_000, SignalQuality::default(), source)
}

#[test]
fn a_real_mambo_advertisement_is_a_drone_sighting() {
    let m = sighting(MAMBO, true).expect("Mambo named");
    assert!(m.decode.crc_ok);
    let MessageBody::Drone { protocol, kind, details } = &m.body else { panic!("not a drone message") };
    assert_eq!((protocol.as_str(), kind.as_str()), (PROTOCOL_BLE_DRONE, "sighting"));
    assert_eq!(details["id"], "d0:3a:a8:a5:e6:22");
    assert_eq!(details["manufacturer"], "Parrot");
    assert_eq!(details["model"], "Mambo");
    assert_eq!(details["matched_by"], "name");
    assert_eq!(details["emergency"], false);
    assert_eq!(details["link"]["name"], "Mambo_675393");
}

#[test]
fn other_devices_and_bad_packets_are_not() {
    assert!(sighting(WINDOWS_PC, true).is_none());
    assert!(sighting(MAMBO, false).is_none());
}
