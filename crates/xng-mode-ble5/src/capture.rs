//! Link-layer packets from a hardware sniffer instead of an SDR.
//!
//! A sniffer built on a Bluetooth 5 radio (an nRF52840 dongle running the
//! nRF Sniffer, a TI CC1352/CC26x2 running Sniffle) demodulates LE Coded
//! itself and retunes to follow each auxiliary pointer, so it delivers
//! every packet of an extended advertisement where a narrow SDR capture
//! sees only the primary channel. Both write pcap. This module reads that
//! pcap as a stream (a file, a pipe or a FIFO that is still being written)
//! and turns each record into the same [`RawPacket`] the demodulators
//! produce.
//!
//! | Link type | Name | Written by |
//! |---|---|---|
//! | 251 | `BLUETOOTH_LE_LL` | generic, no radio metadata |
//! | 256 | `BLUETOOTH_LE_LL_WITH_PHDR` | Sniffle, SDR sniffers, xng |
//! | 272 | `NORDIC_BLE` | nRF Sniffer for Bluetooth LE |
//!
//! Containers: classic pcap (either byte order, micro- or nanosecond) and
//! pcapng. Layouts are from the tcpdump.org link-type registry, the pcapng
//! specification and the nRF Sniffer user guide.
//!
//! The capture's own CRC flag is not trusted for advertising packets: the
//! CRC is recomputed. That also settles two layout questions that differ
//! between tools and firmware versions (whether the coding indicator byte
//! is present on LE Coded, and the padding byte old nRF Sniffer firmware
//! puts after the PDU header): the reading whose CRC verifies is taken.

use crate::chain::Assembler;
use crate::ll::{self, Phy};
use crate::pdu::PduKind;
use crate::{ExtAdvReport, RawPacket};
use std::collections::HashMap;
use std::io::{self, Read};
use std::time::{Duration, Instant};
use xng_mode_bluetooth::ble::{AdvReport, Phy as BlePhy};

pub const LINKTYPE_BLE_LL: u32 = 251;
pub const LINKTYPE_BLE_LL_WITH_PHDR: u32 = 256;
pub const LINKTYPE_NORDIC_BLE: u32 = 272;

/// Largest record or block accepted; anything bigger means a corrupt
/// stream, not a Bluetooth packet.
const MAX_BLOCK: usize = 1 << 20;

/// One captured record.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    /// Capture time, Unix seconds (0 when the format carries none).
    pub ts: f64,
    pub linktype: u32,
    pub data: Vec<u8>,
}

enum Format {
    Unknown,
    Pcap { be: bool, unit: f64, linktype: u32 },
    Pcapng { be: bool, ifaces: Vec<(u32, f64)> },
}

/// Reads records one at a time from a pcap or pcapng stream. A stream that
/// ends in the middle of a record ends the iteration without an error, so
/// a capture that is still being written can be read up to its last whole
/// record.
pub struct Reader<R: Read> {
    src: R,
    format: Format,
    done: bool,
}

fn u16e(b: &[u8], be: bool) -> u16 {
    let a = [b[0], b[1]];
    if be {
        u16::from_be_bytes(a)
    } else {
        u16::from_le_bytes(a)
    }
}

