//! Remote ID in what a Bluetooth controller reports.

use crate::RemoteId;
use alloc::vec::Vec;
use xng_mode_rid_bt::{find_remote_id, hci::HciDecoder, Advertisement};
use xng_odid::Transport;

/// HCI commands that start a passive scan for Bluetooth 4 and 5
/// advertisements, long range included; each waits for its answer. A passive
/// scan never transmits.
///
/// `shared`: Wi-Fi listens on the same antenna. Bluetooth gets nothing outside
/// its scan windows and Wi-Fi nothing inside them, so then the windows for the
/// two PHYs take a fifth of the time instead of all of it. Measured on an
/// ESP32-S3: Wi-Fi keeps about 86% of its frames, against 2% with the full scan.
pub const fn scan_commands(shared: bool) -> &'static [&'static [u8]] {
    if shared { SHARED } else { ALONE }
}

const ALONE: &[&[u8]] = &commands(&scan_parameters(96));
const SHARED: &[&[u8]] = &commands(&scan_parameters(480));

/// Extended scan parameters: public address, no filter, on the 1M and Coded
/// PHYs; for each: passive, a window of 30 ms (48 * 0.625) in every interval.
const fn scan_parameters(interval: u16) -> [u8; 17] {
    let [lo, hi] = interval.to_le_bytes();
    [0x01, 0x41, 0x20, 13, 0, 0, 0b101, 0, lo, hi, 48, 0, 0, lo, hi, 48, 0]
}

const fn commands(parameters: &'static [u8; 17]) -> [&'static [u8]; 5] {
    [
        // Reset.
        &[0x01, 0x03, 0x0C, 0],
        // Event mask: LE meta events, on top of the default.
        &[0x01, 0x01, 0x0C, 8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x1F, 0x00, 0x20],
        // LE event mask: advertising reports, plain and extended.
        &[0x01, 0x01, 0x20, 8, 0x02, 0x10, 0, 0, 0, 0, 0, 0],
        parameters,
        // Start: no duplicate filter, since drones update a repeated message.
        &[0x01, 0x42, 0x20, 6, 1, 0, 0, 0, 0, 0],
    ]
}

/// Whether an HCI packet answers the command with this opcode, and with what
/// status.
fn answer(packet: &[u8], command: &[u8]) -> Option<u8> {
    match packet {
        // Command Complete, Command Status.
        [4, 0x0E, _, _, lo, hi, status, ..] | [4, 0x0F, _, status, _, lo, hi, ..] if [*lo, *hi] == command[1..3] => Some(*status),
        _ => None,
    }
}

/// An advertisement of any device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advert {
    pub sender: [u8; 6],
    /// The address is a random one, not the maker's.
    pub random: bool,
    /// Bluetooth 4's; the others are Bluetooth 5's extended ones.
    pub legacy: bool,
    pub rssi_dbm: i32,
    pub data: Vec<u8>,
}

impl Advert {
    /// The Remote ID in it.
    pub fn remote_id(&self) -> Option<RemoteId> {
        let rid = find_remote_id(&self.data).ok()??;
        xng_odid::parse_messages(rid.payload).ok()?;
        // The names xng's line format has: Bluetooth 5 is long range.
        let transport = if self.legacy { Transport::BtLegacy } else { Transport::BtLongRange };
        Some(RemoteId { transport, sender: self.sender, counter: rid.counter, messages: rid.payload.to_vec() })
    }
}

#[derive(Default)]
pub struct Bluetooth {
    reports: HciDecoder,
}

impl Bluetooth {
    pub fn answer(packet: &[u8], command: &[u8]) -> Option<u8> {
        answer(packet, command)
    }

    /// Feed one HCI packet with its type byte. Returns the advertisements it
    /// completed.
    pub fn push(&mut self, packet: &[u8]) -> Vec<Advert> {
        let one = |a: Advertisement| {
            Some(Advert {
                sender: a.sender?,
                random: a.sender_random,
                legacy: a.legacy,
                rssi_dbm: a.rssi_dbm.map_or(-127, |r| r as i32),
                data: a.adv_data,
            })
        };
        self.reports.push_h4(None, packet).into_iter().filter_map(one).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rid::tests::{PACK, SENDER, unhex};

    fn report(kind: u16, data: &[u8]) -> Vec<u8> {
        let mut p = vec![0x0D, 1];
        p.extend(kind.to_le_bytes());
        p.push(1);
        p.extend(SENDER.iter().rev());
        p.extend([1, 3, 0, 0x7F, 0xB0, 0, 0, 0, 0, 0, 0, 0, 0, 0, data.len() as u8]);
        p.extend(data);
        [&[4, 0x3E, p.len() as u8], &p[..]].concat()
    }

    #[test]
    fn finds_legacy_and_long_range_remote_id() {
        let mut b = Bluetooth::default();
        let pack = unhex(PACK);
        let one = &pack[3..28];
        let legacy = [&[0x1E, 0x16, 0xFA, 0xFF, 0x0D, 7], one].concat();
        let got = b.push(&report(0x10, &legacy));
        let rid = got[0].remote_id().unwrap();
        assert_eq!((got.len(), got[0].rssi_dbm, rid.transport, rid.counter), (1, -80, Transport::BtLegacy, 7));
        assert_eq!((&rid.messages[..], rid.sender), (one, SENDER));

        let long = [&[pack.len() as u8 + 5, 0x16, 0xFA, 0xFF, 0x0D, 8], &pack[..]].concat();
        assert_eq!(b.push(&report(0x20, &long[..100])).len(), 0);
        let rid = b.push(&report(0, &long[100..]))[0].remote_id().unwrap();
        assert_eq!((rid.transport, &rid.messages), (Transport::BtLongRange, &pack));

        let other = b.push(&report(0x10, &[2, 1, 6]));
        assert_eq!((other[0].remote_id(), &other[0].data[..], other[0].random), (None, &[2, 1, 6][..], true));
    }

    #[test]
    fn matches_answers_to_commands() {
        for c in [scan_commands(false), scan_commands(true)].concat() {
            assert_eq!(c[3] as usize, c.len() - 4);
        }
        assert_eq!(scan_commands(true)[3][8..12], [0xE0, 1, 48, 0]);
        let scan = scan_commands(true)[4];
        assert_eq!(answer(&[4, 0x0E, 4, 1, 0x42, 0x20, 0], scan), Some(0));
        assert_eq!(answer(&[4, 0x0F, 4, 0x11, 1, 0x42, 0x20], scan), Some(0x11));
        assert_eq!(answer(&[4, 0x0E, 4, 1, 0x41, 0x20, 0], scan), None);
    }
}
