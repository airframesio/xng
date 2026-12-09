//! BLE link layer: advertising-channel PDUs (Bluetooth Core Specification
//! Vol 6 Part B §2.3) and the shared [`AdvReport`] that every higher layer
//! (Remote ID, extended advertising, the dashboard) consumes.

pub mod ad;
pub mod demod;
pub mod ll;
pub mod tables;

pub use ad::{ad_structures, service_data16, AdStructure};
pub use ll::{channel_for_freq, channel_freq_hz, crc24, crc24_wire, whiten, ADV_ACCESS_ADDRESS, ADV_CRC_INIT};

use serde::{Deserialize, Serialize};

/// LE physical layer a packet was received on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phy {
    /// LE 1M: 1 Msym/s GFSK, uncoded.
    Le1M,
    /// LE 2M: 2 Msym/s GFSK, uncoded.
    Le2M,
    /// LE Coded, S=2 (500 kb/s).
    LeCodedS2,
    /// LE Coded, S=8 (125 kb/s, "long range").
    LeCodedS8,
}

impl Phy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Phy::Le1M => "1M",
            Phy::Le2M => "2M",
            Phy::LeCodedS2 => "coded-s2",
            Phy::LeCodedS8 => "coded-s8",
        }
    }
}

/// Advertising physical channel PDU type (header bits 0–3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PduType {
    AdvInd,
    AdvDirectInd,
    AdvNonconnInd,
    ScanReq,
    ScanRsp,
    ConnectInd,
    AdvScanInd,
    /// ADV_EXT_IND on a primary channel; the same code is AUX_ADV_IND,
    /// AUX_SCAN_RSP, AUX_SYNC_IND and AUX_CHAIN_IND on secondary channels.
    AdvExtInd,
    AuxConnectRsp,
    Reserved(u8),
}

impl PduType {
    pub fn from_bits(v: u8) -> Self {
        match v & 0x0F {
            0 => PduType::AdvInd,
            1 => PduType::AdvDirectInd,
            2 => PduType::AdvNonconnInd,
            3 => PduType::ScanReq,
            4 => PduType::ScanRsp,
            5 => PduType::ConnectInd,
            6 => PduType::AdvScanInd,
            7 => PduType::AdvExtInd,
            8 => PduType::AuxConnectRsp,
            other => PduType::Reserved(other),
        }
    }

    pub fn bits(&self) -> u8 {
        match self {
            PduType::AdvInd => 0,
            PduType::AdvDirectInd => 1,
            PduType::AdvNonconnInd => 2,
            PduType::ScanReq => 3,
            PduType::ScanRsp => 4,
            PduType::ConnectInd => 5,
            PduType::AdvScanInd => 6,
            PduType::AdvExtInd => 7,
            PduType::AuxConnectRsp => 8,
            PduType::Reserved(v) => *v,
        }
    }

    /// Lower-case name used as the message `kind`.
    pub fn as_str(&self) -> &'static str {
        match self {
            PduType::AdvInd => "adv_ind",
            PduType::AdvDirectInd => "adv_direct_ind",
            PduType::AdvNonconnInd => "adv_nonconn_ind",
            PduType::ScanReq => "scan_req",
            PduType::ScanRsp => "scan_rsp",
            PduType::ConnectInd => "connect_ind",
            PduType::AdvScanInd => "adv_scan_ind",
            PduType::AdvExtInd => "adv_ext_ind",
            PduType::AuxConnectRsp => "aux_connect_rsp",
            PduType::Reserved(_) => "reserved",
        }
    }

    /// True for the PDUs an advertiser sends that carry advertising data.
    pub fn carries_adv_data(&self) -> bool {
        matches!(
            self,
            PduType::AdvInd | PduType::AdvNonconnInd | PduType::AdvScanInd | PduType::ScanRsp
        )
    }
}

/// Device address type (Vol 6 Part B §1.3). A random address is classified
/// by its two most significant bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddrType {
    /// IEEE-assigned public address (the top three octets are an OUI).
    Public,
    /// Random static: fixed until the device is power-cycled.
    RandomStatic,
    /// Resolvable private address: rotates, resolvable with the IRK.
    RandomResolvable,
    /// Non-resolvable private address: rotates, not resolvable.
    RandomNonResolvable,
    /// Random address with the reserved sub-type bits `10`.
    RandomReserved,
}

