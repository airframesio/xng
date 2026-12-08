//! pcap files of link-layer packets, `LINKTYPE_BLUETOOTH_LE_LL_WITH_PHDR`
//! (256): the format Wireshark, Sniffle and the SDR sniffers exchange. Used
//! to check the PDU layer against captures from other tools and to write
//! xng's own decodes for them to read.
//!
//! Each record is a 10-byte pseudo-header (RF channel, signal and noise
//! power, access address offenses, reference access address, flags), then
//! the packet from the access address on. An LE Coded packet has the coding
//! indicator as one extra byte after the access address.

use crate::ll::{self, Phy};
use crate::RawPacket;

pub const LINKTYPE_BLE_LL_WITH_PHDR: u32 = 256;

const FLAG_DEWHITENED: u16 = 0x0001;
const FLAG_SIGNAL_VALID: u16 = 0x0002;
const FLAG_REF_AA_VALID: u16 = 0x0010;
const FLAG_CRC_CHECKED: u16 = 0x0400;
const FLAG_CRC_VALID: u16 = 0x0800;
const PHY_SHIFT: u16 = 14;
/// PDU type field (bits 7..9): 1 = auxiliary advertising.
const TYPE_SHIFT: u16 = 7;

/// RF channel number (0..=39, 2402 + 2k MHz) of a link-layer channel index.
pub fn rf_channel(index: u8) -> u8 {
    ((ll::channel_freq_hz(index).unwrap_or(2_402_000_000) / 1_000_000 - 2402) / 2) as u8
}

pub fn index_of_rf_channel(rf: u8) -> Option<u8> {
    ll::channel_index(2_402_000_000 + 2_000_000 * rf as u64)
}

/// Serialise packets into a pcap file image. Timestamps are derived from
/// the packet sample index at `sample_rate`.
pub fn write(packets: &[RawPacket], sample_rate: f64) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(0xA1B2_C3D4u32.to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(4u16.to_le_bytes());
    out.extend([0u8; 8]);
    out.extend(65_535u32.to_le_bytes());
    out.extend(LINKTYPE_BLE_LL_WITH_PHDR.to_le_bytes());
    for p in packets {
        let mut rec = Vec::with_capacity(p.pdu.len() + 18);
        rec.push(rf_channel(p.channel));
        rec.push(p.rssi_dbfs.clamp(-128.0, 127.0) as i8 as u8);
        rec.push(0);
        rec.push(0);
        rec.extend(p.access_address.to_le_bytes());
        let phy = match p.phy {
            Phy::Le1M => 0u16,
            Phy::Le2M => 1,
            Phy::CodedS2 | Phy::CodedS8 => 2,
        };
        let aux = (!ll::is_primary(p.channel)) as u16;
        let mut flags = FLAG_DEWHITENED
            | FLAG_SIGNAL_VALID
            | FLAG_REF_AA_VALID
            | FLAG_CRC_CHECKED
            | phy << PHY_SHIFT
            | aux << TYPE_SHIFT;
        if p.crc_ok {
            flags |= FLAG_CRC_VALID;
        }
        rec.extend(flags.to_le_bytes());
        rec.extend(p.access_address.to_le_bytes());
        match p.phy {
            Phy::CodedS8 => rec.push(0),
            Phy::CodedS2 => rec.push(1),
            _ => {}
        }
        rec.extend(&p.pdu);
        let mut crc = ll::crc_to_air(ll::crc24(ll::ADV_CRC_INIT, &p.pdu));
        if !p.crc_ok {
            crc[0] ^= 0xFF;
        }
        rec.extend(crc);
        let t = p.sample as f64 / sample_rate;
        out.extend((t as u32).to_le_bytes());
        out.extend((((t.fract()) * 1e6) as u32).to_le_bytes());
        out.extend((rec.len() as u32).to_le_bytes());
        out.extend((rec.len() as u32).to_le_bytes());
        out.extend(rec);
    }
    out
}

