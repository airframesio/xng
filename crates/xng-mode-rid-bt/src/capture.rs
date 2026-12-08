//! Capture files as a Remote ID input: pcap, pcapng and btsnoop, read as a
//! stream so a live sniffer can be piped in.
//!
//! Supported link types:
//!
//! | Link type | Written by |
//! |---|---|
//! | 251 `BLUETOOTH_LE_LL` | Ubertooth, btlejack |
//! | 256 `BLUETOOTH_LE_LL_WITH_PHDR` | Sniffle, ice9-bluetooth-sniffer, Ubertooth |
//! | 272 `NORDIC_BLE` | nRF Sniffer for Bluetooth LE |
//! | 187 `BLUETOOTH_HCI_H4`, 201 `BLUETOOTH_HCI_H4_WITH_PHDR` | Wireshark, hcidump, Android |
//! | btsnoop 1001 / 1002 / 2001 | hcidump, Android HCI snoop log, `btmon -w` |

use crate::adv::{rf_channel_to_index, Advertisement, Origin, Phy};
use crate::hci::HciDecoder;
use crate::ll::{adv_crc_ok, parse_adv_pdu, ADV_ACCESS_ADDRESS};
use std::io::{self, Read};

pub const LINKTYPE_BLUETOOTH_HCI_H4: u32 = 187;
pub const LINKTYPE_BLUETOOTH_HCI_H4_WITH_PHDR: u32 = 201;
pub const LINKTYPE_BLUETOOTH_LE_LL: u32 = 251;
pub const LINKTYPE_BLUETOOTH_LE_LL_WITH_PHDR: u32 = 256;
pub const LINKTYPE_NORDIC_BLE: u32 = 272;

/// btsnoop datalink codes mapped out of the pcap link-type space.
const BTSNOOP_HCI_UNENCAP: u32 = 0x1_0000 + 1001;
const BTSNOOP_HCI_UART: u32 = 0x1_0000 + 1002;
const BTSNOOP_MONITOR: u32 = 0x1_0000 + 2001;

/// Largest record this reader will buffer. Real Bluetooth records are well
/// under 1 kB; anything bigger is a corrupt length.
const MAX_RECORD: usize = 1 << 20;

/// Counters a reader keeps while it walks a capture.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureStats {
    /// Records read from the file.
    pub records: u64,
    /// Advertising PDUs / reports recognised (any content).
    pub advertisements: u64,
    /// Link-layer PDUs whose CRC was bad.
    pub crc_bad: u64,
    /// Records in a link type this reader does not understand.
    pub unsupported: u64,
}

/// Turns the records of one link type into [`Advertisement`]s.
#[derive(Debug, Default)]
pub struct LinkDecoder {
    hci: HciDecoder,
    pub stats: CaptureStats,
}

