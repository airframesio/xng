//! IEEE 802.11 frame input for xng.
//!
//! Every Wi-Fi-borne mode (Remote ID beacons, NAN service discovery, vendor
//! drone IDs) starts from the same thing: an 802.11 MPDU plus what the
//! receiver knew about it (time, channel, signal level, whether the FCS
//! held). This crate produces that [`WifiFrame`] from four sources and
//! knows nothing about what the frames mean:
//!
//! ```text
//! pcap / pcapng file or stream ─┐
//! Linux monitor-mode interface ─┼─► [WifiFrame] ─► mode crates
//! SDR IQ (802.11b DSSS 1/2 Mb/s)┘
//! ```
//!
//! * [`pcap`] reads classic pcap and pcapng with link types 105 (bare
//!   802.11) and 127 (radiotap); packets of other link types are skipped.
//! * [`radiotap`] parses the capture header that monitor-mode drivers put in
//!   front of each frame.
//! * [`capture`] opens a monitor-mode interface on Linux (AF_PACKET) and can
//!   hop channels.
//! * [`dsss`] demodulates 802.11b DSSS 1 and 2 Mb/s frames from IQ, so an
//!   SDR with 20 MHz of bandwidth can stand in for a Wi-Fi adapter.
//!
//! See PROVENANCE.md for the sourcing of each protocol fact.

//!
//! Without the default `std` feature this crate is `no_std` and holds only the
//! frame parsing below and [`channels`], which is how the xng-mini firmware
//! (`mini/`) uses it: its radio hands over bare MPDUs.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::{format, string::String, vec::Vec};

#[cfg(feature = "std")]
pub mod capture;
pub mod channels;
#[cfg(feature = "std")]
pub mod dsss;
#[cfg(feature = "std")]
pub mod pcap;
#[cfg(feature = "std")]
pub mod radiotap;

#[cfg(feature = "std")]
use chrono::{DateTime, Utc};

/// Frame Control type field values.
pub const TYPE_MGMT: u8 = 0;
pub const TYPE_CTRL: u8 = 1;
pub const TYPE_DATA: u8 = 2;

/// Management frame subtypes used by the drone modes.
pub const SUBTYPE_PROBE_RESP: u8 = 5;
pub const SUBTYPE_BEACON: u8 = 8;
pub const SUBTYPE_ACTION: u8 = 13;
pub const SUBTYPE_ACTION_NO_ACK: u8 = 14;

/// Information element id of a vendor-specific element.
pub const IE_SSID: u8 = 0;
pub const IE_DS_PARAMS: u8 = 3;
pub const IE_VENDOR: u8 = 221;

/// Length of the fixed management MAC header (no HT Control field).
pub const MGMT_HEADER_LEN: usize = 24;
/// Fixed fields at the start of a beacon / probe response body: timestamp
/// (8), beacon interval (2), capability information (2).
pub const BEACON_FIXED_LEN: usize = 12;

/// One received 802.11 frame and its reception metadata.
#[cfg(feature = "std")]
#[derive(Debug, Clone, PartialEq)]
pub struct WifiFrame {
    /// Reception time (capture timestamp for files, wall clock when live).
    pub timestamp: DateTime<Utc>,
    /// Channel centre frequency in Hz, when the source reported it.
    pub frequency_hz: Option<u64>,
    /// Channel number derived from [`Self::frequency_hz`].
    pub channel: Option<u16>,
    /// Received signal strength in dBm.
    pub rssi_dbm: Option<i8>,
    /// Noise floor in dBm.
    pub noise_dbm: Option<i8>,
    /// PHY rate in kbit/s (1000 for the DSSS 1 Mb/s that beacons use).
    pub rate_kbps: Option<u32>,
    /// `Some(true)` when an FCS was present and matched, `Some(false)` when
    /// it was present and did not (or the driver flagged it bad), `None`
    /// when the source carried no FCS to check.
    pub fcs_ok: Option<bool>,
    /// The MPDU starting at Frame Control, with any FCS removed.
    pub data: Vec<u8>,
}

/// The addressing part of an 802.11 MAC header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacHeader {
    /// 0 management, 1 control, 2 data, 3 extension.
    pub frame_type: u8,
    pub subtype: u8,
    /// Frame Control flag byte (ToDS, FromDS, Retry, Protected, Order...).
    pub flags: u8,
    /// Receiver / destination address.
    pub addr1: [u8; 6],
    /// Transmitter / source address.
    pub addr2: [u8; 6],
    /// BSSID for management frames.
    pub addr3: [u8; 6],
    /// 12-bit sequence number.
    pub seq: u16,
    /// Offset of the frame body within [`WifiFrame::data`].
    pub body_offset: usize,
}

