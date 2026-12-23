//! pcap and pcapng reading, enough for 802.11 captures.
//!
//! Classic pcap in either byte order with microsecond or nanosecond
//! timestamps, and pcapng Section Header / Interface Description /
//! Enhanced Packet / Simple Packet blocks (per-interface link type and
//! timestamp resolution). Works on any `Read`, so a live
//! `tcpdump -w -` pipe decodes as it arrives.

use crate::{channels, fcs_matches, radiotap, WifiFrame};
use chrono::{DateTime, TimeZone, Utc};
use std::io::{self, Read};

/// LINKTYPE_IEEE802_11: bare 802.11 frames.
pub const LINKTYPE_IEEE802_11: u32 = 105;
/// LINKTYPE_IEEE802_11_RADIOTAP: radiotap header then the 802.11 frame.
pub const LINKTYPE_RADIOTAP: u32 = 127;

/// Largest packet accepted; anything bigger means a corrupt length field.
const MAX_PACKET: usize = 256 * 1024;

/// One packet as stored in the capture file.
#[derive(Debug, Clone, PartialEq)]
pub struct RawPacket {
    pub linktype: u32,
    pub timestamp: DateTime<Utc>,
    pub data: Vec<u8>,
}

enum Format {
    Pcap { big_endian: bool, nanos: bool, linktype: u32 },
    Pcapng { big_endian: bool, ifaces: Vec<Iface> },
}

#[derive(Clone, Copy)]
struct Iface {
    linktype: u32,
    /// Timestamp units per second.
    ts_per_sec: u64,
}

/// Streaming capture-file reader.
pub struct PcapReader<R: Read> {
    r: R,
    fmt: Format,
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// The input ended inside a record.
fn cut(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, msg.to_string())
}

fn u32_at(b: &[u8], o: usize, be: bool) -> u32 {
    let a: [u8; 4] = b[o..o + 4].try_into().unwrap();
    if be { u32::from_be_bytes(a) } else { u32::from_le_bytes(a) }
}

fn u16_at(b: &[u8], o: usize, be: bool) -> u16 {
    let a: [u8; 2] = b[o..o + 2].try_into().unwrap();
    if be { u16::from_be_bytes(a) } else { u16::from_le_bytes(a) }
}

/// Read exactly `buf.len()` bytes; `Ok(false)` on a clean end of input
/// before the first byte, an error on a partial read.
fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) if got == 0 => return Ok(false),
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated capture")),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn ts(secs: i64, nanos: u64) -> DateTime<Utc> {
    Utc.timestamp_opt(secs, nanos.min(999_999_999) as u32).single().unwrap_or_else(Utc::now)
}

impl PcapReader<io::BufReader<std::fs::File>> {
    /// Open a capture file.
    pub fn open(path: impl AsRef<std::path::Path>) -> io::Result<Self> {
        Self::new(io::BufReader::new(std::fs::File::open(path)?))
    }
}

impl<R: Read> PcapReader<R> {
    /// Read the file header and detect the format.
    pub fn new(mut r: R) -> io::Result<Self> {
        let mut magic = [0u8; 4];
        if !read_full(&mut r, &mut magic)? {
            return Err(cut("empty capture"));
        }
        let fmt = match magic {
            [0xd4, 0xc3, 0xb2, 0xa1] => Self::pcap_header(&mut r, false, false)?,
            [0xa1, 0xb2, 0xc3, 0xd4] => Self::pcap_header(&mut r, true, false)?,
            [0x4d, 0x3c, 0xb2, 0xa1] => Self::pcap_header(&mut r, false, true)?,
            [0xa1, 0xb2, 0x3c, 0x4d] => Self::pcap_header(&mut r, true, true)?,
            [0x0a, 0x0d, 0x0d, 0x0a] => {
                let mut len_word = [0u8; 4];
                if !read_full(&mut r, &mut len_word)? {
                    return Err(cut("truncated pcapng section header"));
                }
                let big_endian = Self::section_header(&mut r, len_word)?;
                Format::Pcapng { big_endian, ifaces: Vec::new() }
            }
            _ => return Err(bad("not a pcap or pcapng capture")),
        };
        Ok(Self { r, fmt })
    }