impl LinkDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decode one capture record of `linktype`.
    pub fn push(&mut self, linktype: u32, time: Option<f64>, rec: &[u8]) -> Vec<Advertisement> {
        self.stats.records += 1;
        let out = match linktype {
            LINKTYPE_BLUETOOTH_LE_LL => self.le_ll(time, rec, LlMeta::default()).into_iter().collect(),
            LINKTYPE_BLUETOOTH_LE_LL_WITH_PHDR => self.le_ll_phdr(time, rec).into_iter().collect(),
            LINKTYPE_NORDIC_BLE => self.nordic(time, rec).into_iter().collect(),
            LINKTYPE_BLUETOOTH_HCI_H4 | BTSNOOP_HCI_UART => self.hci.push_h4(time, rec),
            // Four bytes of direction, then H4.
            LINKTYPE_BLUETOOTH_HCI_H4_WITH_PHDR => match rec.get(4..) {
                Some(h4) => self.hci.push_h4(time, h4),
                None => Vec::new(),
            },
            _ => {
                self.stats.unsupported += 1;
                Vec::new()
            }
        };
        self.stats.advertisements += out.len() as u64;
        out
    }

    /// btsnoop records carry per-record flags that say what the payload is.
    fn push_btsnoop(&mut self, datalink: u32, flags: u32, time: Option<f64>, rec: &[u8]) -> Vec<Advertisement> {
        match datalink {
            // Unencapsulated HCI: bit 1 = command/event, bit 0 = received.
            BTSNOOP_HCI_UNENCAP => {
                self.stats.records += 1;
                let out = if flags & 0x3 == 0x3 { self.hci.push_event(time, rec) } else { Vec::new() };
                self.stats.advertisements += out.len() as u64;
                out
            }
            // btmon: the low 16 bits are the monitor opcode; 3 = HCI event.
            BTSNOOP_MONITOR => {
                self.stats.records += 1;
                let out = if flags & 0xFFFF == 3 { self.hci.push_event(time, rec) } else { Vec::new() };
                self.stats.advertisements += out.len() as u64;
                out
            }
            other => self.push(other, time, rec),
        }
    }

    /// Access address, [coding indicator], PDU, CRC.
    fn le_ll(&mut self, time: Option<f64>, rec: &[u8], meta: LlMeta) -> Option<Advertisement> {
        let aa = u32::from_le_bytes(rec.get(..4)?.try_into().ok()?);
        if aa != ADV_ACCESS_ADDRESS {
            return None; // a data-channel packet of some connection
        }
        let mut body = &rec[4..];
        let mut phy = meta.phy;
        if phy.is_coded() {
            // One byte of coding indicator sits between the access address
            // and the PDU: 0 = S=8, 1 = S=2.
            let (&ci, rest) = body.split_first()?;
            phy = if ci & 0x3 == 1 { Phy::CodedS2 } else { Phy::CodedS8 };
            body = rest;
        }
        if body.len() < 2 {
            return None;
        }
        let len = body[1] as usize;
        // Old nRF Sniffer firmware leaves a padding byte after the header.
        let padded;
        if meta.maybe_padded && body.len() == 2 + 1 + len + 3 {
            padded = [&body[..2], &body[3..]].concat();
            body = &padded;
        }
        let pdu = body.get(..2 + len)?;
        let crc = body.get(2 + len..2 + len + 3);
        let crc_ok = match (meta.crc_ok, crc) {
            (Some(ok), _) => ok,
            (None, Some(c)) => adv_crc_ok(pdu, c),
            // No CRC in the record and none reported: nothing says it is bad.
            (None, None) => true,
        };
        if !crc_ok {
            self.stats.crc_bad += 1;
        }
        let p = parse_adv_pdu(pdu)?;
        Some(Advertisement {
            time,
            sender: p.adv_a,
            sender_random: p.tx_add,
            legacy: p.legacy,
            phy: if phy == Phy::Unknown && p.legacy { Phy::Le1M } else { phy },
            channel: meta.channel,
            rssi_dbm: meta.rssi_dbm,
            crc_ok,
            adi: p.adi,
            origin: Origin::LinkLayer,
            adv_data: p.adv_data,
        })
    }

    /// `LINKTYPE_BLUETOOTH_LE_LL_WITH_PHDR`: a 10-byte pseudo-header (RF
    /// channel, signal power, noise power, access address offenses,
    /// reference access address, flags), then the link-layer packet.
    fn le_ll_phdr(&mut self, time: Option<f64>, rec: &[u8]) -> Option<Advertisement> {
        let h = rec.get(..10)?;
        let flags = u16::from_le_bytes([h[8], h[9]]);
        if flags & 0x0001 == 0 {
            return None; // still whitened: not something a sniffer hands out
        }
        let meta = LlMeta {
            channel: rf_channel_to_index(h[0]),
            rssi_dbm: (flags & 0x0002 != 0).then_some(h[1] as i8 as f32),
            crc_ok: (flags & 0x0400 != 0).then_some(flags & 0x0800 != 0),
            phy: match flags >> 14 {
                0 => Phy::Le1M,
                1 => Phy::Le2M,
                2 => Phy::Coded,
                _ => Phy::Unknown,
            },
            maybe_padded: false,
        };
        self.le_ll(time, &rec[10..], meta)
    }

    /// `LINKTYPE_NORDIC_BLE`: board id, the sniffer's UART header (6 bytes),
    /// its packet header (10 bytes), then the link-layer packet.
    fn nordic(&mut self, time: Option<f64>, rec: &[u8]) -> Option<Advertisement> {
        let protover = *rec.get(3)?;
        let packet_id = *rec.get(6)?;
        // Protocol 3 splits advertising (2) and data (6) packets; earlier
        // versions use 6 for both.
        if !matches!((protover, packet_id), (3, 0x02) | (1..=3, 0x06)) {
            return None;
        }
        let h = rec.get(7..17)?;
        if h[0] != 10 {
            return None;
        }
        let flags = h[1];
        let meta = LlMeta {
            channel: (h[2] < 40).then_some(h[2]),
            // The sniffer reports RSSI as a positive magnitude.
            rssi_dbm: Some(-(h[3] as f32)),
            crc_ok: Some(flags & 0x01 != 0),
            phy: match (flags >> 4) & 0x7 {
                0 => Phy::Le1M,
                1 => Phy::Le2M,
                2 => Phy::Coded,
                _ => Phy::Unknown,
            },
            maybe_padded: protover < 3,
        };
        self.le_ll(time, &rec[17..], meta)
    }
}

#[derive(Debug, Clone, Copy)]
struct LlMeta {
    channel: Option<u8>,
    rssi_dbm: Option<f32>,
    crc_ok: Option<bool>,
    phy: Phy,
    maybe_padded: bool,
}

