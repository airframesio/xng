//! Radiotap capture header (<https://www.radiotap.org/>), the per-frame
//! metadata monitor-mode drivers prepend: channel, rate, signal level and
//! whether the FCS is included or failed.
//!
//! Only the fields the drone modes use are decoded (bits 0-6 of the first
//! `present` word). Later fields are skipped by trusting the header's own
//! length, so unknown or vendor fields never break frame extraction.

/// Decoded radiotap fields.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Radiotap {
    /// Total header length; the 802.11 frame starts here.
    pub header_len: usize,
    /// MAC timestamp in microseconds.
    pub tsft: Option<u64>,
    /// Flags field (bit 1).
    pub flags: Option<u8>,
    /// Legacy rate in units of 500 kbit/s.
    pub rate_500k: Option<u8>,
    /// Channel centre frequency in MHz.
    pub channel_mhz: Option<u16>,
    /// Channel flags (0x0020 CCK, 0x0040 OFDM, 0x0080 2 GHz, 0x0100 5 GHz).
    pub channel_flags: Option<u16>,
    pub signal_dbm: Option<i8>,
    pub noise_dbm: Option<i8>,
}

/// Flags bit: the frame includes its 4-byte FCS.
pub const FLAG_FCS_INCLUDED: u8 = 0x10;
/// Flags bit: the frame failed the FCS check.
pub const FLAG_BAD_FCS: u8 = 0x40;

impl Radiotap {
    pub fn fcs_included(&self) -> bool {
        self.flags.is_some_and(|f| f & FLAG_FCS_INCLUDED != 0)
    }
    pub fn bad_fcs(&self) -> bool {
        self.flags.is_some_and(|f| f & FLAG_BAD_FCS != 0)
    }
}

/// Parse a radiotap header from the start of a captured packet. `None`
/// when the header is malformed (wrong version, length past the packet).
pub fn parse(pkt: &[u8]) -> Option<Radiotap> {
    if pkt.len() < 8 || pkt[0] != 0 {
        return None;
    }
    let header_len = u16::from_le_bytes([pkt[2], pkt[3]]) as usize;
    if header_len < 8 || header_len > pkt.len() {
        return None;
    }
    let hdr = &pkt[..header_len];
    let first = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
    // Skip chained present words (bit 31 set means another follows).
    let mut off = 8;
    let mut word = first;
    while word & 0x8000_0000 != 0 {
        word = u32::from_le_bytes(hdr.get(off..off + 4)?.try_into().ok()?);
        off += 4;
    }

    let mut rt = Radiotap { header_len, ..Default::default() };
    // (bit, size, alignment) in field order. Alignment is relative to the
    // start of the radiotap header.
    const FIELDS: [(u32, usize, usize); 7] =
        [(0, 8, 8), (1, 1, 1), (2, 1, 1), (3, 4, 2), (4, 2, 2), (5, 1, 1), (6, 1, 1)];
    for (bit, size, align) in FIELDS {
        if first & (1 << bit) == 0 {
            continue;
        }
        off = off.div_ceil(align) * align;
        let Some(v) = hdr.get(off..off + size) else {
            // Header shorter than its present word claims: keep what was
            // read and still trust header_len for the frame offset.
            return Some(rt);
        };
        match bit {
            0 => rt.tsft = Some(u64::from_le_bytes(v.try_into().unwrap())),
            1 => rt.flags = Some(v[0]),
            2 => rt.rate_500k = Some(v[0]),
            3 => {
                rt.channel_mhz = Some(u16::from_le_bytes([v[0], v[1]]));
                rt.channel_flags = Some(u16::from_le_bytes([v[2], v[3]]));
            }
            5 => rt.signal_dbm = Some(v[0] as i8),
            6 => rt.noise_dbm = Some(v[0] as i8),
            _ => {}
        }
        off += size;
    }
    Some(rt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_rate_channel_signal() {
        // present = flags | rate | channel | antsignal | antenna | db antsignal
        let h = [
            0x00, 0x00, 0x11, 0x00, 0x2e, 0x18, 0x00, 0x00, 0x00, 0x02, 0x85, 0x09, 0xa0, 0x00,
            0xdf, 0x01, 0x04, 0x80, 0x00,
        ];
        let rt = parse(&h).unwrap();
        assert_eq!(rt.header_len, 17);
        assert_eq!(rt.flags, Some(0));
        assert_eq!(rt.rate_500k, Some(2));
        assert_eq!(rt.channel_mhz, Some(2437));
        assert_eq!(rt.channel_flags, Some(0x00a0));
        assert_eq!(rt.signal_dbm, Some(-33));
        assert!(!rt.fcs_included());
    }

    #[test]
    fn tsft_alignment_and_extended_present() {
        // Two present words; TSFT must align to 8 (offset 12 -> 16).
        let mut h = vec![0u8, 0, 0, 0];
        h.extend_from_slice(&(0x8000_0003u32).to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes());
        h.extend_from_slice(&[0; 4]); // padding to 16
        h.extend_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
        h.push(FLAG_FCS_INCLUDED | FLAG_BAD_FCS);
        let len = h.len() as u16;
        h[2..4].copy_from_slice(&len.to_le_bytes());
        let rt = parse(&h).unwrap();
        assert_eq!(rt.tsft, Some(0x0102_0304_0506_0708));
        assert!(rt.fcs_included() && rt.bad_fcs());
    }

    #[test]
    fn minimal_and_malformed() {
        let rt = parse(&[0, 0, 9, 0, 4, 0, 0, 0, 2, 0x80]).unwrap();
        assert_eq!((rt.header_len, rt.rate_500k), (9, Some(2)));
        assert!(parse(&[1, 0, 8, 0, 0, 0, 0, 0]).is_none());
        assert!(parse(&[0, 0, 99, 0, 0, 0, 0, 0]).is_none());
        // Present word claims fields the header has no room for.
        let rt = parse(&[0, 0, 8, 0, 0x2e, 0, 0, 0, 1, 2]).unwrap();
        assert_eq!((rt.header_len, rt.flags), (8, None));
    }
}
