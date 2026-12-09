//! Frame extraction from the Open Drone ID project's public sample
//! captures (opendroneid/wireshark-dissector, Apache-2.0; see
//! tests/data/LICENSE-APACHE-opendroneid).

use xng_wifi::pcap::PcapReader;
use xng_wifi::{vendor_ies, SUBTYPE_ACTION, SUBTYPE_BEACON, TYPE_MGMT};

fn frames(name: &str) -> Vec<xng_wifi::WifiFrame> {
    let path = format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"));
    PcapReader::open(path).unwrap().frames().map(Result::unwrap).collect()
}

#[test]
fn beacon_sample_frames_and_metadata() {
    let frames = frames("odid_wifi_bcn_sample.pcap");
    assert_eq!(frames.len(), 21);
    for f in &frames {
        let mac = f.mac().unwrap();
        assert_eq!((mac.frame_type, mac.subtype), (TYPE_MGMT, SUBTYPE_BEACON));
        assert_eq!(mac.addr2, [0x84, 0xcc, 0xa8, 0x60, 0x43, 0x24]);
        assert_eq!(f.frequency_hz, Some(2_437_000_000));
        assert_eq!(f.channel, Some(6));
        assert_eq!(f.rate_kbps, Some(1000));
        assert!(f.rssi_dbm.unwrap() < 0);
        let ie = f.beacon_ies().unwrap();
        assert_eq!(xng_wifi::ssid(ie).as_deref(), Some("GBR-OP-123ABCD"));
        assert_eq!(xng_wifi::ds_channel(ie), Some(6));
        let rid: Vec<_> =
            vendor_ies(ie).filter(|(oui, t, _)| *oui == [0xfa, 0x0b, 0xbc] && *t == 0x0d).collect();
        assert_eq!(rid.len(), 1);
        // counter, then a message pack header: type 0xF, 25-byte messages.
        assert_eq!(rid[0].2[1] >> 4, 0xF);
        assert_eq!(rid[0].2[2], 25);
    }
    // Capture timestamps are increasing.
    assert!(frames.windows(2).all(|w| w[0].timestamp <= w[1].timestamp));
}

#[test]
fn nan_sample_yields_action_frames_and_sync_beacons() {
    let frames = frames("odid_wifi_sample.pcap");
    assert_eq!(frames.len(), 63);
    let actions = frames
        .iter()
        .filter(|f| f.mac().is_some_and(|m| m.subtype == SUBTYPE_ACTION))
        .filter(|f| {
            // Public action, vendor specific, Wi-Fi Alliance NAN.
            f.mgmt_body().is_some_and(|b| b.starts_with(&[0x04, 0x09, 0x50, 0x6f, 0x9a, 0x13]))
        })
        .count();
    let beacons =
        frames.iter().filter(|f| f.mac().is_some_and(|m| m.subtype == SUBTYPE_BEACON)).count();
    assert!(actions > 0 && beacons > 0, "{actions} action, {beacons} beacon");
    assert_eq!(actions + beacons, 63);
}
