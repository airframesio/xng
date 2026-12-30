//! Advertising reports from a Bluetooth host controller interface trace:
//! what `btmon`, `hcidump`, Android's HCI snoop log and Wireshark's Bluetooth
//! capture record. A host receiver (BlueZ, Android) sees Remote ID this way.
//!
//! Two LE Meta events matter (Core Vol 4 Part E §7.7.65):
//!
//! * LE Advertising Report (subevent 0x02): legacy advertisements.
//! * LE Extended Advertising Report (subevent 0x0D): legacy and extended
//!   advertisements. A controller splits AdvData longer than 229 bytes over
//!   several reports (data status "more to come"); a full Remote ID message
//!   pack is 234 bytes, so reassembly is needed to read one.

use crate::adv::{Advertisement, Origin, Phy};
use alloc::{collections::BTreeMap, vec::Vec};

const EVT_LE_META: u8 = 0x3E;
const SUBEVT_ADV_REPORT: u8 = 0x02;
const SUBEVT_EXT_ADV_REPORT: u8 = 0x0D;

/// Longest AdvData an advertising set can carry (Core Vol 6 Part B §2.3.4.9).
const MAX_ADV_DATA: usize = 1650;

fn rssi(b: u8) -> Option<f32> {
    // 127 = not available.
    let v = b as i8;
    (v != 127).then_some(v as f32)
}

fn addr_msb_first(b: &[u8]) -> [u8; 6] {
    [b[5], b[4], b[3], b[2], b[1], b[0]]
}

fn phy_from_hci(p: u8) -> Phy {
    match p {
        1 => Phy::Le1M,
        2 => Phy::Le2M,
        3 => Phy::Coded,
        // Core 5.4+: 3 = coded S=8, 4 = coded S=2 where the controller says.
        4 => Phy::CodedS2,
        _ => Phy::Unknown,
    }
}

/// Reassembles extended advertising reports split by the controller.
#[derive(Debug, Default)]
pub struct HciDecoder {
    /// (address, random, SID) -> data collected so far.
    partial: BTreeMap<([u8; 6], bool, u8), Vec<u8>>,
}

