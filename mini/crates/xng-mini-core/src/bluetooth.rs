//! Remote ID in what a Bluetooth controller reports.

use crate::RemoteId;
use alloc::vec::Vec;
use xng_mode_rid_bt::{find_remote_id, hci::HciDecoder};
use xng_odid::Transport;

/// HCI commands that start a passive scan for Bluetooth 4 and 5
/// advertisements, long range included; each waits for its answer. A passive
/// scan never transmits.
pub const SCAN_COMMANDS: &[&[u8]] = &[
    // Reset.
    &[0x01, 0x03, 0x0C, 0],
    // Event mask: LE meta events, on top of the default.
    &[0x01, 0x01, 0x0C, 8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x1F, 0x00, 0x20],
    // LE event mask: advertising reports, plain and extended.
    &[0x01, 0x01, 0x20, 8, 0x02, 0x10, 0, 0, 0, 0, 0, 0],
    // Extended scan parameters: public address, no filter, on the 1M and
    // Coded PHYs; for each: passive, 60 ms intervals (96 * 0.625), 30 ms long.
    &[0x01, 0x41, 0x20, 13, 0, 0, 0b101, 0, 96, 0, 48, 0, 0, 96, 0, 48, 0],
    // Start: no duplicate filter, since drones update a repeated message.
    &[0x01, 0x42, 0x20, 6, 1, 0, 0, 0, 0, 0],
];

/// Whether an HCI packet answers the command with this opcode, and with what
/// status.
fn answer(packet: &[u8], command: &[u8]) -> Option<u8> {
    match packet {
        // Command Complete, Command Status.
        [4, 0x0E, _, _, lo, hi, status, ..] | [4, 0x0F, _, status, _, lo, hi, ..] if [*lo, *hi] == command[1..3] => Some(*status),
        _ => None,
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

    /// Feed one HCI packet with its type byte. Returns how many
    /// advertisements of any kind it completed, and the Remote ID in them
    /// with its signal strength.
    pub fn push(&mut self, packet: &[u8]) -> (u32, Vec<(RemoteId, i32)>) {
        let heard = self.reports.push_h4(None, packet);
        let count = heard.len() as u32;
        let found = heard
            .into_iter()
            .filter_map(|a| {
                let rid = find_remote_id(&a.adv_data).ok()??;
                xng_odid::parse_messages(rid.payload).ok()?;
                // The names xng's line format has: Bluetooth 5 is long range.
                let transport = if a.legacy { Transport::BtLegacy } else { Transport::BtLongRange };
                let found = RemoteId { transport, sender: a.sender?, counter: rid.counter, messages: rid.payload.to_vec() };
                Some((found, a.rssi_dbm.map_or(-127, |r| r as i32)))
            })
            .collect();
        (count, found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rid::tests::{unhex, PACK, SENDER};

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
        let (n, got) = b.push(&report(0x10, &legacy));
        assert_eq!((n, got[0].1, got[0].0.transport, got[0].0.counter), (1, -80, Transport::BtLegacy, 7));
        assert_eq!((&got[0].0.messages[..], got[0].0.sender), (one, SENDER));

        let long = [&[pack.len() as u8 + 5, 0x16, 0xFA, 0xFF, 0x0D, 8], &pack[..]].concat();
        assert_eq!(b.push(&report(0x20, &long[..100])).0, 0);
        let (_, got) = b.push(&report(0, &long[100..]));
        assert_eq!((got[0].0.transport, &got[0].0.messages), (Transport::BtLongRange, &pack));

        assert_eq!(b.push(&report(0x10, &[2, 1, 6])), (1, vec![]));
    }

    #[test]
    fn matches_answers_to_commands() {
        for c in SCAN_COMMANDS {
            assert_eq!(c[3] as usize, c.len() - 4);
        }
        let scan = SCAN_COMMANDS[4];
        assert_eq!(answer(&[4, 0x0E, 4, 1, 0x42, 0x20, 0], scan), Some(0));
        assert_eq!(answer(&[4, 0x0F, 4, 0x11, 1, 0x42, 0x20], scan), Some(0x11));
        assert_eq!(answer(&[4, 0x0E, 4, 1, 0x41, 0x20, 0], scan), None);
    }
}