    fn pcap_header(r: &mut R, big_endian: bool, nanos: bool) -> io::Result<Format> {
        let mut h = [0u8; 20];
        if !read_full(r, &mut h)? {
            return Err(cut("truncated pcap header"));
        }
        // The upper bits of the network field can carry FCS-length hints.
        let linktype = u32_at(&h, 16, big_endian) & 0x0fff_ffff;
        Ok(Format::Pcap { big_endian, nanos, linktype })
    }

    /// Consume the rest of a Section Header Block given its (not yet byte
    /// ordered) total-length word; returns the section's byte order.
    fn section_header(r: &mut R, len_word: [u8; 4]) -> io::Result<bool> {
        let mut bom = [0u8; 4];
        if !read_full(r, &mut bom)? {
            return Err(cut("truncated pcapng section header"));
        }
        let big_endian = match bom {
            [0x1a, 0x2b, 0x3c, 0x4d] => true,
            [0x4d, 0x3c, 0x2b, 0x1a] => false,
            _ => return Err(bad("bad pcapng byte-order magic")),
        };
        let total = u32_at(&len_word, 0, big_endian) as usize;
        if !(28..=MAX_PACKET).contains(&total) {
            return Err(bad("bad pcapng section header length"));
        }
        let mut rest = vec![0u8; total - 12];
        if !read_full(r, &mut rest)? {
            return Err(cut("truncated pcapng section header"));
        }
        Ok(big_endian)
    }

    /// Next packet of any link type, or `None` at end of input.
    pub fn next_packet(&mut self) -> io::Result<Option<RawPacket>> {
        loop {
            match &mut self.fmt {
                Format::Pcap { big_endian, nanos, linktype } => {
                    let (be, nanos, linktype) = (*big_endian, *nanos, *linktype);
                    let mut h = [0u8; 16];
                    if !read_full(&mut self.r, &mut h)? {
                        return Ok(None);
                    }
                    let caplen = u32_at(&h, 8, be) as usize;
                    if caplen > MAX_PACKET {
                        return Err(bad("pcap packet length out of range"));
                    }
                    let mut data = vec![0u8; caplen];
                    if caplen > 0 && !read_full(&mut self.r, &mut data)? {
                        return Err(cut("truncated pcap packet"));
                    }
                    let frac = u32_at(&h, 4, be) as u64;
                    let timestamp =
                        ts(u32_at(&h, 0, be) as i64, if nanos { frac } else { frac * 1000 });
                    return Ok(Some(RawPacket { linktype, timestamp, data }));
                }
                Format::Pcapng { big_endian, ifaces } => {
                    let mut h = [0u8; 8];
                    if !read_full(&mut self.r, &mut h)? {
                        return Ok(None);
                    }
                    if h[..4] == [0x0a, 0x0d, 0x0d, 0x0a] {
                        // A new section: its own byte order and interfaces.
                        let be = Self::section_header(&mut self.r, h[4..8].try_into().unwrap())?;
                        *big_endian = be;
                        ifaces.clear();
                        continue;
                    }
                    let be = *big_endian;
                    let block_type = u32_at(&h, 0, be);
                    let total = u32_at(&h, 4, be) as usize;
                    if !(12..=MAX_PACKET).contains(&total) || total % 4 != 0 {
                        return Err(bad("bad pcapng block length"));
                    }
                    let mut body = vec![0u8; total - 8];
                    if !read_full(&mut self.r, &mut body)? {
                        return Err(cut("truncated pcapng block"));
                    }
                    body.truncate(total - 12); // drop trailing length
                    match block_type {
                        1 => {
                            if body.len() < 8 {
                                return Err(bad("short pcapng interface block"));
                            }
                            let linktype = u16_at(&body, 0, be) as u32;
                            let mut ts_per_sec = 1_000_000u64;
                            let mut o = 8;
                            while o + 4 <= body.len() {
                                let code = u16_at(&body, o, be);
                                let len = u16_at(&body, o + 2, be) as usize;
                                if code == 0 {
                                    break;
                                }
                                // if_tsresol
                                if code == 9 && len == 1 && o + 4 < body.len() {
                                    let v = body[o + 4];
                                    ts_per_sec = if v & 0x80 != 0 {
                                        1u64.checked_shl((v & 0x7f) as u32).unwrap_or(1_000_000)
                                    } else {
                                        10u64.checked_pow(v as u32).unwrap_or(1_000_000)
                                    };
                                }
                                o += 4 + len.div_ceil(4) * 4;
                            }
                            ifaces.push(Iface { linktype, ts_per_sec: ts_per_sec.max(1) });
                        }
                        6 => {
                            if body.len() < 20 {
                                return Err(bad("short pcapng packet block"));
                            }
                            let id = u32_at(&body, 0, be) as usize;
                            let Some(iface) = ifaces.get(id).copied() else {
                                return Err(bad("pcapng packet for undeclared interface"));
                            };
                            let t = ((u32_at(&body, 4, be) as u64) << 32)
                                | u32_at(&body, 8, be) as u64;
                            let caplen = u32_at(&body, 12, be) as usize;
                            let Some(data) = body.get(20..20 + caplen) else {
                                return Err(bad("pcapng packet length past block"));
                            };
                            let secs = (t / iface.ts_per_sec) as i64;
                            let nanos = ((t % iface.ts_per_sec) as u128 * 1_000_000_000
                                / iface.ts_per_sec as u128)
                                as u64;
                            return Ok(Some(RawPacket {
                                linktype: iface.linktype,
                                timestamp: ts(secs, nanos),
                                data: data.to_vec(),
                            }));
                        }
                        3 => {
                            // Simple Packet Block: interface 0, no timestamp.
                            let Some(iface) = ifaces.first().copied() else {
                                return Err(bad("pcapng packet for undeclared interface"));
                            };
                            if body.len() < 4 {
                                return Err(bad("short pcapng simple packet block"));
                            }
                            let n = (u32_at(&body, 0, be) as usize).min(body.len() - 4);
                            return Ok(Some(RawPacket {
                                linktype: iface.linktype,
                                timestamp: Utc::now(),
                                data: body[4..4 + n].to_vec(),
                            }));
                        }
                        _ => {} // name resolution, statistics, custom blocks
                    }
                }
            }
        }
    }

