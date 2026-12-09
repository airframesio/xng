//! Just enough of the Bluetooth LE link layer to lift AdvData out of an
//! advertising-channel PDU that a sniffer already demodulated: the legacy
//! advertising PDUs and the Common Extended Advertising Payload Format
//! (Core Vol 6 Part B §2.3). No demodulation happens here.

/// The advertising access address (Core Vol 6 Part B §2.1.2).
pub const ADV_ACCESS_ADDRESS: u32 = 0x8E89_BED6;

/// What an advertising PDU contributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvPdu {
    /// PDU type nibble (0 ADV_IND, 2 ADV_NONCONN_IND, 4 SCAN_RSP,
    /// 6 ADV_SCAN_IND, 7 extended).
    pub pdu_type: u8,
    /// Advertiser address, most significant byte first.
    pub adv_a: Option<[u8; 6]>,
    /// TxAdd: the advertiser address is random.
    pub tx_add: bool,
    /// Legacy PDU (false for ADV_EXT_IND / AUX_* PDUs).
    pub legacy: bool,
    /// Extended: (set ID, data ID).
    pub adi: Option<(u8, u16)>,
    /// Extended: the PDU points at a further auxiliary packet.
    pub has_aux_ptr: bool,
    pub adv_data: Vec<u8>,
}

fn addr_msb_first(b: &[u8]) -> [u8; 6] {
    [b[5], b[4], b[3], b[2], b[1], b[0]]
}

/// Parse an advertising-channel PDU (2-byte header, then payload; no access
/// address, no CRC). Returns `None` for PDU types that carry no AdvData and
/// for malformed PDUs.
pub fn parse_adv_pdu(pdu: &[u8]) -> Option<AdvPdu> {
    if pdu.len() < 2 {
        return None;
    }
    let pdu_type = pdu[0] & 0x0F;
    let tx_add = pdu[0] & 0x40 != 0;
    let len = pdu[1] as usize;
    let payload = pdu.get(2..2 + len)?;
    match pdu_type {
        // ADV_IND, ADV_NONCONN_IND, SCAN_RSP, ADV_SCAN_IND: AdvA + AdvData.
        0 | 2 | 4 | 6 => {
            if payload.len() < 6 || payload.len() > 37 {
                return None;
            }
            Some(AdvPdu {
                pdu_type,
                adv_a: Some(addr_msb_first(&payload[..6])),
                tx_add,
                legacy: true,
                adi: None,
                has_aux_ptr: false,
                adv_data: payload[6..].to_vec(),
            })
        }
        // ADV_EXT_IND / AUX_ADV_IND / AUX_SCAN_RSP / AUX_SYNC_IND /
        // AUX_CHAIN_IND share one layout.
        7 => {
            let (&first, rest) = payload.split_first()?;
            let hdr_len = (first & 0x3F) as usize;
            let hdr = rest.get(..hdr_len)?;
            let adv_data = &rest[hdr_len..];
            let mut adv_a = None;
            let mut adi = None;
            let mut has_aux_ptr = false;
            if let Some((&flags, mut f)) = hdr.split_first() {
                let mut take = |n: usize| -> Option<&[u8]> {
                    let (a, b) = (f.get(..n)?, &f[n..]);
                    f = b;
                    Some(a)
                };
                if flags & 0x01 != 0 {
                    adv_a = Some(addr_msb_first(take(6)?));
                }
                if flags & 0x02 != 0 {
                    take(6)?; // TargetA
                }
                if flags & 0x04 != 0 {
                    take(1)?; // CTEInfo
                }
                if flags & 0x08 != 0 {
                    let a = take(2)?;
                    let v = u16::from_le_bytes([a[0], a[1]]);
                    adi = Some(((v >> 12) as u8, v & 0x0FFF));
                }
                if flags & 0x10 != 0 {
                    take(3)?;
                    has_aux_ptr = true;
                }
                if flags & 0x20 != 0 {
                    take(18)?; // SyncInfo
                }
                if flags & 0x40 != 0 {
                    take(1)?; // TxPower
                }
            }
            Some(AdvPdu {
                pdu_type,
                adv_a,
                tx_add,
                legacy: false,
                adi,
                has_aux_ptr,
                adv_data: adv_data.to_vec(),
            })
        }
        _ => None,
    }
}

/// The link-layer CRC-24 (Core Vol 6 Part B §3.1.1), polynomial
/// x^24 + x^10 + x^9 + x^6 + x^4 + x^3 + x + 1, bits fed least significant
/// first. `init` is the CRC preset as written in the spec (0x555555 on the
/// advertising channels). The result's low byte is the first CRC byte on air.
pub fn crc24(init: u32, pdu: &[u8]) -> u32 {
    // The register is kept bit-reversed so that the shift direction matches
    // the on-air (LSB-first) bit order.
    let mut state = 0u32;
    for i in 0..24 {
        if init & (1 << i) != 0 {
            state |= 1 << (23 - i);
        }
    }
    for &byte in pdu {
        let mut cur = byte;
        for _ in 0..8 {
            let next = (state ^ cur as u32) & 1;
            cur >>= 1;
            state >>= 1;
            if next != 0 {
                state |= 1 << 23;
                state ^= 0x5A_6000;
            }
        }
    }
    state
}

/// Check the three CRC bytes that follow a PDU on an advertising channel.
pub fn adv_crc_ok(pdu: &[u8], crc: &[u8]) -> bool {
    if crc.len() != 3 {
        return false;
    }
    let c = crc24(0x55_5555, pdu);
    crc == [c as u8, (c >> 8) as u8, (c >> 16) as u8]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_nonconn() {
        let mut pdu = vec![0x42, 0x09, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x02, 0x01, 0x06];
        let p = parse_adv_pdu(&pdu).unwrap();
        assert_eq!(p.pdu_type, 2);
        assert!(p.legacy && p.tx_add);
        assert_eq!(p.adv_a, Some([0x11, 0x22, 0x33, 0x44, 0x55, 0x66]));
        assert_eq!(p.adv_data, [0x02, 0x01, 0x06]);
        // A length that runs past the buffer is rejected.
        pdu[1] = 0x20;
        assert!(parse_adv_pdu(&pdu).is_none());
    }

    #[test]
    fn extended_with_adva_and_adi() {
        // Header from the opendroneid long range sample capture.
        let pdu = [
            0x07, 0x0D, 0x09, 0x09, 0x1c, 0x2f, 0xeb, 0xea, 0x7d, 0xe0, 0x75, 0x0e, 0x02, 0x01, 0x06,
        ];
        let p = parse_adv_pdu(&pdu).unwrap();
        assert!(!p.legacy && !p.has_aux_ptr);
        assert_eq!(p.adv_a, Some([0xe0, 0x7d, 0xea, 0xeb, 0x2f, 0x1c]));
        assert_eq!(p.adi, Some((0, 0xe75)));
        assert_eq!(p.adv_data, [0x02, 0x01, 0x06]);
    }

    #[test]
    fn extended_header_overrun_is_rejected() {
        // Claims AdvA but the extended header is only one byte long.
        assert!(parse_adv_pdu(&[0x07, 0x02, 0x01, 0x01]).is_none());
        // ADV_EXT_IND with only an AuxPtr: no address, no data.
        let p = parse_adv_pdu(&[0x07, 0x05, 0x04, 0x10, 0x0a, 0x00, 0x20]).unwrap();
        assert!(p.has_aux_ptr && p.adv_a.is_none() && p.adv_data.is_empty());
    }

    #[test]
    fn connect_and_scan_requests_carry_no_data() {
        assert!(parse_adv_pdu(&[0x03, 0x0C, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_none());
    }
}
