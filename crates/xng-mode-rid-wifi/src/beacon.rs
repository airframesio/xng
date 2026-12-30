//! Locating Remote ID in 802.11 beacons.
//!
//! ASTM F3411-22a and ASD-STAN EN 4709-002 carry Remote ID in a
//! vendor-specific information element of an ordinary beacon:
//!
//! ```text
//! 0xDD | len | FA 0B BC | 0D | counter | Message Pack (0xF_ ...)
//!              OUI        type
//! ```
//!
//! `FA-0B-BC` is the ASD-STAN CID and `0x0D` the Open Drone ID application
//! type. The counter increments each time the pack content changes. The
//! French pre-EU format uses OUI `6A-5C-35` type `0x01` (see
//! [`crate::france`]). Transmitters also answer probe requests with the
//! same element, so probe responses are accepted too.

use alloc::{string::String, vec::Vec};

use xng_wifi::{beacon_ies, ds_channel, parse_mac, ssid, vendor_ies};
#[cfg(feature = "std")]
use xng_wifi::WifiFrame;

/// ASD-STAN CID used for the Remote ID vendor element.
pub const OUI_ASD_STAN: [u8; 3] = [0xFA, 0x0B, 0xBC];
/// Vendor element type for Open Drone ID.
pub const OUI_TYPE_ODID: u8 = 0x0D;
/// OUI of the French electronic identification element.
pub const OUI_FRANCE: [u8; 3] = [0x6A, 0x5C, 0x35];
/// Vendor element type of the French element.
pub const OUI_TYPE_FRANCE: u8 = 0x01;

/// Which Remote ID format a beacon element carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    /// ASTM F3411 / EN 4709-002: a message counter and the bytes after it
    /// (normally a Message Pack; a lone 25-byte message is tolerated).
    Odid { counter: u8, messages: Vec<u8> },
    /// French format: the TLV bytes after the OUI type.
    France(Vec<u8>),
}

/// One Remote ID element found in a beacon or probe response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RidBeacon {
    /// Transmitter address (address 2).
    pub sender: [u8; 6],
    pub bssid: [u8; 6],
    /// Network name. Remote ID modules often put the serial here.
    pub ssid: Option<String>,
    /// Channel the transmitter says it is on (DS Parameter Set).
    pub ds_channel: Option<u8>,
    /// True for a probe response rather than a beacon.
    pub probe_response: bool,
    pub payload: Payload,
}

/// Find every Remote ID element in a frame. Empty for frames that are not
/// beacons or probe responses, that failed their FCS, or that carry no
/// Remote ID element.
#[cfg(feature = "std")]
pub fn extract(frame: &WifiFrame) -> Vec<RidBeacon> {
    if !frame.fcs_usable() {
        return Vec::new();
    }
    extract_mpdu(&frame.data)
}