#[cfg(feature = "std")]
impl WifiFrame {
    /// A frame with no reception metadata, for tests and synthetic input.
    pub fn bare(data: Vec<u8>) -> Self {
        Self {
            timestamp: Utc::now(),
            frequency_hz: None,
            channel: None,
            rssi_dbm: None,
            noise_dbm: None,
            rate_kbps: None,
            fcs_ok: None,
            data,
        }
    }

    /// Parse the MAC header. `None` for frames too short to carry three
    /// addresses (ACK, CTS and other short control frames) and for
    /// protocol versions other than 0.
    pub fn mac(&self) -> Option<MacHeader> {
        parse_mac(&self.data)
    }

    /// Body of a management frame: the bytes after the 24-byte header.
    /// `None` for non-management frames and for protected (encrypted)
    /// management frames.
    pub fn mgmt_body(&self) -> Option<&[u8]> {
        mgmt_body(&self.data)
    }

    /// Information elements of a beacon or probe response, past the fixed
    /// fields. `None` for every other frame.
    pub fn beacon_ies(&self) -> Option<&[u8]> {
        beacon_ies(&self.data)
    }

    /// False only when the source checked the FCS and it failed.
    pub fn fcs_usable(&self) -> bool {
        self.fcs_ok != Some(false)
    }
}

/// Parse an 802.11 MAC header from the start of an MPDU.
pub fn parse_mac(data: &[u8]) -> Option<MacHeader> {
    if data.len() < MGMT_HEADER_LEN {
        return None;
    }
    let fc0 = data[0];
    if fc0 & 0x03 != 0 {
        return None;
    }
    let frame_type = (fc0 >> 2) & 0x03;
    let subtype = fc0 >> 4;
    let flags = data[1];
    let mut body_offset = MGMT_HEADER_LEN;
    match frame_type {
        TYPE_MGMT => {
            // +HTC: the Order bit on a management frame adds HT Control.
            if flags & 0x80 != 0 {
                body_offset += 4;
            }
        }
        TYPE_DATA => {
            if flags & 0x03 == 0x03 {
                body_offset += 6; // address 4
            }
            if subtype & 0x08 != 0 {
                body_offset += 2; // QoS Control
                if flags & 0x80 != 0 {
                    body_offset += 4;
                }
            }
        }
        _ => return None,
    }
    if data.len() < body_offset {
        return None;
    }
    let addr = |o: usize| -> [u8; 6] { data[o..o + 6].try_into().unwrap() };
    Some(MacHeader {
        frame_type,
        subtype,
        flags,
        addr1: addr(4),
        addr2: addr(10),
        addr3: addr(16),
        seq: u16::from_le_bytes([data[22], data[23]]) >> 4,
        body_offset,
    })
}

/// Body of a management MPDU; `None` for non-management frames
/// and for protected (encrypted) ones.
pub fn mgmt_body(mpdu: &[u8]) -> Option<&[u8]> {
    let mac = parse_mac(mpdu)?;
    if mac.frame_type != TYPE_MGMT || mac.flags & 0x40 != 0 {
        return None;
    }
    mpdu.get(mac.body_offset..)
}

/// Information elements of a beacon or probe response MPDU, past the fixed
/// fields. `None` for every other frame.
pub fn beacon_ies(mpdu: &[u8]) -> Option<&[u8]> {
    let mac = parse_mac(mpdu)?;
    if !(mac.subtype == SUBTYPE_BEACON || mac.subtype == SUBTYPE_PROBE_RESP) {
        return None;
    }
    mgmt_body(mpdu)?.get(BEACON_FIXED_LEN..)
}

/// Iterate information elements as `(id, value)`. Stops quietly at the
/// first element whose length runs past the buffer, which is how truncated
/// captures and trailing garbage are tolerated.
pub fn ies(mut buf: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    core::iter::from_fn(move || {
        if buf.len() < 2 {
            return None;
        }
        let (id, len) = (buf[0], buf[1] as usize);
        if buf.len() < 2 + len {
            buf = &[];
            return None;
        }
        let value = &buf[2..2 + len];
        buf = &buf[2 + len..];
        Some((id, value))
    })
}

