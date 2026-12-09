//! Capture-file I/O for corpus testing: reads classic pcap and pcapng, and
//! turns the three BLE link-layer link types into [`AdvReport`]s.
//!
//! | Link type | Name | Notes |
//! |---|---|---|
//! | 251 | `LINKTYPE_BLUETOOTH_LE_LL` | access address + PDU + CRC, no radio metadata |
//! | 256 | `LINKTYPE_BLUETOOTH_LE_LL_WITH_PHDR` | 10-byte pseudo-header (channel, power, flags) |
//! | 272 | `LINKTYPE_NORDIC_BLE` | nRF Sniffer for Bluetooth LE |
//!
//! Layouts are from the tcpdump.org link-type registry and the nRF Sniffer
//! user guide; see PROVENANCE.md. Only advertising-channel packets (access
//! address 0x8E89BED6) become reports. The writer emits link type 256 so
//! what xng decodes from IQ can be opened in Wireshark and compared.

use crate::ble::{ll, AdvReport, Phy};
use std::io::{self, Write};
use std::path::Path;

pub const LINKTYPE_BLUETOOTH_LE_LL: u32 = 251;
pub const LINKTYPE_BLUETOOTH_BREDR_BB: u32 = 255;
pub const LINKTYPE_BLUETOOTH_LE_LL_WITH_PHDR: u32 = 256;
pub const LINKTYPE_NORDIC_BLE: u32 = 272;

/// One captured packet with its link type.
#[derive(Debug, Clone, PartialEq)]
pub struct PcapPacket {
    /// Capture time, Unix seconds.
    pub ts: f64,
    pub linktype: u32,
    pub data: Vec<u8>,
}

fn rd16(b: &[u8], be: bool) -> u16 {
    let a = [b[0], b[1]];
    if be { u16::from_be_bytes(a) } else { u16::from_le_bytes(a) }
}

fn rd32(b: &[u8], be: bool) -> u32 {
    let a = [b[0], b[1], b[2], b[3]];
    if be { u32::from_be_bytes(a) } else { u32::from_le_bytes(a) }
}

/// Parse a whole capture file image (pcap or pcapng). A truncated final
/// record ends the read without an error.
pub fn read_packets(bytes: &[u8]) -> Result<Vec<PcapPacket>, String> {
    if bytes.len() < 12 {
        return Err("capture file too short".into());
    }
    match rd32(bytes, false) {
        0x0A0D_0D0A => read_pcapng(bytes),
        0xA1B2_C3D4 => read_pcap(bytes, false, 1e-6),
        0xA1B2_3C4D => read_pcap(bytes, false, 1e-9),
        0xD4C3_B2A1 => read_pcap(bytes, true, 1e-6),
        0x4D3C_B2A1 => read_pcap(bytes, true, 1e-9),
        other => Err(format!("not a pcap or pcapng file (magic {other:08x})")),
    }
}

fn read_pcap(bytes: &[u8], be: bool, frac: f64) -> Result<Vec<PcapPacket>, String> {
    if bytes.len() < 24 {
        return Err("pcap header truncated".into());
    }
    // The upper bits of the network field can carry FCS information.
    let linktype = rd32(&bytes[20..], be) & 0x0FFF_FFFF;
    let mut out = Vec::new();
    let mut p = 24;
    while p + 16 <= bytes.len() {
        let sec = rd32(&bytes[p..], be) as f64;
        let sub = rd32(&bytes[p + 4..], be) as f64;
        let incl = rd32(&bytes[p + 8..], be) as usize;
        p += 16;
        if incl > bytes.len() - p {
            break;
        }
        out.push(PcapPacket { ts: sec + sub * frac, linktype, data: bytes[p..p + incl].to_vec() });
        p += incl;
    }
    Ok(out)
}