impl AddrType {
    /// Classify from the header's TxAdd/RxAdd bit and the address in
    /// display order (most significant octet first).
    pub fn classify(random: bool, addr: &[u8; 6]) -> Self {
        if !random {
            return AddrType::Public;
        }
        match addr[0] >> 6 {
            0b11 => AddrType::RandomStatic,
            0b01 => AddrType::RandomResolvable,
            0b00 => AddrType::RandomNonResolvable,
            _ => AddrType::RandomReserved,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            AddrType::Public => "public",
            AddrType::RandomStatic => "random_static",
            AddrType::RandomResolvable => "random_resolvable",
            AddrType::RandomNonResolvable => "random_non_resolvable",
            AddrType::RandomReserved => "random_reserved",
        }
    }

    pub fn is_random(&self) -> bool {
        !matches!(self, AddrType::Public)
    }
}

/// Format an address held in display order as `AA:BB:CC:DD:EE:FF`.
pub fn format_addr(addr: &[u8; 6]) -> String {
    addr.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// Six on-air (little-endian) address octets to display order.
fn addr_from_wire(b: &[u8]) -> [u8; 6] {
    [b[5], b[4], b[3], b[2], b[1], b[0]]
}

/// CONNECT_IND link-layer data (Vol 6 Part B §2.3.3.1): the parameters of
/// the connection that is about to start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectParams {
    /// Access address of the new connection.
    pub access_address: u32,
    /// CRC preset of the new connection.
    pub crc_init: u32,
    pub win_size: u8,
    pub win_offset: u16,
    /// Connection interval in 1.25 ms units.
    pub interval: u16,
    pub latency: u16,
    /// Supervision timeout in 10 ms units.
    pub timeout: u16,
    /// Data-channel map, bit `n` of the 37-bit value = channel `n` used.
    pub channel_map: u64,
    pub hop: u8,
    /// Sleep clock accuracy code (0–7).
    pub sca: u8,
}

/// One received advertising-channel packet. This is the interface between
/// the receiver (IQ demodulator or pcap reader) and everything above it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdvReport {
    /// Link-layer channel index 0–39 (37, 38, 39 are the primary
    /// advertising channels).
    pub channel: u8,
    pub phy: Phy,
    pub access_address: u32,
    pub pdu_type: PduType,
    /// Header ChSel bit (Channel Selection Algorithm #2 supported).
    pub ch_sel: bool,
    /// Header TxAdd bit: the transmitter's address is random.
    pub tx_add: bool,
    /// Header RxAdd bit: the addressed device's address is random.
    pub rx_add: bool,
    /// The advertiser's address (AdvA), display order. `None` for PDUs this
    /// layer does not parse (extended advertising, reserved types).
    pub adv_addr: Option<[u8; 6]>,
    pub adv_addr_type: Option<AddrType>,
    /// The other party: TargetA of ADV_DIRECT_IND, ScanA of SCAN_REQ or
    /// InitA of CONNECT_IND.
    pub target_addr: Option<[u8; 6]>,
    pub target_addr_type: Option<AddrType>,
    /// Advertising or scan-response data (a sequence of AD structures).
    pub adv_data: Vec<u8>,
    /// CONNECT_IND parameters.
    pub connect: Option<ConnectParams>,
    /// The PDU as received: two header bytes and the payload, without CRC.
    pub pdu: Vec<u8>,
    /// Received power in dBFS (IQ) or dBm (sniffer captures), where known.
    pub rssi_db: Option<f32>,
    pub crc_ok: bool,
}

