//! DroneID over Wi-Fi: older and "enhanced Wi-Fi" DJI drones (Spark,
//! Mavic Air, Mavic Mini, Mini SE, ...) put the DroneID record in a
//! vendor-specific element of their 802.11 beacons instead of sending
//! OcuSync bursts. This module finds and parses that element; receiving
//! the 802.11 frames is the job of whatever supplies them.

use crate::frame::{parse_record, Record};

/// OUI of the DroneID vendor-specific element.
pub const DRONEID_OUI: [u8; 3] = [0x26, 0x37, 0x12];
/// Element ID of a vendor-specific information element.
const ELEMENT_VENDOR: u8 = 221;

/// Parse the body of a vendor-specific element, starting at its OUI.
/// Returns `None` when it is not a DroneID element.
pub fn parse_vendor_element(body: &[u8]) -> Option<Record> {
    if body.len() < 7 || body[..3] != DRONEID_OUI {
        return None;
    }
    // OUI, then three header bytes, then the record from its type byte.
    parse_record(&body[6..])
}

/// Walk a run of 802.11 information elements (the tagged parameters of a
/// beacon or probe response) and return every DroneID record in it.
pub fn parse_elements(mut elements: &[u8]) -> Vec<Record> {
    let mut out = Vec::new();
    while elements.len() >= 2 {
        let (id, len) = (elements[0], elements[1] as usize);
        let Some(body) = elements.get(2..2 + len) else {
            break;
        };
        if id == ELEMENT_VENDOR {
            out.extend(parse_vendor_element(body));
        }
        elements = &elements[2 + len..];
    }
    out
}

/// A DroneID record found in an 802.11 management frame.
#[derive(Debug, Clone, PartialEq)]
pub struct WifiDroneId {
    /// Transmitter address of the frame.
    pub sender: [u8; 6],
    pub record: Record,
}

impl WifiDroneId {
    pub fn sender_string(&self) -> String {
        self.sender
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":")
    }
}

/// Parse an 802.11 MAC frame (starting at frame control, no radiotap
/// header, FCS optional). Only beacons and probe responses carry DroneID.
pub fn parse_frame(frame: &[u8]) -> Vec<WifiDroneId> {
    // 24-byte management header + 12 bytes of fixed beacon parameters.
    if frame.len() < 36 {
        return Vec::new();
    }
    let frame_type = (frame[0] >> 2) & 0x3;
    let subtype = frame[0] >> 4;
    if frame_type != 0 || !(subtype == 8 || subtype == 5) {
        return Vec::new();
    }
    let sender: [u8; 6] = frame[10..16].try_into().unwrap();
    parse_elements(&frame[36..])
        .into_iter()
        .map(|record| WifiDroneId { sender, record })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::FlightInfoBuilder;

    fn beacon(vendor_body: &[u8]) -> Vec<u8> {
        let mut f = vec![0x80, 0x00, 0x00, 0x00];
        f.extend([0xff; 6]);
        f.extend([0x60, 0x60, 0x1f, 0x01, 0x02, 0x03]);
        f.extend([0x60, 0x60, 0x1f, 0x01, 0x02, 0x03]);
        f.extend([0x00, 0x00]);
        f.extend([0u8; 12]);
        // SSID element first, then the vendor element.
        f.extend([0, 4]);
        f.extend(b"test");
        f.push(221);
        f.push(vendor_body.len() as u8);
        f.extend(vendor_body);
        f
    }

    fn droneid_element(version: u8) -> Vec<u8> {
        let mut b = FlightInfoBuilder::default();
        b.info.version = version;
        b.info.serial = "WIFIDRONE00001".into();
        b.info.product_type = 21;
        let mut v = DRONEID_OUI.to_vec();
        v.extend([0x58, 0x62, 0x13]);
        v.extend(b.typed_bytes());
        v
    }

    #[test]
    fn beacon_with_droneid() {
        for version in [1, 2] {
            let found = parse_frame(&beacon(&droneid_element(version)));
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].sender_string(), "60:60:1f:01:02:03");
            let Record::FlightInfo(f) = &found[0].record else {
                panic!()
            };
            assert_eq!(f.version, version);
            assert_eq!(f.serial, "WIFIDRONE00001");
            assert!(f.position.is_some());
        }
    }

    #[test]
    fn other_frames_and_vendors_are_ignored() {
        let mut other = droneid_element(2);
        other[0] = 0x00;
        assert!(parse_frame(&beacon(&other)).is_empty());
        // A data frame with the same bytes.
        let mut data = beacon(&droneid_element(2));
        data[0] = 0x08;
        assert!(parse_frame(&data).is_empty());
        assert!(parse_frame(&[0x80; 10]).is_empty());
    }

    #[test]
    fn truncated_element_list_does_not_panic() {
        let mut f = beacon(&droneid_element(2));
        f.truncate(f.len() - 30);
        assert!(parse_frame(&f).is_empty());
        assert!(parse_elements(&[221, 200, 0x26]).is_empty());
    }
}