/// Read a pcap file image (either byte order, microsecond or nanosecond
/// timestamps). Packets are dewhitened if the capture left them whitened,
/// and `crc_ok` is computed here for advertising packets rather than taken
/// from the capture's flags. Records that are not link type 256 or are
/// truncated are skipped.
pub fn read(file: &[u8]) -> Result<Vec<RawPacket>, String> {
    if file.len() < 24 {
        return Err("not a pcap file: too short".into());
    }
    let magic = u32::from_le_bytes([file[0], file[1], file[2], file[3]]);
    let be = match magic {
        0xA1B2_C3D4 | 0xA1B2_3C4D => false,
        0xD4C3_B2A1 | 0x4D3C_B2A1 => true,
        0x0A0D_0D0A => return Err("pcapng is not supported: convert with `editcap -F pcap`".into()),
        _ => return Err("not a pcap file: bad magic".into()),
    };
    let u32at = |o: usize| -> u32 {
        let b = [file[o], file[o + 1], file[o + 2], file[o + 3]];
        if be {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        }
    };
    let link = u32at(20) & 0x0FFF_FFFF;
    if link != LINKTYPE_BLE_LL_WITH_PHDR {
        return Err(format!(
            "link type {link} is not BLUETOOTH_LE_LL_WITH_PHDR (256)"
        ));
    }
    let mut out = Vec::new();
    let mut at = 24usize;
    let mut n = 0u64;
    while at + 16 <= file.len() {
        let incl = u32at(at + 8) as usize;
        at += 16;
        if at + incl > file.len() {
            break;
        }
        let rec = &file[at..at + incl];
        at += incl;
        n += 1;
        if let Some(p) = parse_record(rec, n) {
            out.push(p);
        }
    }
    Ok(out)
}

fn parse_record(rec: &[u8], n: u64) -> Option<RawPacket> {
    if rec.len() < 10 + 4 + 2 + 3 {
        return None;
    }
    // The pseudo-header is little endian whatever the file's byte order.
    let flags = u16::from_le_bytes([rec[8], rec[9]]);
    let channel = index_of_rf_channel(rec[0])?;
    let body = &rec[10..];
    let access_address = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
    let (phy, mut rest) = match flags >> PHY_SHIFT {
        0 => (Phy::Le1M, body[4..].to_vec()),
        1 => (Phy::Le2M, body[4..].to_vec()),
        2 => {
            let phy = if body[4] & 1 == 1 {
                Phy::CodedS2
            } else {
                Phy::CodedS8
            };
            (phy, body[5..].to_vec())
        }
        _ => return None,
    };
    if rest.len() < 5 {
        return None;
    }
    if flags & FLAG_DEWHITENED == 0 {
        ll::whiten(channel, &mut rest);
    }
    let len = 2 + rest[1] as usize;
    if rest.len() < len + 3 {
        return None;
    }
    let (pdu, crc) = (&rest[..len], &rest[len..len + 3]);
    let crc_ok = if access_address == ll::ADV_ACCESS_ADDRESS {
        ll::crc_ok(ll::ADV_CRC_INIT, pdu, crc)
    } else {
        flags & FLAG_CRC_CHECKED != 0 && flags & FLAG_CRC_VALID != 0
    };
    Some(RawPacket {
        phy,
        channel,
        access_address,
        pdu: pdu.to_vec(),
        crc_ok,
        rssi_dbfs: if flags & FLAG_SIGNAL_VALID != 0 {
            rec[1] as i8 as f32
        } else {
            0.0
        },
        snr_db: 0.0,
        cfo_hz: 0.0,
        fec_corrected: None,
        sample: n,
    })
}