/// Vendor-specific elements as `(oui, oui_type, payload)`, where payload is
/// what follows the type byte.
pub fn vendor_ies(buf: &[u8]) -> impl Iterator<Item = ([u8; 3], u8, &[u8])> {
    ies(buf).filter_map(|(id, v)| {
        if id != IE_VENDOR || v.len() < 4 {
            return None;
        }
        Some(([v[0], v[1], v[2]], v[3], &v[4..]))
    })
}

/// The SSID element as text (lossy UTF-8). `None` when absent or hidden
/// (zero length or all NUL).
pub fn ssid(ie_buf: &[u8]) -> Option<String> {
    let (_, v) = ies(ie_buf).find(|(id, _)| *id == IE_SSID)?;
    if v.is_empty() || v.iter().all(|b| *b == 0) {
        return None;
    }
    Some(String::from_utf8_lossy(v).into_owned())
}

/// Channel advertised in the DS Parameter Set element. This is the channel
/// the transmitter is on, which on 2.4 GHz can differ from the channel the
/// receiver was tuned to (DSSS beacons are heard one or two channels off).
pub fn ds_channel(ie_buf: &[u8]) -> Option<u8> {
    let (_, v) = ies(ie_buf).find(|(id, _)| *id == IE_DS_PARAMS)?;
    v.first().copied()
}

/// `aa:bb:cc:dd:ee:ff`.
pub fn mac_to_string(mac: &[u8; 6]) -> String {
    mac.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

/// IEEE 802.11 FCS: CRC-32 (reflected 0x04C11DB7, init and xorout all ones)
/// over the MPDU, transmitted least significant byte first.
pub fn fcs(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = CRC_TABLE[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

const CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

/// True when the last four bytes of `mpdu_with_fcs` are the FCS of the rest.
pub fn fcs_matches(mpdu_with_fcs: &[u8]) -> bool {
    let n = mpdu_with_fcs.len();
    if n < 4 {
        return false;
    }
    let want = u32::from_le_bytes(mpdu_with_fcs[n - 4..].try_into().unwrap());
    fcs(&mpdu_with_fcs[..n - 4]) == want
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fcs_check_value() {
        // CRC-32/ISO-HDLC check value.
        assert_eq!(fcs(b"123456789"), 0xCBF4_3926);
        let mut f = b"123456789".to_vec();
        f.extend_from_slice(&0xCBF4_3926u32.to_le_bytes());
        assert!(fcs_matches(&f));
        f[0] ^= 1;
        assert!(!fcs_matches(&f));
    }

    fn beacon() -> Vec<u8> {
        let mut f = vec![0x80, 0x00, 0, 0];
        f.extend_from_slice(&[0xff; 6]);
        f.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        f.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        f.extend_from_slice(&[0x30, 0x12]);
        f.extend_from_slice(&[0; 12]);
        f.extend_from_slice(&[0, 3, b'a', b'b', b'c']);
        f.extend_from_slice(&[3, 1, 6]);
        f.extend_from_slice(&[221, 6, 0xfa, 0x0b, 0xbc, 0x0d, 0x55, 0x66]);
        f
    }

    #[test]
    fn beacon_header_and_elements() {
        let fr = WifiFrame::bare(beacon());
        let mac = fr.mac().unwrap();
        assert_eq!((mac.frame_type, mac.subtype), (TYPE_MGMT, SUBTYPE_BEACON));
        assert_eq!(mac.addr2, [1, 2, 3, 4, 5, 6]);
        assert_eq!(mac.seq, 0x123);
        let ie = fr.beacon_ies().unwrap();
        assert_eq!(ssid(ie).as_deref(), Some("abc"));
        assert_eq!(ds_channel(ie), Some(6));
        let v: Vec<_> = vendor_ies(ie).collect();
        assert_eq!(v, vec![([0xfa, 0x0b, 0xbc], 0x0d, &[0x55u8, 0x66][..])]);
        assert_eq!(mac_to_string(&mac.addr2), "01:02:03:04:05:06");
    }

    #[test]
    fn truncated_element_stops_iteration() {
        let buf = [0u8, 1, b'x', 221, 50, 1, 2];
        assert_eq!(ies(&buf).count(), 1);
    }

    #[test]
    fn short_and_nonzero_version_frames_rejected() {
        assert!(parse_mac(&[0xd4, 0, 0, 0, 1, 2, 3, 4, 5, 6]).is_none());
        let mut b = beacon();
        b[0] |= 1;
        assert!(parse_mac(&b).is_none());
    }

    #[test]
    fn protected_management_has_no_body() {
        let mut b = beacon();
        b[1] |= 0x40;
        assert!(WifiFrame::bare(b).mgmt_body().is_none());
    }
}
