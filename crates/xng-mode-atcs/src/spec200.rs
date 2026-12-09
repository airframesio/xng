//! ATCS datagram (layer 3) decode: the packet carried in each radio frame
//! (AAR S-5800 datagram header, formerly ATCS Specification 200).
//!
//! ```text
//! octet 1   Q D 1 0 P P P A   (MSB first): Q service signal, D delivery
//!           confirmation, then the channel group 0-15: three priority
//!           bits (0 is the most urgent) and the A bit, which is 1 when
//!           the radio link does not acknowledge (odd groups)
//! octet 2   logical channel number
//! octet 3   P(S) send sequence number in the top 7 bits
//! octet 4   P(R) receive sequence number in the top 7 bits
//! octet 5   source address length (high nibble), destination length (low),
//!           in digits
//! ...       destination digits then source digits, packed BCD, high
//!           nibble first, digit 0 sent as hex A
//! ...       facility length (low 6 bits), facilities, user data
//! ```
//!
//! Radio-only short forms: an acknowledgement (GFI 0011) or inbound
//! negative acknowledgement (GFI 0000) has octet 1, P(R), the address
//! lengths and one address, nothing else.

use crate::address::AtcsAddress;
use serde::Serialize;

/// A decoded ATCS datagram.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Datagram {
    /// "data", "ack", "nack", "rf-ack" (out of coverage) or "service-signal".
    pub kind: &'static str,
    /// General format identifier (top nibble of octet 1).
    pub gfi: u8,
    /// Delivery confirmation requested.
    pub delivery_confirmation: bool,
    /// Channel group 0-15: priority times two, plus one when the radio
    /// link does not acknowledge.
    pub channel_group: u8,
    /// Priority 0-7 (0 is the most urgent).
    pub priority: u8,
    /// What the priority is for.
    pub priority_name: &'static str,
    /// True when the radio link acknowledges (even groups).
    pub arq: bool,
    /// Logical channel number (full header only).
    pub channel: Option<u8>,
    /// P(S), mod 128 (full header only).
    pub send_seq: Option<u8>,
    /// P(R), mod 128.
    pub recv_seq: u8,
    pub destination: Option<AtcsAddress>,
    pub source: Option<AtcsAddress>,
    /// "inbound" (to a ground host or the network), "outbound" (from the
    /// ground) or "rf-to-rf".
    pub direction: &'static str,
    #[serde(with = "crate::hex_bytes")]
    pub facilities: Vec<u8>,
    /// User data: the application message ([`crate::app`]), as sent.
    #[serde(with = "crate::hex_bytes")]
    pub user_data: Vec<u8>,
    /// Printable ASCII found in the user data (runs of 4+ characters),
    /// joined by spaces; empty when there is none.
    pub text: String,
}

/// Read `n` packed-BCD digits starting at nibble `nib` (high nibble of
/// `bytes[0]` is nibble 0). Hex A is digit 0; B-F are invalid.
fn read_digits(bytes: &[u8], nib: usize, n: usize) -> Option<String> {
    let mut s = String::with_capacity(n);
    for i in nib..nib + n {
        let o = *bytes.get(i / 2)?;
        let d = if i % 2 == 0 { o >> 4 } else { o & 0x0F };
        let d = match d {
            0xA | 0 => 0,
            1..=9 => d,
            _ => return None,
        };
        s.push((b'0' + d) as char);
    }
    Some(s)
}

fn address(bytes: &[u8], nib: usize, n: usize) -> Option<Option<AtcsAddress>> {
    if n == 0 {
        return Some(None);
    }
    Some(Some(AtcsAddress::parse(&read_digits(bytes, nib, n)?)?))
}

fn printable_text(data: &[u8]) -> String {
    let mut runs = Vec::new();
    let mut cur = String::new();
    for &b in data {
        if (0x20..0x7F).contains(&b) {
            cur.push(b as char);
        } else {
            if cur.trim().len() >= 4 {
                runs.push(cur.split_whitespace().collect::<Vec<_>>().join(" "));
            }
            cur.clear();
        }
    }
    if cur.trim().len() >= 4 {
        runs.push(cur.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    runs.join(" ")
}

fn direction(src: &Option<AtcsAddress>, dst: &Option<AtcsAddress>) -> &'static str {
    let ground = |a: &Option<AtcsAddress>| a.as_ref().is_some_and(|a| a.addr_type.is_ground());
    if ground(dst) {
        "inbound"
    } else if ground(src) {
        "outbound"
    } else {
        "rf-to-rf"
    }
}

/// Use of each priority (S-5800 channel group table).
pub fn priority_name(priority: u8) -> &'static str {
    match priority {
        0 => "emergency",
        1 => "time critical",
        2 => "operational",
        4 => "normal",
        6 => "long messages",
        7 => "low priority",
        _ => "reserved",
    }
}