fn read_pcapng(bytes: &[u8]) -> Result<Vec<PcapPacket>, String> {
    let mut out = Vec::new();
    let mut be = false;
    // Per-section interface table: (link type, seconds per timestamp unit).
    let mut ifaces: Vec<(u32, f64)> = Vec::new();
    let mut p = 0;
    while p + 12 <= bytes.len() {
        let raw_type = rd32(&bytes[p..], false);
        if raw_type == 0x0A0D_0D0A {
            be = match rd32(&bytes[p + 8..], false) {
                0x1A2B_3C4D => false,
                0x4D3C_2B1A => true,
                _ => return Err("bad pcapng byte-order magic".into()),
            };
            ifaces.clear();
        }
        let btype = rd32(&bytes[p..], be);
        let blen = rd32(&bytes[p + 4..], be) as usize;
        if blen < 12 || blen > bytes.len() - p {
            break;
        }
        let body = &bytes[p + 8..p + blen - 4];
        match btype {
            // Interface Description Block.
            1 if body.len() >= 8 => {
                let linktype = rd16(body, be) as u32;
                let mut unit = 1e-6;
                let mut o = 8;
                while o + 4 <= body.len() {
                    let code = rd16(&body[o..], be);
                    let len = rd16(&body[o + 2..], be) as usize;
                    o += 4;
                    if code == 0 || o + len > body.len() {
                        break;
                    }
                    // if_tsresol: power of ten, or of two when the MSB is set.
                    if code == 9 && len == 1 {
                        let v = body[o];
                        unit = if v & 0x80 != 0 { 2f64.powi(-((v & 0x7F) as i32)) } else { 10f64.powi(-(v as i32)) };
                    }
                    o += len.div_ceil(4) * 4;
                }
                ifaces.push((linktype, unit));
            }
            // Enhanced Packet Block.
            6 if body.len() >= 20 => {
                let id = rd32(body, be) as usize;
                let ts = ((rd32(&body[4..], be) as u64) << 32) | rd32(&body[8..], be) as u64;
                let cap = rd32(&body[12..], be) as usize;
                if let (Some(&(linktype, unit)), true) = (ifaces.get(id), 20 + cap <= body.len()) {
                    out.push(PcapPacket { ts: ts as f64 * unit, linktype, data: body[20..20 + cap].to_vec() });
                }
            }
            // Simple Packet Block: belongs to interface 0, no timestamp.
            3 if body.len() >= 4 => {
                if let Some(&(linktype, _)) = ifaces.first() {
                    let n = (rd32(body, be) as usize).min(body.len() - 4);
                    out.push(PcapPacket { ts: 0.0, linktype, data: body[4..4 + n].to_vec() });
                }
            }
            _ => {}
        }
        p += blen;
    }
    Ok(out)
}