/// One tab-separated line describing packet number `n`, in the columns
/// `bench/ble5/compare.sh` asks tshark for, numbers in decimal and
/// addresses as `aa:bb:cc:dd:ee:ff`:
///
/// number, PDU type, TxAdd (when there is an AdvA), RxAdd (when there is a
/// TargetA), length, extended header length, AdvMode, AdvA, TargetA, SID,
/// DID, AuxPtr channel, CA, offset units, offset, PHY, SyncInfo access
/// address, CRC init, event counter, interval, TxPower, AD types
/// (comma separated), CRC incorrect.
pub fn summary_row(n: usize, p: &RawPacket) -> String {
    use crate::pdu::{ad_structures, AdvHeader, ExtPayload, PDU_TYPE_EXT};
    fn opt<T: ToString>(v: Option<T>) -> String {
        v.map(|v| v.to_string()).unwrap_or_default()
    }
    let addr = |a: &Option<[u8; 6]>| a.as_ref().map(crate::pdu::addr_string).unwrap_or_default();
    let hdr = AdvHeader::parse([p.pdu[0], p.pdu[1]]);
    let ext = (hdr.pdu_type == PDU_TYPE_EXT)
        .then(|| ExtPayload::parse(&p.pdu[2..]))
        .flatten();
    let mut c: Vec<String> = vec![n.to_string(), hdr.pdu_type.to_string()];
    match &ext {
        Some(e) => {
            let raw = &p.pdu[2..];
            // The AuxPtr as its raw fields, which is how a dissector shows it.
            let aux = e.aux_ptr.map(|_| {
                let at = 2
                    + e.adv_a.map_or(0, |_| 6)
                    + e.target_a.map_or(0, |_| 6)
                    + e.cte_info.map_or(0, |_| 1)
                    + e.adi.map_or(0, |_| 2);
                raw[at] as u32 | (raw[at + 1] as u32) << 8 | (raw[at + 2] as u32) << 16
            });
            let si = e.sync_info.as_ref();
            let types: Vec<String> = ad_structures(&e.adv_data)
                .map(|(t, _)| t.to_string())
                .collect();
            c.extend([
                opt(e.adv_a.map(|_| hdr.tx_add as u8)),
                opt(e.target_a.map(|_| hdr.rx_add as u8)),
                hdr.length.to_string(),
                (raw[0] & 0x3F).to_string(),
                e.adv_mode_bits.to_string(),
                addr(&e.adv_a),
                addr(&e.target_a),
                opt(e.adi.map(|a| a.0)),
                opt(e.adi.map(|a| a.1)),
                opt(aux.map(|v| v & 0x3F)),
                opt(aux.map(|v| (v >> 6) & 1)),
                opt(aux.map(|v| (v >> 7) & 1)),
                opt(aux.map(|v| (v >> 8) & 0x1FFF)),
                opt(aux.map(|v| (v >> 21) & 7)),
                opt(si.map(|s| s.access_address)),
                opt(si.map(|s| s.crc_init)),
                opt(si.map(|s| s.event_counter)),
                opt(si.map(|s| s.interval_us / 1250)),
                opt(e.tx_power),
                types.join(","),
            ]);
        }
        None => {
            c.extend([String::new(), String::new(), hdr.length.to_string()]);
            c.extend(std::iter::repeat(String::new()).take(17));
        }
    }
    c.push((!p.crc_ok as u8).to_string());
    c.join("\t")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rf_channel_numbering() {
        assert_eq!(rf_channel(37), 0);
        assert_eq!(rf_channel(0), 1);
        assert_eq!(rf_channel(38), 12);
        assert_eq!(rf_channel(39), 39);
        for i in 0..40 {
            assert_eq!(index_of_rf_channel(rf_channel(i)), Some(i));
        }
    }

    #[test]
    fn round_trip_keeps_phy_and_crc() {
        let mk = |phy, channel, ok| RawPacket {
            phy,
            channel,
            access_address: ll::ADV_ACCESS_ADDRESS,
            pdu: vec![0x47, 0x03, 0x02, 0x01, 0x40],
            crc_ok: ok,
            rssi_dbfs: -41.0,
            snr_db: 0.0,
            cfo_hz: 0.0,
            fec_corrected: None,
            sample: 0,
        };
        let pkts = vec![
            mk(Phy::CodedS8, 37, true),
            mk(Phy::CodedS2, 5, true),
            mk(Phy::Le2M, 20, true),
            mk(Phy::Le1M, 39, false),
        ];
        let back = read(&write(&pkts, 4e6)).unwrap();
        assert_eq!(back.len(), 4);
        for (a, b) in pkts.iter().zip(&back) {
            assert_eq!(
                (a.phy, a.channel, a.crc_ok, &a.pdu),
                (b.phy, b.channel, b.crc_ok, &b.pdu)
            );
            assert_eq!(b.rssi_dbfs, -41.0);
        }
    }

    #[test]
    fn rejects_other_files() {
        assert!(read(b"nope").is_err());
        let mut f = write(&[], 4e6);
        f[20] = 1;
        f[21] = 0;
        assert!(read(&f).unwrap_err().contains("link type 1"));
    }
}