impl AdvReport {
    /// Build a report from a de-whitened PDU (`pdu[0..2]` is the header;
    /// anything past the header's length field is ignored). Returns `None`
    /// when the buffer is shorter than its own length field says or a
    /// legacy PDU's payload cannot hold its addresses.
    ///
    /// ADV_EXT_IND and reserved types are returned with `adv_addr` unset and
    /// `adv_data` empty; `pdu` holds the bytes for a higher layer to parse.
    pub fn from_pdu(pdu: &[u8], channel: u8, phy: Phy, crc_ok: bool, rssi_db: Option<f32>) -> Option<Self> {
        if pdu.len() < 2 {
            return None;
        }
        let len = pdu[1] as usize;
        if pdu.len() < 2 + len {
            return None;
        }
        let pdu = &pdu[..2 + len];
        let payload = &pdu[2..];
        let pdu_type = PduType::from_bits(pdu[0]);
        let tx_add = pdu[0] & 0x40 != 0;
        let rx_add = pdu[0] & 0x80 != 0;
        let mut r = AdvReport {
            channel,
            phy,
            access_address: ADV_ACCESS_ADDRESS,
            pdu_type,
            ch_sel: pdu[0] & 0x20 != 0,
            tx_add,
            rx_add,
            adv_addr: None,
            adv_addr_type: None,
            target_addr: None,
            target_addr_type: None,
            adv_data: Vec::new(),
            connect: None,
            pdu: pdu.to_vec(),
            rssi_db,
            crc_ok,
        };
        let set_adv = |r: &mut AdvReport, wire: &[u8], random: bool| {
            let a = addr_from_wire(wire);
            r.adv_addr = Some(a);
            r.adv_addr_type = Some(AddrType::classify(random, &a));
        };
        let set_target = |r: &mut AdvReport, wire: &[u8], random: bool| {
            let a = addr_from_wire(wire);
            r.target_addr = Some(a);
            r.target_addr_type = Some(AddrType::classify(random, &a));
        };
        match pdu_type {
            PduType::AdvInd | PduType::AdvNonconnInd | PduType::AdvScanInd | PduType::ScanRsp => {
                if payload.len() < 6 {
                    return None;
                }
                set_adv(&mut r, &payload[..6], tx_add);
                r.adv_data = payload[6..].to_vec();
            }
            PduType::AdvDirectInd => {
                if payload.len() < 12 {
                    return None;
                }
                set_adv(&mut r, &payload[..6], tx_add);
                set_target(&mut r, &payload[6..12], rx_add);
            }
            PduType::ScanReq | PduType::ConnectInd | PduType::AuxConnectRsp => {
                // Sender first (ScanA / InitA), then the advertiser. For
                // AUX_CONNECT_RSP the advertiser is the sender.
                if payload.len() < 12 {
                    return None;
                }
                if pdu_type == PduType::AuxConnectRsp {
                    set_adv(&mut r, &payload[..6], tx_add);
                    set_target(&mut r, &payload[6..12], rx_add);
                } else {
                    set_target(&mut r, &payload[..6], tx_add);
                    set_adv(&mut r, &payload[6..12], rx_add);
                }
                if pdu_type == PduType::ConnectInd {
                    if payload.len() < 34 {
                        return None;
                    }
                    let d = &payload[12..34];
                    r.connect = Some(ConnectParams {
                        access_address: u32::from_le_bytes([d[0], d[1], d[2], d[3]]),
                        crc_init: u32::from_le_bytes([d[4], d[5], d[6], 0]),
                        win_size: d[7],
                        win_offset: u16::from_le_bytes([d[8], d[9]]),
                        interval: u16::from_le_bytes([d[10], d[11]]),
                        latency: u16::from_le_bytes([d[12], d[13]]),
                        timeout: u16::from_le_bytes([d[14], d[15]]),
                        channel_map: u64::from_le_bytes([d[16], d[17], d[18], d[19], d[20], 0, 0, 0])
                            & 0x1F_FFFF_FFFF,
                        hop: d[21] & 0x1F,
                        sca: d[21] >> 5,
                    });
                }
            }
            PduType::AdvExtInd | PduType::Reserved(_) => {}
        }
        Some(r)
    }

    /// The address of the device that transmitted this PDU: the scanner or
    /// initiator for SCAN_REQ / CONNECT_IND, the advertiser otherwise.
    pub fn sender(&self) -> Option<([u8; 6], AddrType)> {
        match self.pdu_type {
            PduType::ScanReq | PduType::ConnectInd => self.target_addr.zip(self.target_addr_type),
            _ => self.adv_addr.zip(self.adv_addr_type),
        }
    }

    /// Advertiser address as `AA:BB:CC:DD:EE:FF`.
    pub fn adv_addr_string(&self) -> Option<String> {
        self.adv_addr.as_ref().map(format_addr)
    }

    /// AD structures of the advertising data.
    pub fn ad(&self) -> impl Iterator<Item = AdStructure<'_>> {
        ad_structures(&self.adv_data)
    }

    /// Service data for a 16-bit UUID (AD type 0x16), without the UUID.
    pub fn service_data16(&self, uuid: u16) -> Option<&[u8]> {
        service_data16(&self.adv_data, uuid)
    }
}