impl Default for LlMeta {
    fn default() -> Self {
        Self { channel: None, rssi_dbm: None, crc_ok: None, phy: Phy::Unknown, maybe_padded: false }
    }
}

enum Format {
    Pcap { big_endian: bool, nanos: bool, linktype: u32 },
    PcapNg { big_endian: bool, ifaces: Vec<(u32, f64)> },
    Btsnoop { datalink: u32 },
}

/// A streaming capture reader. Reads from any [`Read`], including a pipe from
/// a running sniffer.
pub struct CaptureReader<R: Read> {
    r: R,
    format: Format,
    pub decoder: LinkDecoder,
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// Read exactly `buf.len()` bytes; `Ok(false)` on a clean end of input before
/// the first byte.
fn read_or_eof<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) if n == 0 => return Ok(false),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn u16_at(b: &[u8], o: usize, be: bool) -> u16 {
    let a = [b[o], b[o + 1]];
    if be { u16::from_be_bytes(a) } else { u16::from_le_bytes(a) }
}

fn u32_at(b: &[u8], o: usize, be: bool) -> u32 {
    let a = [b[o], b[o + 1], b[o + 2], b[o + 3]];
    if be { u32::from_be_bytes(a) } else { u32::from_le_bytes(a) }
}

/// Microseconds between year 0 (the btsnoop epoch) and the Unix epoch.
const BTSNOOP_EPOCH_US: i64 = 0x00DC_DDB3_0F2F_8000;