/// [`extract`] for a bare MPDU (from Frame Control, FCS removed) whose FCS
/// the receiver has already checked.
pub fn extract_mpdu(mpdu: &[u8]) -> Vec<RidBeacon> {
    let (Some(mac), Some(ie)) = (parse_mac(mpdu), beacon_ies(mpdu)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (oui, oui_type, body) in vendor_ies(ie) {
        let payload = if oui == OUI_ASD_STAN && oui_type == OUI_TYPE_ODID {
            // Counter plus at least a message-pack header.
            if body.len() < 4 {
                continue;
            }
            Payload::Odid { counter: body[0], messages: body[1..].to_vec() }
        } else if oui == OUI_FRANCE && oui_type == OUI_TYPE_FRANCE {
            if body.is_empty() {
                continue;
            }
            Payload::France(body.to_vec())
        } else {
            continue;
        };
        out.push(RidBeacon {
            sender: mac.addr2,
            bssid: mac.addr3,
            ssid: ssid(ie),
            ds_channel: ds_channel(ie),
            probe_response: mac.subtype == xng_wifi::SUBTYPE_PROBE_RESP,
            payload,
        });
    }
    out
}

/// Cheap pre-filter: could this frame carry Remote ID at all?
#[cfg(feature = "std")]
pub fn is_candidate(frame: &WifiFrame) -> bool {
    frame.beacon_ies().is_some()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn beacon_with(subtype: u8, elements: &[u8]) -> Vec<u8> {
        let mut f = vec![subtype << 4, 0, 0, 0];
        f.extend_from_slice(&[0xff; 6]);
        f.extend_from_slice(&[0x84, 0xcc, 0xa8, 0x60, 0x43, 0x24]);
        f.extend_from_slice(&[0x84, 0xcc, 0xa8, 0x60, 0x43, 0x24]);
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(&[0; 12]);
        f.extend_from_slice(elements);
        f
    }

    fn odid_element(counter: u8) -> Vec<u8> {
        let mut pack = vec![0xF2, 25, 1];
        pack.extend_from_slice(&[0x02; 25]);
        let mut e = vec![221, (5 + pack.len()) as u8, 0xFA, 0x0B, 0xBC, 0x0D, counter];
        e.extend_from_slice(&pack);
        e
    }

    #[test]
    fn finds_odid_in_beacon_and_probe_response() {
        let mut ies = vec![0, 4, b'R', b'I', b'D', b'1', 3, 1, 6];
        ies.extend(odid_element(7));
        for (subtype, probe) in [(8u8, false), (5, true)] {
            let got = extract(&WifiFrame::bare(beacon_with(subtype, &ies)));
            assert_eq!(got.len(), 1);
            let b = &got[0];
            assert_eq!(b.probe_response, probe);
            assert_eq!(b.ssid.as_deref(), Some("RID1"));
            assert_eq!(b.ds_channel, Some(6));
            assert_eq!(b.sender, [0x84, 0xcc, 0xa8, 0x60, 0x43, 0x24]);
            match &b.payload {
                Payload::Odid { counter, messages } => {
                    assert_eq!(*counter, 7);
                    assert_eq!(messages.len(), 28);
                    assert_eq!(messages[0], 0xF2);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn ignores_other_vendors_frames_and_bad_fcs() {
        // Wi-Fi Alliance and Espressif elements, no Remote ID.
        let ies = [221, 5, 0x50, 0x6f, 0x9a, 0x0d, 1, 221, 5, 0x18, 0xfe, 0x34, 3, 1];
        assert!(extract(&WifiFrame::bare(beacon_with(8, &ies))).is_empty());
        // Right OUI, wrong type.
        let ies = [221, 8, 0xFA, 0x0B, 0xBC, 0x0C, 1, 2, 3, 4];
        assert!(extract(&WifiFrame::bare(beacon_with(8, &ies))).is_empty());
        // An action frame with the same bytes is not a beacon.
        assert!(extract(&WifiFrame::bare(beacon_with(13, &odid_element(1)))).is_empty());
        // A frame known to be corrupt is never decoded.
        let mut f = WifiFrame::bare(beacon_with(8, &odid_element(1)));
        f.fcs_ok = Some(false);
        assert!(extract(&f).is_empty());
        // Element too short to hold a pack header.
        let ies = [221, 6, 0xFA, 0x0B, 0xBC, 0x0D, 1, 0xF2];
        assert!(extract(&WifiFrame::bare(beacon_with(8, &ies))).is_empty());
    }

    #[test]
    fn one_beacon_can_carry_both_formats() {
        let mut ies = odid_element(1);
        ies.extend_from_slice(&[221, 7, 0x6A, 0x5C, 0x35, 0x01, 1, 1, 1]);
        let got = extract(&WifiFrame::bare(beacon_with(8, &ies)));
        assert_eq!(got.len(), 2);
        assert!(matches!(got[1].payload, Payload::France(ref b) if b == &[1, 1, 1]));
    }
}