/// Decode a datagram. Returns `None` for an empty or malformed one.
pub fn decode_datagram(b: &[u8]) -> Option<Datagram> {
    let o1 = *b.first()?;
    let gfi = o1 >> 4;
    let channel_group = o1 & 0x0F;
    let priority = channel_group >> 1;
    let priority_name = priority_name(priority);
    let arq = channel_group % 2 == 0;

    if gfi == 0b0011 || gfi == 0b0000 {
        // Short acknowledgement / negative acknowledgement.
        if b.len() < 3 {
            return None;
        }
        let recv_seq = b[1] >> 1;
        let (src_len, dst_len) = ((b[2] >> 4) as usize, (b[2] & 0x0F) as usize);
        let destination = address(&b[3..], 0, dst_len)?;
        let source = address(&b[3..], dst_len, src_len)?;
        if destination.is_none() && source.is_none() {
            return None;
        }
        return Some(Datagram {
            kind: if gfi == 0b0011 { "ack" } else { "nack" },
            gfi,
            delivery_confirmation: false,
            channel_group,
            priority,
            priority_name,
            arq,
            channel: None,
            send_seq: None,
            recv_seq,
            direction: direction(&source, &destination),
            destination,
            source,
            facilities: Vec::new(),
            user_data: Vec::new(),
            text: String::new(),
        });
    }

    // Full header: bits 6-5 of octet 1 must be 10.
    if o1 & 0x30 != 0x20 || b.len() < 5 {
        return None;
    }
    let service_signal = o1 & 0x80 != 0;
    let (src_len, dst_len) = ((b[4] >> 4) as usize, (b[4] & 0x0F) as usize);
    let destination = address(&b[5..], 0, dst_len)?;
    let source = address(&b[5..], dst_len, src_len)?;
    let mut off = 5 + (src_len + dst_len).div_ceil(2);
    let (facilities, user_data) = if off < b.len() {
        let flen = (b[off] & 0x3F) as usize;
        off += 1;
        let fend = (off + flen).min(b.len());
        (b[off..fend].to_vec(), b[fend..].to_vec())
    } else {
        (Vec::new(), Vec::new())
    };
    let kind = if service_signal {
        "service-signal"
    } else if gfi == 0b0010 && user_data.is_empty() {
        "rf-ack"
    } else {
        "data"
    };
    Some(Datagram {
        kind,
        gfi,
        delivery_confirmation: o1 & 0x40 != 0,
        channel_group,
        priority,
        priority_name,
        arq,
        channel: Some(b[1]),
        send_seq: Some(b[2] >> 1),
        recv_seq: b[3] >> 1,
        direction: direction(&source, &destination),
        destination,
        source,
        facilities,
        text: printable_text(&user_data),
        user_data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::AddressType;

    /// A full datagram laid out from the header definition: D set, channel
    /// group 8, P(S) 25, a 10-digit host destination and locomotive source
    /// with zeros sent as A, no facilities, user data with some text.
    #[test]
    fn decodes_full_datagram() {
        let mut b = vec![0x68, 0x00, 0x32, 0x00, 0xAA];
        b.extend([0x28, 0xA2, 0xA2, 0x5A, 0xA2]); // 2802025002
        b.extend([0x18, 0xA2, 0x21, 0x17, 0xA1]); // 1802211701
        b.push(0x00);
        b.extend([0x74, 0x02]);
        b.extend(b"880M-C  Ver 4.0");
        let d = decode_datagram(&b).unwrap();
        assert_eq!(d.kind, "data");
        assert!(d.delivery_confirmation && d.arq);
        assert_eq!(d.channel_group, 8);
        assert_eq!((d.priority, d.priority_name), (4, "normal"));
        assert_eq!(d.send_seq, Some(25));
        assert_eq!(d.recv_seq, 0);
        let dst = d.destination.unwrap();
        assert_eq!(dst.digits, "2802025002");
        assert_eq!(dst.addr_type, AddressType::Host);
        assert_eq!(dst.railroad, 802);
        let src = d.source.unwrap();
        assert_eq!(src.digits, "1802211701");
        assert_eq!(src.addr_type, AddressType::Locomotive);
        assert_eq!(d.direction, "inbound");
        assert_eq!(d.text, "880M-C Ver 4.0");
    }

    #[test]
    fn decodes_inbound_ack() {
        // ACK on group 8, P(R) 26, 10-digit wayside source, no destination.
        let b = [0x38, 0x34, 0xA0, 0x51, 0x25, 0xA1, 0x38, 0x26];
        let d = decode_datagram(&b).unwrap();
        assert_eq!(d.kind, "ack");
        assert_eq!(d.recv_seq, 26);
        assert!(d.destination.is_none());
        assert_eq!(d.source.unwrap().digits, "5125013826");
    }

    #[test]
    fn rejects_bad_format_bits_and_bcd() {
        assert!(decode_datagram(&[0x68, 0, 0, 0, 0x11, 0x2B]).is_none()); // B digit
        assert!(decode_datagram(&[0x50, 0, 0, 0, 0x00]).is_none()); // bits 6-5 = 01
        assert!(decode_datagram(&[]).is_none());
    }
}