fn u32e(b: &[u8], be: bool) -> u32 {
    let a = [b[0], b[1], b[2], b[3]];
    if be {
        u32::from_be_bytes(a)
    } else {
        u32::from_le_bytes(a)
    }
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

impl<R: Read> Reader<R> {
    pub fn new(src: R) -> Self {
        Self {
            src,
            format: Format::Unknown,
            done: false,
        }
    }

    /// Fill `buf` completely. `Ok(false)` when the stream ended first.
    fn fill(&mut self, buf: &mut [u8]) -> io::Result<bool> {
        let mut got = 0;
        while got < buf.len() {
            match self.src.read(&mut buf[got..]) {
                Ok(0) => return Ok(false),
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    fn take(&mut self, n: usize) -> io::Result<Option<Vec<u8>>> {
        if n > MAX_BLOCK {
            return Err(bad(format!("record of {n} bytes: not a packet capture")));
        }
        let mut v = vec![0u8; n];
        Ok(self.fill(&mut v)?.then_some(v))
    }

    /// The next record, `Ok(None)` at the end of the stream.
    pub fn next_record(&mut self) -> io::Result<Option<Record>> {
        if self.done {
            return Ok(None);
        }
        let r = self.step();
        if !matches!(r, Ok(Some(_))) {
            self.done = true;
        }
        r
    }

    fn step(&mut self) -> io::Result<Option<Record>> {
        if matches!(self.format, Format::Unknown) {
            let Some(magic) = self.take(4)? else {
                return Ok(None);
            };
            match u32e(&magic, false) {
                0x0A0D_0D0A => {
                    self.format = Format::Pcapng {
                        be: false,
                        ifaces: Vec::new(),
                    };
                    return self.pcapng_block(Some(0x0A0D_0D0A));
                }
                m @ (0xA1B2_C3D4 | 0xA1B2_3C4D | 0xD4C3_B2A1 | 0x4D3C_B2A1) => {
                    let be = matches!(m, 0xD4C3_B2A1 | 0x4D3C_B2A1);
                    let unit = if matches!(m, 0xA1B2_3C4D | 0x4D3C_B2A1) {
                        1e-9
                    } else {
                        1e-6
                    };
                    let Some(rest) = self.take(20)? else {
                        return Ok(None);
                    };
                    // The upper bits of the network field can carry FCS
                    // information.
                    let linktype = u32e(&rest[16..], be) & 0x0FFF_FFFF;
                    self.format = Format::Pcap { be, unit, linktype };
                }
                other => {
                    return Err(bad(format!(
                        "not a pcap or pcapng stream (magic {other:08x})"
                    )))
                }
            }
        }
        match self.format {
            Format::Pcap { be, unit, linktype } => {
                let Some(h) = self.take(16)? else {
                    return Ok(None);
                };
                let incl = u32e(&h[8..], be) as usize;
                let Some(data) = self.take(incl)? else {
                    return Ok(None);
                };
                let ts = u32e(&h, be) as f64 + u32e(&h[4..], be) as f64 * unit;
                Ok(Some(Record { ts, linktype, data }))
            }
            Format::Pcapng { .. } => self.pcapng_block(None),
            Format::Unknown => unreachable!(),
        }
    }

    /// Read pcapng blocks until one holds a packet. `first` is a block type
    /// already consumed from the stream.
    fn pcapng_block(&mut self, mut first: Option<u32>) -> io::Result<Option<Record>> {
        loop {
            let raw_type = match first.take() {
                Some(t) => t,
                None => match self.take(4)? {
                    Some(b) => u32e(&b, false),
                    None => return Ok(None),
                },
            };
            let Some(len_bytes) = self.take(4)? else {
                return Ok(None);
            };
            // A section header fixes the byte order for what follows, and
            // its own length is in that order.
            let mut lead = Vec::new();
            if raw_type == 0x0A0D_0D0A {
                let Some(bom) = self.take(4)? else {
                    return Ok(None);
                };
                let be = match u32e(&bom, false) {
                    0x1A2B_3C4D => false,
                    0x4D3C_2B1A => true,
                    _ => return Err(bad("bad pcapng byte-order magic")),
                };
                self.format = Format::Pcapng {
                    be,
                    ifaces: Vec::new(),
                };
                lead = bom;
            }
            let Format::Pcapng { be, .. } = self.format else {
                unreachable!()
            };
            let btype = if raw_type == 0x0A0D_0D0A {
                raw_type
            } else if be {
                raw_type.swap_bytes()
            } else {
                raw_type
            };
            let blen = u32e(&len_bytes, be) as usize;
            if blen < 12 + lead.len() || blen % 4 != 0 {
                return Err(bad(format!("bad pcapng block length {blen}")));
            }
            let Some(rest) = self.take(blen - 8 - lead.len())? else {
                return Ok(None);
            };
            let mut body = lead;
            body.extend_from_slice(&rest[..rest.len() - 4]);
            let Format::Pcapng { ifaces, .. } = &mut self.format else {
                unreachable!()
            };
            match btype {
                // Interface Description Block.
                1 if body.len() >= 8 => {
                    let linktype = u16e(&body, be) as u32;
                    let mut unit = 1e-6;
                    let mut o = 8;
                    while o + 4 <= body.len() {
                        let code = u16e(&body[o..], be);
                        let len = u16e(&body[o + 2..], be) as usize;
                        o += 4;
                        if code == 0 || o + len > body.len() {
                            break;
                        }
                        // if_tsresol: a power of ten, or of two when the
                        // top bit is set.
                        if code == 9 && len == 1 {
                            let v = body[o];
                            unit = if v & 0x80 != 0 {
                                2f64.powi(-((v & 0x7F) as i32))
                            } else {
                                10f64.powi(-(v as i32))
                            };
                        }
                        o += len.div_ceil(4) * 4;
                    }
                    ifaces.push((linktype, unit));
                }
                // Enhanced Packet Block.
                6 if body.len() >= 20 => {
                    let id = u32e(&body, be) as usize;
                    let ts = ((u32e(&body[4..], be) as u64) << 32) | u32e(&body[8..], be) as u64;
                    let cap = u32e(&body[12..], be) as usize;
                    if let (Some(&(linktype, unit)), true) =
                        (ifaces.get(id), 20 + cap <= body.len())
                    {
                        return Ok(Some(Record {
                            ts: ts as f64 * unit,
                            linktype,
                            data: body[20..20 + cap].to_vec(),
                        }));
                    }
                }
                // Simple Packet Block: interface 0, no timestamp.
                3 if body.len() >= 4 => {
                    if let Some(&(linktype, _)) = ifaces.first() {
                        let n = (u32e(&body, be) as usize).min(body.len() - 4);
                        return Ok(Some(Record {
                            ts: 0.0,
                            linktype,
                            data: body[4..4 + n].to_vec(),
                        }));
                    }
                }
                _ => {}
            }
        }
    }
}

impl<R: Read> Iterator for Reader<R> {
    type Item = io::Result<Record>;
    fn next(&mut self) -> Option<Self::Item> {
        self.next_record().transpose()
    }
}

/// What follows the access address, read one way.
struct Reading {
    /// Coding indicator, when a byte for it was taken.
    ci: Option<u8>,
    pdu: Vec<u8>,
    crc: [u8; 3],
}

/// Read `after_aa` (everything after the access address) with or without a
/// coding indicator byte and with or without a padding byte after the PDU
/// header.
fn reading(after_aa: &[u8], with_ci: bool, padded: bool) -> Option<Reading> {
    let (ci, rest) = if with_ci {
        (Some(*after_aa.first()?), after_aa.get(1..)?)
    } else {
        (None, after_aa)
    };
    let len = *rest.get(1)? as usize;
    let skip = padded as usize;
    let payload = rest.get(2 + skip..2 + skip + len)?;
    let crc = rest.get(2 + skip + len..2 + skip + len + 3)?;
    let mut pdu = rest[..2].to_vec();
    pdu.extend_from_slice(payload);
    Some(Reading {
        ci,
        pdu,
        crc: [crc[0], crc[1], crc[2]],
    })
}

/// Pick the reading of an advertising packet whose CRC verifies, or the
/// first that fits when none does. Returns (reading, crc_ok).
fn settle(after_aa: &[u8], coded: bool, may_pad: bool) -> Option<(Reading, bool)> {
    let mut tries: Vec<(bool, bool)> = if coded {
        vec![(true, false), (false, false)]
    } else {
        vec![(false, false)]
    };
    if may_pad {
        let padded: Vec<(bool, bool)> = tries.iter().map(|&(ci, _)| (ci, true)).collect();
        tries.extend(padded);
    }
    let mut fallback = None;
    for (with_ci, padded) in tries {
        let Some(r) = reading(after_aa, with_ci, padded) else {
            continue;
        };
        if ll::crc_ok(ll::ADV_CRC_INIT, &r.pdu, &r.crc) {
            return Some((r, true));
        }
        fallback.get_or_insert(r);
    }
    fallback.map(|r| (r, false))
}

/// PHY code shared by the link type 256 flags and the nRF Sniffer flags.
fn phy_of(code: u8, ci: Option<u8>) -> Option<Phy> {
    match code {
        0 => Some(Phy::Le1M),
        1 => Some(Phy::Le2M),
        // Without a coding indicator, S=8: what advertising uses.
        2 => Some(if ci.is_some_and(|c| c & 3 == 1) {
            Phy::CodedS2
        } else {
            Phy::CodedS8
        }),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn build(
    access_address: u32,
    after_aa: &[u8],
    channel: u8,
    phy_code: u8,
    rssi: Option<f32>,
    flagged_ok: Option<bool>,
    may_pad: bool,
    n: u64,
) -> Option<RawPacket> {
    let coded = phy_code == 2;
    let (r, crc_ok) = if access_address == ll::ADV_ACCESS_ADDRESS {
        settle(after_aa, coded, may_pad)?
    } else {
        // Periodic advertising and connections use their own CRC seed,
        // which the capture does not carry: take the sniffer's word.
        (
            reading(after_aa, coded, false)?,
            flagged_ok.unwrap_or(false),
        )
    };
    Some(RawPacket {
        phy: phy_of(phy_code, r.ci)?,
        channel,
        access_address,
        pdu: r.pdu,
        crc_ok,
        rssi_dbfs: rssi.unwrap_or(0.0),
        snr_db: 0.0,
        cfo_hz: 0.0,
        fec_corrected: None,
        sample: n,
    })
}

/// Turn one captured record into a link-layer packet. `n` is the record's
/// number, kept as the packet's position. `None` for other link types and
/// for records too short to hold a packet.
///
/// Link type 251 carries no channel: its packets are reported on channel
/// 37, and must already be dewhitened.
pub fn packet(linktype: u32, d: &[u8], n: u64) -> Option<RawPacket> {
    match linktype {
        LINKTYPE_BLE_LL => {
            let aa = u32e(d.get(..4)?, false);
            build(aa, &d[4..], 37, 0, None, None, false, n)
        }
        LINKTYPE_BLE_LL_WITH_PHDR => {
            // The pseudo-header is little endian whatever the file's order.
            let flags = u16::from_le_bytes([*d.get(8)?, *d.get(9)?]);
            let channel = crate::pcap::index_of_rf_channel(d[0])?;
            let mut body = d.get(10..)?.to_vec();
            let aa = u32e(body.get(..4)?, false);
            let phy_code = (flags >> 14) as u8;
            // Bit 0 clear: PDU and CRC are still whitened. The coding
            // indicator is never whitened.
            if flags & 0x0001 == 0 {
                let from = if phy_code == 2 { 5 } else { 4 };
                if let Some(w) = body.get_mut(from..) {
                    ll::whiten(channel, w);
                }
            }
            let rssi = (flags & 0x0002 != 0).then_some(d[1] as i8 as f32);
            let flagged = (flags & 0x0400 != 0).then_some(flags & 0x0800 != 0);
            build(aa, &body[4..], channel, phy_code, rssi, flagged, false, n)
        }
        LINKTYPE_NORDIC_BLE => {
            // Ten bytes of radio metadata end right before the access
            // address: length, flags, channel, RSSI (as -dBm), event
            // counter (2), time (4). The transport header before them
            // changed size between protocol versions, so the metadata is
            // located from its own length byte and a plausible channel.
            let off = (10..d.len().saturating_sub(8).min(28)).find(|&i| {
                d[i - 10] == 10 && d[i - 8] <= 39 && {
                    let aa = u32e(&d[i..], false);
                    // Advertising channels carry the advertising address
                    // except for periodic trains on secondary channels.
                    aa == ll::ADV_ACCESS_ADDRESS || d[i - 8] < 37
                }
            })?;
            let flags = d[off - 9];
            let channel = d[off - 8];
            let aa = u32e(&d[off..], false);
            build(
                aa,
                &d[off + 4..],
                channel,
                (flags >> 4) & 0x07,
                Some(-(d[off - 7] as f32)),
                Some(flags & 0x01 != 0),
                true,
                n,
            )
        }
        _ => None,
    }
}

/// A packet from a capture, decoded.
#[derive(Debug, Clone)]
pub enum Decoded {
    /// Extended advertising or anything on LE Coded: this crate's report.
    Bt5(Box<ExtAdvReport>),
    /// Bluetooth 4 advertising on LE 1M, as the `ble` mode reports it.
    Legacy(Box<AdvReport>, u8),
}

/// Counters for one capture.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub records: u64,
    /// Records that held a link-layer packet.
    pub packets: u64,
    pub crc_failures: u64,
    /// Packets on a data or periodic access address (not decoded).
    pub not_advertising: u64,
    pub bt5: u64,
    pub legacy: u64,
}

/// Decodes the packets of one capture in order: reassembles extended
/// advertising trains and tells scan responses from advertisements. Its
/// state lasts exactly as long as the capture.
#[derive(Default)]
pub struct Session {
    assembler: Assembler,
    /// Target of the last AUX_SCAN_REQ per channel.
    scan_req: HashMap<u8, [u8; 6]>,
    /// Capture time and local instant of the first record: trains time out
    /// on the capture's clock, not on how fast the file is read.
    epoch: Option<(f64, Instant)>,
    pub stats: Stats,
}

impl Session {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, rec: &Record) -> Vec<Decoded> {
        self.stats.records += 1;
        let Some(p) = packet(rec.linktype, &rec.data, self.stats.records) else {
            return Vec::new();
        };
        self.stats.packets += 1;
        if p.access_address != ll::ADV_ACCESS_ADDRESS {
            self.stats.not_advertising += 1;
            return Vec::new();
        }
        if !p.crc_ok {
            self.stats.crc_failures += 1;
            return Vec::new();
        }
        let (channel, rssi) = (p.channel, p.rssi_dbfs);
        let pdu = p.pdu.clone();
        let Some(mut r) = ExtAdvReport::from_packet(p) else {
            return Vec::new();
        };
        if !r.is_bt5() {
            self.stats.legacy += 1;
            let rssi = (rssi != 0.0).then_some(rssi);
            return AdvReport::from_pdu(&pdu, channel, BlePhy::Le1M, true, rssi)
                .map(|a| Decoded::Legacy(Box::new(a), channel))
                .into_iter()
                .collect();
        }
        match r.kind {
            PduKind::AuxScanReq => {
                if let Some(t) = crate::scan_target(&r.packet.pdu) {
                    self.scan_req.insert(channel, t);
                }
            }
            PduKind::AuxAdvInd => {
                if let Some(t) = self.scan_req.remove(&channel) {
                    if Some(t) == r.adv_a {
                        r.kind = PduKind::AuxScanRsp;
                    }
                }
            }
            _ => {}
        }
        let now = {
            let (t0, i0) = *self.epoch.get_or_insert((rec.ts, Instant::now()));
            i0 + Duration::from_secs_f64((rec.ts - t0).clamp(0.0, 1e9))
        };
        let out: Vec<Decoded> = self
            .assembler
            .push_at(r, now)
            .into_iter()
            .map(|r| Decoded::Bt5(Box::new(r)))
            .collect();
        self.stats.bt5 += out.len() as u64;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdu::{AuxPtr, ExtPayload};

    fn ext_pdu(adv_a: [u8; 6], data: &[u8], aux: Option<AuxPtr>, adi: (u8, u16)) -> Vec<u8> {
        ExtPayload {
            adv_a: Some(adv_a),
            adi: Some(adi),
            aux_ptr: aux,
            adv_data: data.to_vec(),
            ..Default::default()
        }
        .to_pdu(true, false)
    }

    fn with_crc(pdu: &[u8]) -> Vec<u8> {
        let mut v = pdu.to_vec();
        v.extend(ll::crc_to_air(ll::crc24(ll::ADV_CRC_INIT, pdu)));
        v
    }

    /// A link type 256 record, dewhitened.
    fn phdr(channel: u8, phy: Phy, pdu: &[u8], ci: bool) -> Vec<u8> {
        let code: u16 = match phy {
            Phy::Le1M => 0,
            Phy::Le2M => 1,
            _ => 2,
        };
        let flags: u16 = 0x0001 | 0x0002 | (code << 14);
        let mut v = vec![
            crate::pcap::rf_channel(channel),
            (-70i8) as u8,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        v.extend(flags.to_le_bytes());
        v.extend(ll::ADV_ACCESS_ADDRESS.to_le_bytes());
        if ci {
            v.push(if phy == Phy::CodedS2 { 1 } else { 0 });
        }
        v.extend(with_crc(pdu));
        v
    }

    /// An nRF Sniffer record: `head` bytes of transport header, then the
    /// ten metadata bytes, then the packet.
    fn nordic(
        head: usize,
        channel: u8,
        phy_code: u8,
        pdu: &[u8],
        ci: Option<u8>,
        pad: bool,
    ) -> Vec<u8> {
        let mut v = vec![0u8; head];
        v.extend([10, 0x01 | (phy_code << 4), channel, 61, 0, 0, 1, 2, 3, 4]);
        v.extend(ll::ADV_ACCESS_ADDRESS.to_le_bytes());
        v.extend(ci);
        let body = with_crc(pdu);
        v.extend(&body[..2]);
        if pad {
            v.push(0);
        }
        v.extend(&body[2..]);
        v
    }

    fn pcap_file(linktype: u32, recs: &[(f64, Vec<u8>)]) -> Vec<u8> {
        let mut f = Vec::new();
        f.extend(0xA1B2_C3D4u32.to_le_bytes());
        f.extend([2, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        f.extend(65535u32.to_le_bytes());
        f.extend(linktype.to_le_bytes());
        for (ts, d) in recs {
            f.extend((*ts as u32).to_le_bytes());
            f.extend((((ts.fract()) * 1e6) as u32).to_le_bytes());
            f.extend((d.len() as u32).to_le_bytes());
            f.extend((d.len() as u32).to_le_bytes());
            f.extend(d);
        }
        f
    }

    fn pcapng_file(linktype: u16, recs: &[(f64, Vec<u8>)], be: bool) -> Vec<u8> {
        let w32 = |v: u32| if be { v.to_be_bytes() } else { v.to_le_bytes() };
        let w16 = |v: u16| if be { v.to_be_bytes() } else { v.to_le_bytes() };
        let block = |t: u32, body: &[u8]| {
            let mut b = Vec::new();
            let padded = body.len().div_ceil(4) * 4;
            b.extend(w32(t));
            b.extend(w32(12 + padded as u32));
            b.extend(body);
            b.resize(8 + padded, 0);
            b.extend(w32(12 + padded as u32));
            b
        };
        let mut shb = Vec::new();
        shb.extend(w32(0x1A2B_3C4D));
        shb.extend(w16(1));
        shb.extend(w16(0));
        shb.extend([0xFF; 8]);
        let mut f = block(0x0A0D_0D0A, &shb);
        let mut idb = Vec::new();
        idb.extend(w16(linktype));
        idb.extend(w16(0));
        idb.extend(w32(0));
        // if_tsresol = 9 (nanoseconds), then end of options.
        idb.extend(w16(9));
        idb.extend(w16(1));
        idb.extend([9, 0, 0, 0]);
        idb.extend(w16(0));
        idb.extend(w16(0));
        f.extend(block(1, &idb));
        // A block type readers must skip.
        f.extend(block(5, &[0u8; 12]));
        for (ts, d) in recs {
            let t = (*ts * 1e9) as u64;
            let mut epb = Vec::new();
            epb.extend(w32(0));
            epb.extend(w32((t >> 32) as u32));
            epb.extend(w32(t as u32));
            epb.extend(w32(d.len() as u32));
            epb.extend(w32(d.len() as u32));
            epb.extend(d);
            f.extend(block(6, &epb));
        }
        f
    }

    const A: [u8; 6] = [0x5C, 0x11, 0x22, 0x33, 0x44, 0x55];

    #[test]
    fn reads_pcap_and_pcapng_alike() {
        let pdu = ext_pdu(A, b"\x02\x01\x06", None, (1, 7));
        let recs = vec![
            (100.25, phdr(3, Phy::CodedS8, &pdu, true)),
            (100.5, phdr(9, Phy::Le2M, &pdu, false)),
        ];
        let a: Vec<Record> = Reader::new(&pcap_file(256, &recs)[..])
            .map(Result::unwrap)
            .collect();
        for be in [false, true] {
            let b: Vec<Record> = Reader::new(&pcapng_file(256, &recs, be)[..])
                .map(Result::unwrap)
                .collect();
            assert_eq!(a.len(), 2);
            assert_eq!(b.len(), 2);
            for (x, y) in a.iter().zip(&b) {
                assert_eq!(x.data, y.data);
                assert_eq!(x.linktype, y.linktype);
                assert!((x.ts - y.ts).abs() < 1e-5, "{} {}", x.ts, y.ts);
            }
        }
    }

    #[test]
    fn a_stream_cut_mid_record_keeps_the_whole_ones() {
        let pdu = ext_pdu(A, b"abc", None, (1, 7));
        let recs = vec![
            (1.0, phdr(3, Phy::Le1M, &pdu, false)),
            (2.0, phdr(3, Phy::Le1M, &pdu, false)),
        ];
        for file in [pcap_file(256, &recs), pcapng_file(256, &recs, false)] {
            let cut = &file[..file.len() - 5];
            let got: Vec<_> = Reader::new(cut).collect();
            assert_eq!(got.len(), 1);
            assert!(got[0].is_ok());
        }
        assert!(Reader::new(&b"not a capture"[..]).next().unwrap().is_err());
        assert!(Reader::new(&b""[..]).next().is_none());
    }

    #[test]
    fn coded_packets_with_and_without_the_indicator_byte() {
        let pdu = ext_pdu(A, b"long range", None, (2, 9));
        for (phy, ci, want) in [
            (Phy::CodedS8, true, Phy::CodedS8),
            (Phy::CodedS2, true, Phy::CodedS2),
            // No indicator byte: still read, taken as S=8.
            (Phy::CodedS8, false, Phy::CodedS8),
        ] {
            let p = packet(256, &phdr(5, phy, &pdu, ci), 1).unwrap();
            assert!(p.crc_ok, "{phy:?} ci={ci}");
            assert_eq!(p.phy, want);
            assert_eq!(p.pdu, pdu);
            assert_eq!(p.channel, 5);
            assert_eq!(p.rssi_dbfs, -70.0);
        }
    }

    #[test]
    fn whitened_records_are_dewhitened() {
        let pdu = ext_pdu(A, b"w", None, (2, 9));
        for (phy, ci) in [(Phy::Le1M, false), (Phy::CodedS8, true)] {
            let mut rec = phdr(12, phy, &pdu, ci);
            let flags = u16::from_le_bytes([rec[8], rec[9]]) & !1;
            rec[8..10].copy_from_slice(&flags.to_le_bytes());
            let from = 14 + ci as usize;
            ll::whiten(12, &mut rec[from..]);
            let p = packet(256, &rec, 1).unwrap();
            assert!(p.crc_ok, "{phy:?}");
            assert_eq!(p.pdu, pdu);
        }
    }

    #[test]
    fn nordic_records_in_every_layout() {
        let pdu = ext_pdu(A, b"nrf", None, (3, 1));
        // Transport header of 7 bytes (protocol 2 and 3) or 6 (older), with
        // and without the padding byte, on each PHY.
        for head in [7, 6] {
            for pad in [false, true] {
                for (code, ci, want) in [
                    (0, None, Phy::Le1M),
                    (1, None, Phy::Le2M),
                    (2, Some(0), Phy::CodedS8),
                    (2, Some(1), Phy::CodedS2),
                    (2, None, Phy::CodedS8),
                ] {
                    let rec = nordic(head, 17, code, &pdu, ci, pad);
                    let p = packet(272, &rec, 1)
                        .unwrap_or_else(|| panic!("head={head} pad={pad} code={code}"));
                    assert!(p.crc_ok, "head={head} pad={pad} code={code} ci={ci:?}");
                    assert_eq!(p.phy, want);
                    assert_eq!(p.channel, 17);
                    assert_eq!(p.rssi_dbfs, -61.0);
                    assert_eq!(p.pdu, pdu);
                }
            }
        }
    }

    #[test]
    fn a_damaged_packet_is_a_crc_failure_not_a_misread() {
        let pdu = ext_pdu(A, b"damaged", None, (3, 1));
        let mut rec = phdr(5, Phy::CodedS8, &pdu, true);
        let n = rec.len();
        rec[n - 6] ^= 0x10;
        let p = packet(256, &rec, 1).unwrap();
        assert!(!p.crc_ok);
        let mut s = Session::new();
        let out = s.push(&Record {
            ts: 0.0,
            linktype: 256,
            data: rec,
        });
        assert!(out.is_empty());
        assert_eq!(s.stats.crc_failures, 1);
    }

    #[test]
    fn a_session_reassembles_a_train_and_passes_legacy_through() {
        let first = b"\x05\x09xng-".to_vec();
        let rest = b"t".to_vec();
        let ptr = |ch| AuxPtr {
            channel: ch,
            ca: false,
            offset_us: 300,
            phy: 2,
        };
        let recs = [
            (10.0, 37, ext_pdu_no_addr(Some(ptr(4)), (5, 0x123))),
            (10.01, 4, ext_pdu(A, &first, Some(ptr(20)), (5, 0x123))),
            (10.02, 20, chain_pdu(&rest, (5, 0x123))),
        ];
        let mut s = Session::new();
        let mut out = Vec::new();
        for (ts, ch, pdu) in recs {
            out.extend(s.push(&Record {
                ts,
                linktype: 256,
                data: phdr(ch, Phy::CodedS8, &pdu, true),
            }));
        }
        // A Bluetooth 4 advertisement on LE 1M.
        let mut legacy = vec![0x40, 9];
        legacy.extend([0x55, 0x44, 0x33, 0x22, 0x11, 0xC0]);
        legacy.extend(b"\x02\x01\x06");
        out.extend(s.push(&Record {
            ts: 10.5,
            linktype: 256,
            data: phdr(38, Phy::Le1M, &legacy, false),
        }));
        let whole = out.iter().find_map(|d| match d {
            Decoded::Bt5(r) if r.complete && r.fragments > 1 => Some(r),
            _ => None,
        });
        let whole = whole.expect("the reassembled advertisement");
        assert_eq!(whole.adv_a, Some(A));
        assert_eq!(whole.adv_data, b"\x05\x09xng-t");
        assert!(out.iter().any(|d| matches!(d, Decoded::Legacy(_, 38))));
        assert_eq!(s.stats.legacy, 1);
        assert_eq!(s.stats.packets, 4);
    }

    fn ext_pdu_no_addr(aux: Option<AuxPtr>, adi: (u8, u16)) -> Vec<u8> {
        ExtPayload {
            adi: Some(adi),
            aux_ptr: aux,
            ..Default::default()
        }
        .to_pdu(false, false)
    }

    fn chain_pdu(data: &[u8], adi: (u8, u16)) -> Vec<u8> {
        ExtPayload {
            adi: Some(adi),
            adv_data: data.to_vec(),
            ..Default::default()
        }
        .to_pdu(false, false)
    }
}
