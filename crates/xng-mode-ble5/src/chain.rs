//! Reassembly of extended advertising trains.
//!
//! The data of one advertising event can be spread over an AUX_ADV_IND and
//! any number of AUX_CHAIN_IND PDUs, each on a secondary channel named by
//! the AuxPtr of the one before, possibly a different channel every time.
//! Continuations carry no address: what ties them to their train is the
//! Advertising Data Info (set id and data id), which every PDU of a train
//! repeats. The assembler is shared by all channel decoders of a process.

use crate::pdu::PduKind;
use crate::ExtAdvReport;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A train is abandoned when its next PDU has not come within the longest
/// AuxPtr offset (2.4576 s) plus margin.
const TIMEOUT: Duration = Duration::from_secs(4);
/// Largest advertising data set (Core Specification Vol 6 Part B 2.3.4.9).
const MAX_DATA: usize = 1650;

struct Pending {
    first: ExtAdvReport,
    data: Vec<u8>,
    fragments: u32,
    /// Channel the next PDU was announced on.
    next_channel: u8,
    seen: Instant,
}

#[derive(Default)]
pub struct Assembler {
    /// By (set id, data id).
    pending: HashMap<(u8, u16), Pending>,
}

/// The process-wide assembler.
pub fn assembler() -> &'static Mutex<Assembler> {
    static A: OnceLock<Mutex<Assembler>> = OnceLock::new();
    A.get_or_init(Default::default)
}

impl Assembler {
    /// Take one report and return what to emit: the report itself, and when
    /// it ends a train the reassembled whole as a second report.
    ///
    /// A PDU that starts a train is passed on at once, marked incomplete,
    /// since the rest may be on a channel outside the capture. Matched
    /// continuations are absorbed; the last one releases the train as an
    /// AUX_ADV_IND with the full data and the starting PDU's address.
    pub fn push(&mut self, r: ExtAdvReport) -> Vec<ExtAdvReport> {
        self.push_at(r, Instant::now())
    }

    pub fn push_at(&mut self, r: ExtAdvReport, now: Instant) -> Vec<ExtAdvReport> {
        self.pending
            .retain(|_, p| now.duration_since(p.seen) < TIMEOUT);
        let Some(ext) = r.ext.clone() else {
            return vec![r];
        };
        let Some(adi) = ext.adi else {
            return vec![r];
        };
        match r.kind {
            PduKind::AuxAdvInd | PduKind::AuxScanRsp => {
                match ext.aux_ptr {
                    Some(ptr) => {
                        self.pending.insert(
                            adi,
                            Pending {
                                data: ext.adv_data.clone(),
                                first: r.clone(),
                                fragments: 1,
                                next_channel: ptr.channel,
                                seen: now,
                            },
                        );
                    }
                    // A complete single PDU supersedes any stale train.
                    None => {
                        self.pending.remove(&adi);
                    }
                }
                vec![r]
            }
            PduKind::AuxChainInd => {
                let matches = self
                    .pending
                    .get(&adi)
                    .is_some_and(|p| p.next_channel == r.packet.channel);
                if !matches {
                    // An orphan: its start was missed or is out of band.
                    return vec![r];
                }
                let mut p = self.pending.remove(&adi).expect("checked above");
                p.data.extend(&ext.adv_data);
                p.fragments += 1;
                p.seen = now;
                if p.data.len() > MAX_DATA {
                    return vec![r];
                }
                match ext.aux_ptr {
                    Some(ptr) => {
                        p.next_channel = ptr.channel;
                        self.pending.insert(adi, p);
                        Vec::new()
                    }
                    None => {
                        let mut whole = p.first;
                        whole.adv_data = p.data;
                        whole.fragments = p.fragments;
                        whole.complete = true;
                        vec![whole]
                    }
                }
            }
            _ => vec![r],
        }
    }

    pub fn pending(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ll::Phy;
    use crate::pdu::{AuxPtr, ExtPayload};
    use crate::RawPacket;

    fn report(channel: u8, e: &ExtPayload) -> ExtAdvReport {
        ExtAdvReport::from_packet(RawPacket {
            phy: Phy::CodedS8,
            channel,
            access_address: crate::ll::ADV_ACCESS_ADDRESS,
            pdu: e.to_pdu(true, false),
            crc_ok: true,
            rssi_dbfs: -30.0,
            snr_db: 10.0,
            cfo_hz: 0.0,
            fec_corrected: Some(0),
            sample: 0,
        })
        .unwrap()
    }

    fn ptr(channel: u8) -> Option<AuxPtr> {
        Some(AuxPtr {
            channel,
            ca: false,
            offset_us: 3000,
            phy: 2,
        })
    }

    #[test]
    fn three_pdu_train_reassembles_across_channels() {
        let mut a = Assembler::default();
        let addr = Some([0xC1, 2, 3, 4, 5, 6]);
        let first = ExtPayload {
            adv_a: addr,
            adi: Some((1, 77)),
            aux_ptr: ptr(9),
            adv_data: vec![1; 200],
            ..Default::default()
        };
        let mid = ExtPayload {
            adi: Some((1, 77)),
            aux_ptr: ptr(30),
            adv_data: vec![2; 200],
            ..Default::default()
        };
        let last = ExtPayload {
            adi: Some((1, 77)),
            adv_data: vec![3; 50],
            ..Default::default()
        };

        let out = a.push(report(4, &first));
        assert_eq!(out.len(), 1);
        assert!(!out[0].complete);
        assert!(a.push(report(9, &mid)).is_empty());
        let out = a.push(report(30, &last));
        assert_eq!(out.len(), 1);
        let whole = &out[0];
        assert!(whole.complete);
        assert_eq!(whole.fragments, 3);
        assert_eq!(whole.adv_data.len(), 450);
        assert_eq!(whole.adv_a, addr);
        assert_eq!(whole.kind, PduKind::AuxAdvInd);
        assert_eq!(a.pending(), 0);
    }

    #[test]
    fn orphans_and_wrong_channels_pass_through() {
        let mut a = Assembler::default();
        let first = ExtPayload {
            adv_a: Some([1; 6]),
            adi: Some((2, 5)),
            aux_ptr: ptr(9),
            adv_data: vec![1; 10],
            ..Default::default()
        };
        let cont = ExtPayload {
            adi: Some((2, 5)),
            adv_data: vec![2; 10],
            ..Default::default()
        };
        // No start seen.
        let out = a.push(report(9, &cont));
        assert_eq!(out[0].kind, PduKind::AuxChainInd);
        a.push(report(4, &first));
        // Same ADI, but not where the AuxPtr said.
        let out = a.push(report(10, &cont));
        assert_eq!(out[0].kind, PduKind::AuxChainInd);
        assert_eq!(a.pending(), 1);
    }

    #[test]
    fn trains_time_out() {
        let mut a = Assembler::default();
        let first = ExtPayload {
            adv_a: Some([1; 6]),
            adi: Some((2, 5)),
            aux_ptr: ptr(9),
            adv_data: vec![1; 10],
            ..Default::default()
        };
        let cont = ExtPayload {
            adi: Some((2, 5)),
            adv_data: vec![2; 10],
            ..Default::default()
        };
        let t0 = Instant::now();
        a.push_at(report(4, &first), t0);
        let out = a.push_at(report(9, &cont), t0 + Duration::from_secs(5));
        assert_eq!(out[0].kind, PduKind::AuxChainInd);
        assert_eq!(a.pending(), 0);
    }
}