impl HciDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one HCI event packet (event code, parameter length, parameters;
    /// no H4 packet-type byte). Returns the advertisements it completes.
    pub fn push_event(&mut self, time: Option<f64>, event: &[u8]) -> Vec<Advertisement> {
        let mut out = Vec::new();
        if event.len() < 3 || event[0] != EVT_LE_META {
            return out;
        }
        let plen = event[1] as usize;
        let Some(params) = event.get(2..2 + plen) else {
            return out;
        };
        let (sub, mut p) = (params[0], &params[1..]);
        let Some((&num, rest)) = p.split_first() else {
            return out;
        };
        p = rest;
        match sub {
            SUBEVT_ADV_REPORT => {
                for _ in 0..num {
                    // event type, address type, address, data length, data, RSSI
                    if p.len() < 9 {
                        break;
                    }
                    let addr_type = p[1];
                    let addr = addr_msb_first(&p[2..8]);
                    let dlen = p[8] as usize;
                    let Some(data) = p.get(9..9 + dlen) else { break };
                    let Some(&r) = p.get(9 + dlen) else { break };
                    out.push(Advertisement {
                        time,
                        sender: Some(addr),
                        sender_random: addr_type & 1 == 1,
                        legacy: true,
                        phy: Phy::Le1M,
                        channel: None,
                        rssi_dbm: rssi(r),
                        crc_ok: true,
                        adi: None,
                        origin: Origin::Hci,
                        adv_data: data.to_vec(),
                    });
                    p = &p[10 + dlen..];
                }
            }
            SUBEVT_EXT_ADV_REPORT => {
                for _ in 0..num {
                    // event type(2) address type(1) address(6) primary PHY(1)
                    // secondary PHY(1) SID(1) TX power(1) RSSI(1)
                    // periodic interval(2) direct address type(1)
                    // direct address(6) data length(1) data
                    if p.len() < 24 {
                        break;
                    }
                    let evt_type = u16::from_le_bytes([p[0], p[1]]);
                    let addr_type = p[2];
                    let addr = addr_msb_first(&p[3..9]);
                    let (primary, secondary, sid) = (p[9], p[10], p[11]);
                    let r = p[13];
                    let dlen = p[23] as usize;
                    let Some(data) = p.get(24..24 + dlen) else { break };
                    p = &p[24 + dlen..];

                    let legacy = evt_type & 0x10 != 0;
                    let status = (evt_type >> 5) & 0x3;
                    // 0xFF = anonymous advertisement: no address to key on.
                    let anonymous = addr_type == 0xFF;
                    let random = addr_type & 1 == 1;
                    let key = (addr, random, sid);
                    let mut whole = self.partial.remove(&key).unwrap_or_default();
                    whole.extend_from_slice(data);
                    match status {
                        // Incomplete, more data to come.
                        1 => {
                            if whole.len() <= MAX_ADV_DATA && !anonymous {
                                if self.partial.len() >= 256 {
                                    self.partial.clear();
                                }
                                self.partial.insert(key, whole);
                            }
                            continue;
                        }
                        // Truncated: the controller gave up on the rest.
                        2 => continue,
                        _ => {}
                    }
                    // The data rides on the secondary PHY when there is one.
                    let phy = if legacy || secondary == 0 {
                        phy_from_hci(primary)
                    } else {
                        phy_from_hci(secondary)
                    };
                    out.push(Advertisement {
                        time,
                        sender: (!anonymous).then_some(addr),
                        sender_random: random,
                        legacy,
                        phy,
                        channel: None,
                        rssi_dbm: rssi(r),
                        crc_ok: true,
                        adi: None,
                        origin: Origin::Hci,
                        adv_data: whole,
                    });
                }
            }
            _ => {}
        }
        out
    }

    /// Feed one H4 (UART transport) packet: a packet-type byte, then the
    /// packet. Only events (type 0x04) are of interest.
    pub fn push_h4(&mut self, time: Option<f64>, packet: &[u8]) -> Vec<Advertisement> {
        match packet.split_first() {
            Some((0x04, event)) => self.push_event(time, event),
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_report(data: &[u8]) -> Vec<u8> {
        let mut p = vec![SUBEVT_ADV_REPORT, 1, 0x03, 0x01, 6, 5, 4, 3, 2, 1, data.len() as u8];
        p.extend_from_slice(data);
        p.push(0xC4); // -60 dBm
        let mut e = vec![EVT_LE_META, p.len() as u8];
        e.extend(p);
        e
    }

    fn ext_report(evt_type: u16, primary: u8, secondary: u8, data: &[u8]) -> Vec<u8> {
        let mut p = vec![SUBEVT_EXT_ADV_REPORT, 1];
        p.extend(evt_type.to_le_bytes());
        p.extend([0x01, 6, 5, 4, 3, 2, 1, primary, secondary, 0x02, 0x7F, 0xB0, 0, 0, 0]);
        p.extend([0u8; 6]);
        p.push(data.len() as u8);
        p.extend_from_slice(data);
        let mut e = vec![EVT_LE_META, p.len() as u8];
        e.extend(p);
        e
    }

    #[test]
    fn legacy_advertising_report() {
        let mut d = HciDecoder::new();
        let adv = d.push_event(Some(1.0), &legacy_report(&[0x02, 0x01, 0x06]));
        assert_eq!(adv.len(), 1);
        let a = &adv[0];
        assert_eq!(a.sender, Some([1, 2, 3, 4, 5, 6]));
        assert!(a.sender_random && a.legacy);
        assert_eq!(a.rssi_dbm, Some(-60.0));
        assert_eq!(a.adv_data, [0x02, 0x01, 0x06]);
        assert_eq!(a.origin, Origin::Hci);
    }

    #[test]
    fn extended_report_is_reassembled() {
        let mut d = HciDecoder::new();
        let whole: Vec<u8> = (0..234u32).map(|i| i as u8).collect();
        // First fragment: data status 1 (more to come), 229 bytes.
        assert!(d.push_event(None, &ext_report(0x0020, 3, 3, &whole[..229])).is_empty());
        let adv = d.push_event(None, &ext_report(0x0000, 3, 3, &whole[229..]));
        assert_eq!(adv.len(), 1);
        assert_eq!(adv[0].adv_data, whole);
        assert!(!adv[0].legacy);
        assert_eq!(adv[0].phy, Phy::Coded);
        assert_eq!(adv[0].rssi_dbm, Some(-80.0));
    }

    #[test]
    fn truncated_report_is_dropped_and_forgotten() {
        let mut d = HciDecoder::new();
        assert!(d.push_event(None, &ext_report(0x0020, 3, 3, &[1, 2, 3])).is_empty());
        assert!(d.push_event(None, &ext_report(0x0040, 3, 3, &[4])).is_empty());
        let adv = d.push_event(None, &ext_report(0x0000, 1, 0, &[9]));
        assert_eq!(adv[0].adv_data, [9]);
        assert_eq!(adv[0].phy, Phy::Le1M);
    }

    #[test]
    fn legacy_pdu_through_the_extended_report() {
        let mut d = HciDecoder::new();
        // Event type 0x0010: legacy ADV_NONCONN_IND.
        let adv = d.push_event(None, &ext_report(0x0010, 1, 0, &[0x02, 0x01, 0x06]));
        assert!(adv[0].legacy);
    }

    #[test]
    fn short_and_foreign_events_are_ignored() {
        let mut d = HciDecoder::new();
        assert!(d.push_event(None, &[]).is_empty());
        assert!(d.push_event(None, &[0x0E, 0x04, 1, 2, 3, 4]).is_empty());
        assert!(d.push_event(None, &[EVT_LE_META, 0x20, SUBEVT_ADV_REPORT, 1]).is_empty());
        let mut e = legacy_report(&[1, 2, 3]);
        e.truncate(e.len() - 2);
        e[1] -= 2;
        assert!(d.push_event(None, &e).is_empty());
        assert!(d.push_h4(None, &[0x02, 0x00]).is_empty());
    }
}