/// Build the on-air PDU (header + payload) of a legacy advertising packet
/// that carries advertising data. For tests, modulators and corpus tools.
pub fn build_adv_pdu(pdu_type: PduType, tx_random: bool, adv_addr: &[u8; 6], adv_data: &[u8]) -> Vec<u8> {
    let mut pdu = Vec::with_capacity(8 + adv_data.len());
    pdu.push(pdu_type.bits() | if tx_random { 0x40 } else { 0 });
    pdu.push((6 + adv_data.len()) as u8);
    pdu.extend(adv_addr.iter().rev());
    pdu.extend_from_slice(adv_data);
    pdu
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adv_ind_roundtrip() {
        let addr = [0xC4, 0x11, 0x22, 0x33, 0x44, 0x55];
        let data = [0x02, 0x01, 0x06, 0x04, 0x09, b'x', b'n', b'g'];
        let pdu = build_adv_pdu(PduType::AdvInd, true, &addr, &data);
        let r = AdvReport::from_pdu(&pdu, 37, Phy::Le1M, true, Some(-40.0)).unwrap();
        assert_eq!(r.pdu_type, PduType::AdvInd);
        assert_eq!(r.adv_addr, Some(addr));
        assert_eq!(r.adv_addr_type, Some(AddrType::RandomStatic));
        assert_eq!(r.adv_addr_string().unwrap(), "C4:11:22:33:44:55");
        assert_eq!(r.adv_data, data);
        assert_eq!(r.sender().unwrap().0, addr);
        assert!(r.tx_add && !r.rx_add);
    }

    #[test]
    fn address_types() {
        assert_eq!(AddrType::classify(false, &[0xFF; 6]), AddrType::Public);
        assert_eq!(AddrType::classify(true, &[0xC0, 0, 0, 0, 0, 1]), AddrType::RandomStatic);
        assert_eq!(AddrType::classify(true, &[0x7F, 0, 0, 0, 0, 1]), AddrType::RandomResolvable);
        assert_eq!(AddrType::classify(true, &[0x3F, 0, 0, 0, 0, 1]), AddrType::RandomNonResolvable);
        assert_eq!(AddrType::classify(true, &[0x80, 0, 0, 0, 0, 1]), AddrType::RandomReserved);
    }

    #[test]
    fn scan_req_and_connect_ind_addresses() {
        // SCAN_REQ: ScanA then AdvA; TxAdd describes ScanA, RxAdd AdvA.
        let mut pdu = vec![0x03 | 0x40, 12];
        pdu.extend([1, 2, 3, 4, 5, 0x46]); // ScanA 46:05:04:03:02:01 (random)
        pdu.extend([6, 5, 4, 3, 2, 1]); // AdvA 01:02:03:04:05:06 (public)
        let r = AdvReport::from_pdu(&pdu, 38, Phy::Le1M, true, None).unwrap();
        assert_eq!(r.adv_addr, Some([1, 2, 3, 4, 5, 6]));
        assert_eq!(r.adv_addr_type, Some(AddrType::Public));
        assert_eq!(r.target_addr, Some([0x46, 5, 4, 3, 2, 1]));
        assert_eq!(r.target_addr_type, Some(AddrType::RandomResolvable));
        assert_eq!(r.sender().unwrap().0, [0x46, 5, 4, 3, 2, 1]);

        let mut c = vec![0x05, 34];
        c.extend([0u8; 12]);
        c.extend([0x78, 0x56, 0x34, 0x12]); // AA
        c.extend([0xAB, 0xCD, 0xEF]); // CRCInit
        c.push(2); // WinSize
        c.extend(7u16.to_le_bytes());
        c.extend(24u16.to_le_bytes());
        c.extend(0u16.to_le_bytes());
        c.extend(72u16.to_le_bytes());
        c.extend([0xFF, 0xFF, 0xFF, 0xFF, 0x1F]);
        c.push(9 | (5 << 5));
        let r = AdvReport::from_pdu(&c, 39, Phy::Le1M, true, None).unwrap();
        let p = r.connect.unwrap();
        assert_eq!(p.access_address, 0x1234_5678);
        assert_eq!(p.crc_init, 0xEF_CDAB);
        assert_eq!((p.win_size, p.win_offset, p.interval, p.timeout), (2, 7, 24, 72));
        assert_eq!(p.channel_map, 0x1F_FFFF_FFFF);
        assert_eq!((p.hop, p.sca), (9, 5));
    }

    #[test]
    fn short_and_extended_pdus() {
        assert!(AdvReport::from_pdu(&[0x00], 37, Phy::Le1M, true, None).is_none());
        // Length says 6 but only 3 payload bytes are present.
        assert!(AdvReport::from_pdu(&[0x00, 6, 1, 2, 3], 37, Phy::Le1M, true, None).is_none());
        // Payload too short for an address.
        assert!(AdvReport::from_pdu(&[0x00, 3, 1, 2, 3], 37, Phy::Le1M, true, None).is_none());
        // ADV_EXT_IND is kept raw.
        let ext = [0x07, 4, 0x03, 0x00, 0xAA, 0xBB, 0xFF];
        let r = AdvReport::from_pdu(&ext, 37, Phy::Le1M, true, None).unwrap();
        assert_eq!(r.pdu_type, PduType::AdvExtInd);
        assert!(r.adv_addr.is_none() && r.adv_data.is_empty());
        assert_eq!(r.pdu, &ext[..6]);
    }
}
