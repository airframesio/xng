//! Wi-Fi drones recognised by their maker, on beacons received off air.
//!
//! `data/drone_ap_beacons.hex` holds three beacons (MPDU without FCS, one
//! per line) that xng's own 802.11 receivers demodulated from the Tampere
//! University recordings (Vuorenmaa et al., doi:10.5281/zenodo.4264467,
//! CC BY 4.0): a Parrot Disco at 2.4 GHz (OFDM), a Parrot Mambo's camera
//! at 2.4 GHz (DSSS) and a Yuneec Typhoon H's camera at 5.7 GHz (OFDM).

use serde_json::Value;
use xng_mode_rid_wifi::{RidWifiDecoder, PROTOCOL_WIFI_DRONE};
use xng_types::{AppInfo, MessageBody, Provenance, StationIdentity};
use xng_wifi::WifiFrame;

fn beacons() -> Vec<Vec<u8>> {
    include_str!("data/drone_ap_beacons.hex")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| (0..l.len() / 2).map(|i| u8::from_str_radix(&l[2 * i..2 * i + 2], 16).unwrap()).collect())
        .collect()
}

fn source() -> Provenance {
    Provenance { station: StationIdentity::new("TEST"), app: AppInfo::xng(), sdr: None, channel: None }
}

#[test]
fn real_drone_access_points_are_named() {
    let mut dec = RidWifiDecoder::new();
    let src = source();
    let want = [
        ("a0:14:3d:c7:52:95", "Parrot", "Disco", "DISCO-012756", "ssid+oui"),
        ("84:20:96:90:d2:1b", "Parrot", "Mambo", "Mambo_675393", "ssid"),
        ("00:e0:6d:72:1a:b4", "Yuneec", "CGO3+ camera (Typhoon H)", "CGO3P_721AB4", "ssid"),
    ];
    for (bytes, (id, maker, model, ssid, by)) in beacons().into_iter().zip(want) {
        let frame = WifiFrame::bare(bytes);
        let msgs = dec.handle_frame(&frame, Some(-20.0), &src);
        assert_eq!(msgs.len(), 1, "{ssid}");
        let MessageBody::Drone { protocol, kind, details } = &msgs[0].body else { panic!("not a drone message") };
        assert_eq!((protocol.as_str(), kind.as_str()), (PROTOCOL_WIFI_DRONE, "sighting"));
        assert_eq!(details["id"], Value::from(id));
        assert_eq!(details["manufacturer"], Value::from(maker));
        assert_eq!(details["model"], Value::from(model));
        assert_eq!(details["matched_by"], Value::from(by));
        assert_eq!(details["link"]["ssid"], Value::from(ssid));
        assert_eq!(details["emergency"], Value::from(false));
        assert!(details["description"].as_str().unwrap().contains(ssid));
        assert!(msgs[0].decode.crc_ok);
        // The same access point is not reported again straight away.
        assert!(dec.handle_frame(&frame, Some(-20.0), &src).is_empty());
    }
    assert_eq!(dec.stats().maker_sightings, 3);
}

#[test]
fn an_ordinary_access_point_is_not_a_drone() {
    // The Disco beacon with its name and address block changed to nobody's.
    let mut bytes = beacons().remove(0);
    for at in [10, 16] {
        bytes[at..at + 3].copy_from_slice(&[0x00, 0x11, 0x22]);
    }
    let at = bytes.windows(5).position(|w| w == b"DISCO").unwrap();
    bytes[at..at + 5].copy_from_slice(b"HOMEY");
    let mut dec = RidWifiDecoder::new();
    assert!(dec.handle_frame(&WifiFrame::bare(bytes), None, &source()).is_empty());
    assert_eq!(dec.stats().maker_sightings, 0);
}