impl<R: Read> CaptureReader<R> {
    /// Sniff the format from the first bytes and prepare to read records.
    pub fn new(mut r: R) -> io::Result<Self> {
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic)?;
        let format = match magic {
            [0xD4, 0xC3, 0xB2, 0xA1] | [0x4D, 0x3C, 0xB2, 0xA1] | [0xA1, 0xB2, 0xC3, 0xD4] | [0xA1, 0xB2, 0x3C, 0x4D] => {
                let big_endian = magic[0] == 0xA1;
                let nanos = magic.contains(&0x3C);
                let mut h = [0u8; 20];
                r.read_exact(&mut h)?;
                // The link type shares its word with FCS flags in the top bits.
                let linktype = u32_at(&h, 16, big_endian) & 0x0FFF_FFFF;
                Format::Pcap { big_endian, nanos, linktype }
            }
            [0x0A, 0x0D, 0x0D, 0x0A] => {
                let mut h = [0u8; 8];
                r.read_exact(&mut h)?;
                let big_endian = match h[4..8] {
                    [0x1A, 0x2B, 0x3C, 0x4D] => true,
                    [0x4D, 0x3C, 0x2B, 0x1A] => false,
                    _ => return Err(invalid("pcapng: bad byte-order magic")),
                };
                let total = u32_at(&h, 0, big_endian) as usize;
                if !(28..=MAX_RECORD).contains(&total) {
                    return Err(invalid("pcapng: bad section header length"));
                }
                let mut rest = vec![0u8; total - 12];
                r.read_exact(&mut rest)?;
                Format::PcapNg { big_endian, ifaces: Vec::new() }
            }
            [b'b', b't', b's', b'n'] => {
                let mut h = [0u8; 12];
                r.read_exact(&mut h)?;
                if &h[..4] != b"oop\0" {
                    return Err(invalid("btsnoop: bad magic"));
                }
                Format::Btsnoop { datalink: 0x1_0000 + u32_at(&h, 8, true) }
            }
            _ => return Err(invalid("not a pcap, pcapng or btsnoop capture")),
        };
        Ok(Self { r, format, decoder: LinkDecoder::new() })
    }

    pub fn stats(&self) -> CaptureStats {
        self.decoder.stats
    }

    /// Read records until one yields advertisements. `Ok(None)` at the end of
    /// the input. A capture cut off mid-record (a sniffer that was killed)
    /// ends the stream cleanly.
    pub fn next_batch(&mut self) -> io::Result<Option<Vec<Advertisement>>> {
        loop {
            let batch = match self.read_record() {
                Ok(Some(b)) => b,
                Ok(None) => return Ok(None),
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(e) => return Err(e),
            };
            if !batch.is_empty() {
                return Ok(Some(batch));
            }
        }
    }

    fn read_record(&mut self) -> io::Result<Option<Vec<Advertisement>>> {
        match &mut self.format {
            Format::Pcap { big_endian, nanos, linktype } => {
                let (be, nanos, linktype) = (*big_endian, *nanos, *linktype);
                let mut h = [0u8; 16];
                if !read_or_eof(&mut self.r, &mut h)? {
                    return Ok(None);
                }
                let frac = u32_at(&h, 4, be) as f64 / if nanos { 1e9 } else { 1e6 };
                let time = u32_at(&h, 0, be) as f64 + frac;
                let incl = u32_at(&h, 8, be) as usize;
                if incl > MAX_RECORD {
                    return Err(invalid("pcap: record too large"));
                }
                let mut rec = vec![0u8; incl];
                self.r.read_exact(&mut rec)?;
                Ok(Some(self.decoder.push(linktype, Some(time), &rec)))
            }
            Format::PcapNg { big_endian, ifaces } => {
                let mut h = [0u8; 8];
                if !read_or_eof(&mut self.r, &mut h)? {
                    return Ok(None);
                }
                // A new section may change byte order: its type is a
                // palindrome, its length is not, so read the magic first.
                if h[..4] == [0x0A, 0x0D, 0x0D, 0x0A] {
                    let mut m = [0u8; 4];
                    self.r.read_exact(&mut m)?;
                    *big_endian = m == [0x1A, 0x2B, 0x3C, 0x4D];
                    let total = u32_at(&h, 4, *big_endian) as usize;
                    if !(28..=MAX_RECORD).contains(&total) {
                        return Err(invalid("pcapng: bad section header length"));
                    }
                    let mut rest = vec![0u8; total - 12];
                    self.r.read_exact(&mut rest)?;
                    ifaces.clear();
                    return Ok(Some(Vec::new()));
                }
                let be = *big_endian;
                let btype = u32_at(&h, 0, be);
                let total = u32_at(&h, 4, be) as usize;
                if !(12..=MAX_RECORD).contains(&total) || total & 3 != 0 {
                    return Err(invalid("pcapng: bad block length"));
                }
                let mut body = vec![0u8; total - 8];
                self.r.read_exact(&mut body)?;
                body.truncate(total - 12); // drop the trailing length
                match btype {
                    // Interface Description Block.
                    1 if body.len() >= 8 => {
                        let linktype = u16_at(&body, 0, be) as u32;
                        // if_tsresol (option 9): default microseconds.
                        let mut res = 1e-6;
                        let mut o = 8;
                        while o + 4 <= body.len() {
                            let (code, len) = (u16_at(&body, o, be), u16_at(&body, o + 2, be) as usize);
                            if code == 0 {
                                break;
                            }
                            if code == 9 && len == 1 && o + 4 < body.len() {
                                let v = body[o + 4];
                                res = if v & 0x80 != 0 {
                                    2f64.powi(-((v & 0x7F) as i32))
                                } else {
                                    10f64.powi(-(v as i32))
                                };
                            }
                            o += 4 + len.div_ceil(4) * 4;
                        }
                        ifaces.push((linktype, res));
                        Ok(Some(Vec::new()))
                    }
                    // Enhanced Packet Block.
                    6 if body.len() >= 20 => {
                        let iface = u32_at(&body, 0, be) as usize;
                        let ts = ((u32_at(&body, 4, be) as u64) << 32) | u32_at(&body, 8, be) as u64;
                        let cap = u32_at(&body, 12, be) as usize;
                        let Some(&(linktype, res)) = ifaces.get(iface) else {
                            return Ok(Some(Vec::new()));
                        };
                        let Some(rec) = body.get(20..20 + cap) else {
                            return Err(invalid("pcapng: packet longer than its block"));
                        };
                        Ok(Some(self.decoder.push(linktype, Some(ts as f64 * res), rec)))
                    }
                    // Simple Packet Block: first interface, no timestamp.
                    3 if body.len() >= 4 => {
                        let Some(&(linktype, _)) = ifaces.first() else {
                            return Ok(Some(Vec::new()));
                        };
                        let orig = u32_at(&body, 0, be) as usize;
                        let rec = &body[4..body.len().min(4 + orig)];
                        Ok(Some(self.decoder.push(linktype, None, rec)))
                    }
                    _ => Ok(Some(Vec::new())),
                }
            }
            Format::Btsnoop { datalink } => {
                let datalink = *datalink;
                let mut h = [0u8; 24];
                if !read_or_eof(&mut self.r, &mut h)? {
                    return Ok(None);
                }
                let incl = u32_at(&h, 4, true) as usize;
                let flags = u32_at(&h, 8, true);
                if incl > MAX_RECORD {
                    return Err(invalid("btsnoop: record too large"));
                }
                let us = i64::from_be_bytes(h[16..24].try_into().unwrap());
                let time = (us - BTSNOOP_EPOCH_US) as f64 / 1e6;
                let mut rec = vec![0u8; incl];
                self.r.read_exact(&mut rec)?;
                Ok(Some(self.decoder.push_btsnoop(datalink, flags, Some(time), &rec)))
            }
        }
    }
}

impl<R: Read> Iterator for CaptureReader<R> {
    type Item = io::Result<Vec<Advertisement>>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_batch().transpose()
    }
}