    /// Next 802.11 frame, skipping packets of other link types and packets
    /// whose capture header is malformed. `None` at end of input.
    pub fn next_frame(&mut self) -> io::Result<Option<WifiFrame>> {
        while let Some(p) = self.next_packet()? {
            if let Some(f) = frame_from_packet(p.linktype, p.timestamp, &p.data) {
                return Ok(Some(f));
            }
        }
        Ok(None)
    }

    /// Iterate 802.11 frames until end of input or the first read error.
    pub fn frames(self) -> Frames<R> {
        Frames { reader: self, done: false }
    }
}

/// Iterator returned by [`PcapReader::frames`].
pub struct Frames<R: Read> {
    reader: PcapReader<R>,
    done: bool,
}

impl<R: Read> Iterator for Frames<R> {
    type Item = io::Result<WifiFrame>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.reader.next_frame() {
            Ok(Some(f)) => Some(Ok(f)),
            Ok(None) => None,
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

/// Turn one captured packet into a [`WifiFrame`]: strip the radiotap header
/// (link type 127), lift its metadata, and verify and remove the FCS when
/// one is present. `None` for other link types and malformed headers.
pub fn frame_from_packet(
    linktype: u32,
    timestamp: DateTime<Utc>,
    pkt: &[u8],
) -> Option<WifiFrame> {
    let (rt, mut mpdu) = match linktype {
        LINKTYPE_RADIOTAP => {
            let rt = radiotap::parse(pkt)?;
            (Some(rt), &pkt[rt.header_len..])
        }
        LINKTYPE_IEEE802_11 => (None, pkt),
        _ => return None,
    };
    if mpdu.len() < 10 {
        return None;
    }
    let declared = rt.is_some_and(|r| r.fcs_included());
    let mut fcs_ok = None;
    // Some drivers append the FCS without setting the radiotap flag, and
    // bare 802.11 captures have no flag at all; a matching CRC-32 in the
    // last four bytes is proof enough (one in 2^32 by chance).
    if mpdu.len() >= 14 && (declared || fcs_matches(mpdu)) {
        fcs_ok = Some(fcs_matches(mpdu));
        mpdu = &mpdu[..mpdu.len() - 4];
    }
    if rt.is_some_and(|r| r.bad_fcs()) {
        fcs_ok = Some(false);
    }
    let mhz = rt.and_then(|r| r.channel_mhz).filter(|m| *m != 0);
    Some(WifiFrame {
        timestamp,
        frequency_hz: mhz.map(|m| m as u64 * 1_000_000),
        channel: mhz.and_then(|m| channels::mhz_to_channel(m as u32)),
        rssi_dbm: rt.and_then(|r| r.signal_dbm),
        noise_dbm: rt.and_then(|r| r.noise_dbm),
        rate_kbps: rt.and_then(|r| r.rate_500k).map(|r| r as u32 * 500),
        fcs_ok,
        data: mpdu.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fcs;

    fn mpdu() -> Vec<u8> {
        let mut f = vec![0x80, 0, 0, 0];
        f.extend_from_slice(&[0xff; 6]);
        f.extend_from_slice(&[2; 12]);
        f.extend_from_slice(&[0; 14]);
        f
    }

    fn pcap(be: bool, nanos: bool, linktype: u32, pkts: &[&[u8]]) -> Vec<u8> {
        let w32 = |v: u32| if be { v.to_be_bytes() } else { v.to_le_bytes() };
        let w16 = |v: u16| if be { v.to_be_bytes() } else { v.to_le_bytes() };
        let mut out = Vec::new();
        out.extend_from_slice(&w32(if nanos { 0xa1b23c4d } else { 0xa1b2c3d4 }));
        out.extend_from_slice(&w16(2));
        out.extend_from_slice(&w16(4));
        out.extend_from_slice(&[0; 8]);
        out.extend_from_slice(&w32(65535));
        out.extend_from_slice(&w32(linktype));
        for p in pkts {
            out.extend_from_slice(&w32(1_700_000_000));
            out.extend_from_slice(&w32(500));
            out.extend_from_slice(&w32(p.len() as u32));
            out.extend_from_slice(&w32(p.len() as u32));
            out.extend_from_slice(p);
        }
        out
    }

    #[test]
    fn classic_pcap_all_variants() {
        let m = mpdu();
        for be in [false, true] {
            for nanos in [false, true] {
                let file = pcap(be, nanos, LINKTYPE_IEEE802_11, &[&m, &m]);
                let frames: Vec<_> =
                    PcapReader::new(&file[..]).unwrap().frames().map(Result::unwrap).collect();
                assert_eq!(frames.len(), 2);
                assert_eq!(frames[0].data, m);
                assert_eq!(frames[0].fcs_ok, None);
                assert_eq!(frames[0].timestamp.timestamp(), 1_700_000_000);
                let ns = frames[0].timestamp.timestamp_subsec_nanos();
                assert_eq!(ns, if nanos { 500 } else { 500_000 });
            }
        }
    }

    #[test]
    fn fcs_detected_verified_and_stripped() {
        let m = mpdu();
        let mut with = m.clone();
        with.extend_from_slice(&fcs(&m).to_le_bytes());
        // Undeclared but valid FCS on a bare capture is recognised.
        let f = frame_from_packet(LINKTYPE_IEEE802_11, Utc::now(), &with).unwrap();
        assert_eq!((f.fcs_ok, f.data.len()), (Some(true), m.len()));
        // Radiotap says FCS included; a corrupted frame is flagged.
        let mut rt = vec![0, 0, 9, 0, 2, 0, 0, 0, radiotap::FLAG_FCS_INCLUDED];
        let mut broken = with.clone();
        broken[30] ^= 0x10;
        rt.extend_from_slice(&broken);
        let f = frame_from_packet(LINKTYPE_RADIOTAP, Utc::now(), &rt).unwrap();
        assert_eq!((f.fcs_ok, f.data.len()), (Some(false), m.len()));
    }

    fn block(t: u32, body: &[u8]) -> Vec<u8> {
        let total = (body.len() + 12) as u32;
        let mut b = t.to_le_bytes().to_vec();
        b.extend_from_slice(&total.to_le_bytes());
        b.extend_from_slice(body);
        b.extend_from_slice(&total.to_le_bytes());
        b
    }

    #[test]
    fn pcapng_enhanced_packets_and_tsresol() {
        let m = mpdu();
        let mut shb = 0x1a2b3c4du32.to_le_bytes().to_vec();
        shb.extend_from_slice(&[1, 0, 0, 0]);
        shb.extend_from_slice(&[0xff; 8]);
        let mut file = block(0x0a0d0d0a, &shb);
        // Interface: radiotap, nanosecond resolution (if_tsresol = 9).
        let mut idb = (LINKTYPE_RADIOTAP as u16).to_le_bytes().to_vec();
        idb.extend_from_slice(&[0, 0, 0, 0, 4, 0]);
        idb.extend_from_slice(&[9, 0, 1, 0, 9, 0, 0, 0, 0, 0, 0, 0]);
        file.extend(block(1, &idb));
        file.extend(block(5, &[0; 12])); // statistics block, ignored
        let mut pkt = vec![0, 0, 12, 0, 8, 0, 0, 0, 0x85, 0x09, 0xa0, 0x00];
        pkt.extend_from_slice(&m);
        let t: u64 = 1_700_000_000 * 1_000_000_000 + 42;
        let mut epb = 0u32.to_le_bytes().to_vec();
        epb.extend_from_slice(&((t >> 32) as u32).to_le_bytes());
        epb.extend_from_slice(&(t as u32).to_le_bytes());
        epb.extend_from_slice(&(pkt.len() as u32).to_le_bytes());
        epb.extend_from_slice(&(pkt.len() as u32).to_le_bytes());
        epb.extend_from_slice(&pkt);
        while epb.len() % 4 != 0 {
            epb.push(0);
        }
        file.extend(block(6, &epb));
        // A second section resets the interface list.
        file.extend(block(0x0a0d0d0a, &shb));
        file.extend(block(1, &idb));
        file.extend(block(6, &epb));

        let frames: Vec<_> =
            PcapReader::new(&file[..]).unwrap().frames().map(Result::unwrap).collect();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].data, m);
        assert_eq!(frames[0].frequency_hz, Some(2_437_000_000));
        assert_eq!(frames[0].channel, Some(6));
        assert_eq!(frames[0].timestamp.timestamp(), 1_700_000_000);
        assert_eq!(frames[0].timestamp.timestamp_subsec_nanos(), 42);
    }

    #[test]
    fn garbage_and_truncation_are_errors_not_panics() {
        assert!(PcapReader::new(&b"nope nope nope"[..]).is_err());
        assert!(PcapReader::new(&b""[..]).is_err());
        let m = mpdu();
        let mut file = pcap(false, false, LINKTYPE_IEEE802_11, &[&m]);
        file.truncate(file.len() - 5);
        let mut r = PcapReader::new(&file[..]).unwrap();
        assert!(r.next_frame().is_err());
        // Other link types are skipped rather than misparsed.
        let file = pcap(false, false, 1, &[&m]);
        assert!(PcapReader::new(&file[..]).unwrap().next_frame().unwrap().is_none());
    }

    // An input that ends before its header is cut, not malformed; one that
    // is not a capture at all still is.
    #[test]
    fn an_input_that_ends_before_the_header_is_an_unexpected_eof() {
        let kind = |input: &[u8]| PcapReader::new(input).err().unwrap().kind();
        assert_eq!(kind(b""), io::ErrorKind::UnexpectedEof);
        // A valid magic number, then nothing.
        assert_eq!(kind(&[0xd4, 0xc3, 0xb2, 0xa1]), io::ErrorKind::UnexpectedEof);
        // The same for a pcapng section header: the magic, then nothing.
        assert_eq!(kind(&[0x0a, 0x0d, 0x0d, 0x0a]), io::ErrorKind::UnexpectedEof);
        assert_eq!(kind(b"nope nope nope"), io::ErrorKind::InvalidData);
    }

    // A cut between a record's header and its body is still a cut.
    #[test]
    fn a_cut_after_a_record_header_is_an_unexpected_eof() {
        let cut_kind = |file: &[u8]| {
            PcapReader::new(file).unwrap().next_packet().map(|_| ()).unwrap_err().kind()
        };
        let m = mpdu();
        let mut file = pcap(false, false, LINKTYPE_IEEE802_11, &[&m]);
        file.truncate(file.len() - m.len());
        assert_eq!(cut_kind(&file), io::ErrorKind::UnexpectedEof, "pcap packet");

        let mut shb = 0x1a2b3c4du32.to_le_bytes().to_vec();
        shb.extend_from_slice(&[1, 0, 0, 0]);
        shb.extend_from_slice(&[0xff; 8]);
        let section = block(0x0a0d0d0a, &shb);
        // A block cut after its type and length, then a second section cut
        // after its length and after its byte-order magic.
        for (next, keep) in [(block(5, &[0; 12]), 8), (section.clone(), 8), (section.clone(), 12)] {
            let file = [&section[..], &next[..keep]].concat();
            assert_eq!(cut_kind(&file), io::ErrorKind::UnexpectedEof, "pcapng, {keep} byte(s)");
        }
    }
}