/// Read every packet of a capture file.
pub fn read_file(path: impl AsRef<Path>) -> io::Result<Vec<PcapPacket>> {
    let bytes = std::fs::read(path)?;
    read_packets(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Access address + PDU + CRC (as in link type 251) to a report. The CRC is
/// always recomputed; `None` for non-advertising access addresses.
fn report_from_ll(ll_bytes: &[u8], channel: u8, phy: Phy, rssi: Option<f32>) -> Option<AdvReport> {
    if ll_bytes.len() < 9 || rd32(ll_bytes, false) != ll::ADV_ACCESS_ADDRESS {
        return None;
    }
    let pdu_len = 2 + ll_bytes[5] as usize;
    let body = &ll_bytes[4..];
    if body.len() < pdu_len + 3 {
        return None;
    }
    let ok = ll::crc_ok(ll::ADV_CRC_INIT, &body[..pdu_len], &body[pdu_len..pdu_len + 3]);
    AdvReport::from_pdu(&body[..pdu_len], channel, phy, ok, rssi)
}

/// Convert one captured packet to an advertising report, if it is a BLE
/// advertising-channel packet in a supported link type.
///
/// Link type 251 carries no channel, so its reports say channel 37.
pub fn ble_report(pkt: &PcapPacket) -> Option<AdvReport> {
    let d = &pkt.data;
    match pkt.linktype {
        LINKTYPE_BLUETOOTH_LE_LL => report_from_ll(d, 37, Phy::Le1M, None),
        LINKTYPE_BLUETOOTH_LE_LL_WITH_PHDR => {
            if d.len() < 10 {
                return None;
            }
            let flags = u16::from_le_bytes([d[8], d[9]]);
            let channel = ll::index_from_rf_channel(d[0])?;
            let rssi = (flags & 0x0002 != 0).then_some(d[1] as i8 as f32);
            let phy = match flags >> 14 {
                1 => Phy::Le2M,
                // Coding scheme is in the packet's CI field; S=8 is the
                // advertising default.
                2 => Phy::LeCodedS8,
                _ => Phy::Le1M,
            };
            let mut body = d[10..].to_vec();
            // Bit 0 clear: PDU and CRC are still whitened.
            if flags & 0x0001 == 0 && body.len() > 4 {
                ll::whiten(channel, &mut body[4..]);
            }
            report_from_ll(&body, channel, phy, rssi)
        }
        LINKTYPE_NORDIC_BLE => {
            // Radio metadata sits in the ten bytes before the access
            // address: length, flags, channel, RSSI (as -dBm), event
            // counter (2), time (4). Locate the address rather than trust a
            // per-version header length.
            let aa = ll::ADV_ACCESS_ADDRESS.to_le_bytes();
            let off = (10..d.len().saturating_sub(8).min(28)).find(|&i| d[i..i + 4] == aa)?;
            let flags = d[off - 9];
            let channel = d[off - 8];
            if channel > 39 {
                return None;
            }
            let rssi = Some(-(d[off - 7] as f32));
            let phy = match (flags >> 4) & 0x07 {
                1 => Phy::Le2M,
                2 => Phy::LeCodedS8,
                _ => Phy::Le1M,
            };
            let ll_bytes = &d[off..];
            // Older sniffer firmware inserts a padding byte after the
            // two-byte PDU header. Accept whichever layout the CRC confirms.
            if let Some(r) = report_from_ll(ll_bytes, channel, phy, rssi).filter(|r| r.crc_ok) {
                return Some(r);
            }
            if ll_bytes.len() > 7 {
                let mut unpadded = ll_bytes[..6].to_vec();
                unpadded.extend_from_slice(&ll_bytes[7..]);
                if let Some(r) = report_from_ll(&unpadded, channel, phy, rssi).filter(|r| r.crc_ok) {
                    return Some(r);
                }
            }
            // Neither verifies: report the unpadded reading as a CRC failure.
            report_from_ll(ll_bytes, channel, phy, rssi)
        }
        _ => None,
    }
}

/// Read a capture and return its BLE advertising reports with timestamps.
pub fn read_ble(path: impl AsRef<Path>) -> io::Result<Vec<(f64, AdvReport)>> {
    Ok(read_file(path)?.iter().filter_map(|p| ble_report(p).map(|r| (p.ts, r))).collect())
}

/// Writes classic little-endian microsecond pcap.
pub struct PcapWriter<W: Write> {
    out: W,
}

impl<W: Write> PcapWriter<W> {
    pub fn new(mut out: W, linktype: u32) -> io::Result<Self> {
        out.write_all(&0xA1B2_C3D4u32.to_le_bytes())?;
        out.write_all(&2u16.to_le_bytes())?;
        out.write_all(&4u16.to_le_bytes())?;
        out.write_all(&[0u8; 8])?;
        out.write_all(&65535u32.to_le_bytes())?;
        out.write_all(&linktype.to_le_bytes())?;
        Ok(Self { out })
    }

    /// Append one raw record.
    pub fn write_raw(&mut self, ts: f64, data: &[u8]) -> io::Result<()> {
        let sec = ts.floor();
        let usec = ((ts - sec) * 1e6).round().min(999_999.0);
        self.out.write_all(&(sec as u32).to_le_bytes())?;
        self.out.write_all(&(usec as u32).to_le_bytes())?;
        self.out.write_all(&(data.len() as u32).to_le_bytes())?;
        self.out.write_all(&(data.len() as u32).to_le_bytes())?;
        self.out.write_all(data)
    }

    pub fn into_inner(self) -> W {
        self.out
    }
}

/// The link type 256 record for a report: pseudo-header, access address,
/// PDU and a CRC recomputed from the PDU (so a report whose CRC failed is
/// written with a deliberately wrong CRC and the "CRC valid" flag clear).
pub fn ble_phdr_record(r: &AdvReport) -> Vec<u8> {
    let mut rec = Vec::with_capacity(17 + r.pdu.len());
    rec.push(ll::rf_channel(r.channel).unwrap_or(0));
    let rssi = r.rssi_db.map(|v| v.round().clamp(-128.0, 127.0) as i8);
    rec.push(rssi.unwrap_or(0) as u8);
    rec.push(0); // noise power: not measured
    rec.push(0); // access address offenses
    rec.extend(r.access_address.to_le_bytes()); // reference access address
    // Dewhitened, reference AA valid, CRC checked; PDU type 0 (advertising).
    let mut flags: u16 = 0x0001 | 0x0010 | 0x0400;
    if rssi.is_some() {
        flags |= 0x0002;
    }
    if r.crc_ok {
        flags |= 0x0800;
    }
    flags |= match r.phy {
        Phy::Le1M => 0,
        Phy::Le2M => 1 << 14,
        Phy::LeCodedS2 | Phy::LeCodedS8 => 2 << 14,
    };
    rec.extend(flags.to_le_bytes());
    rec.extend(r.access_address.to_le_bytes());
    rec.extend_from_slice(&r.pdu);
    let mut crc = ll::crc24_wire(ll::ADV_CRC_INIT, &r.pdu);
    if !r.crc_ok {
        crc[0] ^= 0xFF;
    }
    rec.extend(crc);
    rec
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ble::{build_adv_pdu, PduType};

    fn sample() -> AdvReport {
        let pdu = build_adv_pdu(PduType::AdvInd, true, &[0xC0, 1, 2, 3, 4, 5], &[0x02, 0x01, 0x06]);
        AdvReport::from_pdu(&pdu, 38, Phy::Le1M, true, Some(-61.0)).unwrap()
    }

    #[test]
    fn phdr_roundtrip_through_pcap() {
        let r = sample();
        let mut w = PcapWriter::new(Vec::new(), LINKTYPE_BLUETOOTH_LE_LL_WITH_PHDR).unwrap();
        w.write_raw(1_700_000_000.25, &ble_phdr_record(&r)).unwrap();
        let mut bad = r.clone();
        bad.crc_ok = false;
        w.write_raw(1_700_000_001.0, &ble_phdr_record(&bad)).unwrap();
        let pkts = read_packets(&w.into_inner()).unwrap();
        assert_eq!(pkts.len(), 2);
        assert!((pkts[0].ts - 1_700_000_000.25).abs() < 1e-5);
        assert_eq!(ble_report(&pkts[0]).unwrap(), r);
        assert!(!ble_report(&pkts[1]).unwrap().crc_ok);
    }

    #[test]
    fn whitened_phdr_and_plain_ll() {
        let r = sample();
        let mut rec = ble_phdr_record(&r);
        // Clear "dewhitened" and whiten PDU + CRC as on air.
        rec[8] &= !0x01;
        ll::whiten(38, &mut rec[14..]);
        let pkt = PcapPacket { ts: 0.0, linktype: LINKTYPE_BLUETOOTH_LE_LL_WITH_PHDR, data: rec };
        assert_eq!(ble_report(&pkt).unwrap(), r);

        let plain = ble_phdr_record(&r)[10..].to_vec();
        let got = ble_report(&PcapPacket { ts: 0.0, linktype: LINKTYPE_BLUETOOTH_LE_LL, data: plain }).unwrap();
        assert!(got.crc_ok);
        assert_eq!(got.adv_addr, r.adv_addr);
        assert_eq!(got.channel, 37);
    }

    #[test]
    fn nordic_with_and_without_padding() {
        let r = sample();
        let ll_bytes = ble_phdr_record(&r)[10..].to_vec();
        // board, 6-byte sniffer header, then the 10-byte packet header.
        let mut head = vec![0x03, 0x06, 0x00, 0x02, 0x01, 0x00, 0x06];
        head.extend([10, 0x01, 38, 61, 0, 0, 0, 0, 0, 0]);
        let mut a = head.clone();
        a.extend(&ll_bytes);
        let got = ble_report(&PcapPacket { ts: 0.0, linktype: LINKTYPE_NORDIC_BLE, data: a }).unwrap();
        assert_eq!(got, r);
        let mut b = head;
        b.extend(&ll_bytes[..6]);
        b.push(0);
        b.extend(&ll_bytes[6..]);
        let got = ble_report(&PcapPacket { ts: 0.0, linktype: LINKTYPE_NORDIC_BLE, data: b }).unwrap();
        assert_eq!(got, r);
    }

    #[test]
    fn pcapng_minimal() {
        let mut f = Vec::new();
        let block = |btype: u32, body: &[u8]| {
            let len = (12 + body.len()) as u32;
            let mut b = btype.to_le_bytes().to_vec();
            b.extend(len.to_le_bytes());
            b.extend(body);
            b.extend(len.to_le_bytes());
            b
        };
        let mut shb = 0x1A2B_3C4Du32.to_le_bytes().to_vec();
        shb.extend([1, 0, 0, 0]);
        shb.extend((-1i64).to_le_bytes());
        f.extend(block(0x0A0D_0D0A, &shb));
        let mut idb = 251u16.to_le_bytes().to_vec();
        idb.extend([0, 0]);
        idb.extend(0u32.to_le_bytes());
        // if_tsresol = 9 (nanoseconds), padded; then opt_endofopt.
        idb.extend([9, 0, 1, 0, 9, 0, 0, 0, 0, 0, 0, 0]);
        f.extend(block(1, &idb));
        let data = ble_phdr_record(&sample())[10..].to_vec();
        let mut epb = 0u32.to_le_bytes().to_vec();
        let ts: u64 = 5_500_000_000;
        epb.extend(((ts >> 32) as u32).to_le_bytes());
        epb.extend((ts as u32).to_le_bytes());
        epb.extend((data.len() as u32).to_le_bytes());
        epb.extend((data.len() as u32).to_le_bytes());
        epb.extend(&data);
        while epb.len() % 4 != 0 {
            epb.push(0);
        }
        f.extend(block(6, &epb));
        let pkts = read_packets(&f).unwrap();
        assert_eq!(pkts.len(), 1);
        assert_eq!(pkts[0].linktype, 251);
        assert!((pkts[0].ts - 5.5).abs() < 1e-9);
        assert!(ble_report(&pkts[0]).unwrap().crc_ok);
    }

    #[test]
    fn rejects_garbage() {
        assert!(read_packets(&[0u8; 40]).is_err());
        assert!(read_packets(&[1, 2, 3]).is_err());
    }
}
