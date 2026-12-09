//! ATCS address decode.
//!
//! An ATCS address is a string of BCD digits. The first digit is the
//! address type, the next three the AAR railroad number
//! ([`crate::railroads`]). The rest depends on the type; the layouts below
//! are the ones in the public Siemens manuals (COM-00-97-10 appendix A.2,
//! COM-00-94-03 appendix A.1):
//!
//! | Type | Digits | Layout | Fields |
//! |---|---|---|---|
//! | 1 locomotive | 12 | `1.RRR.VVVVVV.DD` | vehicle number, device on board |
//! | 2 office | 10 | `2.RRR.NN.DDDD` | office unit (node), application (device) |
//! | 3 wireline / base | 10 | `3.RRR.NN.DDDD` | node, base device |
//! | 5 wayside (older, ARES) | 10 | `5.RRR.NN.LL.GG` | node, code line, group |
//! | 7 wayside | 14 | `7.RRR.LLL.GGG.SS.DD` | code line, group (location), subnode, device |
//!
//! A 10-digit type 7 address is read as `7.RRR.LLL.GGG`. Other lengths
//! keep their digits after the railroad number unsplit.

use serde::Serialize;

/// The user-group / direction class given by an ATCS address's first digit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AddressType {
    /// 0 — network applications (ground network).
    Network,
    /// 1 — locomotive applications.
    Locomotive,
    /// 2 — host applications (office / dispatch).
    Host,
    /// 3 — wayside equipment, wireline connected.
    WaysideWireline,
    /// 4 — other mobiles.
    OtherMobile,
    /// 5 — wayside equipment, RF connected (field MCP).
    WaysideRf,
    /// Any other leading digit: 6 trucks and portable terminals, 7
    /// hierarchical wayside, 8-9 unassigned.
    Other(u8),
}

impl AddressType {
    pub fn from_digit(d: u8) -> Self {
        match d {
            0 => AddressType::Network,
            1 => AddressType::Locomotive,
            2 => AddressType::Host,
            3 => AddressType::WaysideWireline,
            4 => AddressType::OtherMobile,
            5 => AddressType::WaysideRf,
            other => AddressType::Other(other),
        }
    }

    /// True for the two field (wayside / MCP) directions.
    pub fn is_field(self) -> bool {
        matches!(self, AddressType::WaysideWireline | AddressType::WaysideRf)
    }

    /// True for the ground-side directions (network / host / office).
    pub fn is_ground(self) -> bool {
        matches!(self, AddressType::Network | AddressType::Host)
    }

    /// Short human label.
    pub fn label(self) -> &'static str {
        match self {
            AddressType::Network => "network",
            AddressType::Locomotive => "locomotive",
            AddressType::Host => "host/office",
            AddressType::WaysideWireline => "wayside-wireline",
            AddressType::OtherMobile => "other-mobile",
            AddressType::WaysideRf => "wayside-rf/mcp",
            AddressType::Other(6) => "truck/portable",
            AddressType::Other(7) => "hierarchical-wayside",
            AddressType::Other(_) => "other",
        }
    }
}

/// A decoded ATCS address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AtcsAddress {
    /// The verbatim BCD digit string, e.g. "2125385538".
    pub digits: String,
    /// User-group / direction from the first digit.
    pub addr_type: AddressType,
    /// AAR-assigned railroad number (digits 2..4), e.g. 802 for UPRR.
    pub railroad: u16,
    /// The digits after the railroad number, verbatim. Empty if the
    /// address is only type + railroad.
    pub routing: String,
    /// Code line or region number (wayside types 5 and 7).
    pub line: Option<u16>,
    /// Group: the control point or location on the code line (types 5, 7).
    pub group: Option<u16>,
    /// Node: office unit (type 2), base or routing region (types 3, 5).
    pub node: Option<u32>,
    /// Equipment at the location (type 7; 01 is its office radio).
    pub subnode: Option<u8>,
    /// Device or application (types 1, 2, 3, 7).
    pub device: Option<u16>,
    /// Locomotive number (type 1).
    pub vehicle: Option<u32>,
}

impl AtcsAddress {
    /// Parse a BCD digit string into an ATCS address. Returns `None` if the
    /// string is empty or contains a non-digit.
    pub fn parse(digits: &str) -> Option<Self> {
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let bytes = digits.as_bytes();
        let addr_type = AddressType::from_digit(bytes[0] - b'0');

        // Railroad is digits 2..4 (the three after the type digit), when
        // present; shorter addresses just carry what they have.
        let railroad = if bytes.len() >= 4 {
            digits[1..4].parse::<u16>().ok()?
        } else {
            digits[1..].parse::<u16>().unwrap_or(0)
        };

        let routing = if bytes.len() > 4 {
            digits[4..].to_string()
        } else {
            String::new()
        };

        let mut a = AtcsAddress {
            digits: digits.to_string(),
            addr_type,
            railroad,
            routing,
            line: None,
            group: None,
            node: None,
            subnode: None,
            device: None,
            vehicle: None,
        };
        let r = a.routing.clone();
        let num = |range: std::ops::Range<usize>| r[range].parse::<u32>().ok();
        match (addr_type, r.len()) {
            (AddressType::Locomotive, 8) => {
                a.vehicle = num(0..6);
                a.device = num(6..8).map(|v| v as u16);
            }
            (AddressType::Host | AddressType::WaysideWireline, 6) => {
                a.node = num(0..2);
                a.device = num(2..6).map(|v| v as u16);
            }
            (AddressType::WaysideRf, 6) => {
                a.node = num(0..2);
                a.line = num(2..4).map(|v| v as u16);
                a.group = num(4..6).map(|v| v as u16);
            }
            (AddressType::Other(7), 6 | 10) => {
                a.line = num(0..3).map(|v| v as u16);
                a.group = num(3..6).map(|v| v as u16);
                if r.len() == 10 {
                    a.subnode = num(6..8).map(|v| v as u8);
                    a.device = num(8..10).map(|v| v as u16);
                }
            }
            _ => {}
        }
        Some(a)
    }

    /// The address with dots between its fields, e.g.
    /// `7.802.675.038.02.02`; unsplit layouts keep the tail together.
    pub fn dotted(&self) -> String {
        let d = &self.digits;
        if d.len() < 4 {
            return d.clone();
        }
        let cuts: &[usize] = match (self.addr_type, self.routing.len()) {
            (AddressType::Locomotive, 8) => &[6],
            (AddressType::Host | AddressType::WaysideWireline, 6) => &[2],
            (AddressType::WaysideRf, 6) => &[2, 4],
            (AddressType::Other(7), 6) => &[3],
            (AddressType::Other(7), 10) => &[3, 6, 8],
            _ => &[],
        };
        let mut out = format!("{}.{}", &d[..1], &d[1..4]);
        let mut at = 0;
        for &c in cuts.iter().chain(std::iter::once(&self.routing.len())) {
            if c > at {
                out.push('.');
                out.push_str(&self.routing[at..c]);
            }
            at = c;
        }
        out
    }

    /// Reporting mark and name of the railroad, when the number is in the
    /// AAR list.
    pub fn railroad_name(&self) -> Option<(&'static str, &'static str)> {
        crate::railroads::lookup(self.railroad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Anchored to the sigidwiki.com decoded Spec-200 sample:
    ///   "To Dispatch: 2125385538"  (a Host / dispatch address)
    /// Leading digit 2 = Host (office/dispatch); the three digits after
    /// the type digit are the AAR railroad number = 125.
    #[test]
    fn host_dispatch_address_from_sigidwiki_sample() {
        let a = AtcsAddress::parse("2125385538").unwrap();
        assert_eq!(a.addr_type, AddressType::Host);
        assert!(a.addr_type.is_ground());
        assert!(!a.addr_type.is_field());
        assert_eq!(a.railroad, 125);
        assert_eq!(a.routing, "385538");
        assert_eq!((a.node, a.device), (Some(38), Some(5538)));
        assert_eq!(a.dotted(), "2.125.38.5538");
    }

    /// Anchored to the same sigidwiki.com sample:
    ///   "Wayside Device - RF: 5125013826"  (a field MCP address)
    /// Leading digit 5 = Wayside-RF (field MCP); railroad = 125 (the same
    /// railroad as the dispatch peer above); type 5 is node, code line,
    /// group.
    #[test]
    fn wayside_rf_address_from_sigidwiki_sample() {
        let a = AtcsAddress::parse("5125013826").unwrap();
        assert_eq!(a.addr_type, AddressType::WaysideRf);
        assert!(a.addr_type.is_field());
        assert!(!a.addr_type.is_ground());
        assert_eq!(a.railroad, 125);
        assert_eq!(a.routing, "013826");
        assert_eq!((a.node, a.line, a.group), (Some(1), Some(38), Some(26)));
        assert_eq!(a.dotted(), "5.125.01.38.26");
    }

    /// The user-group identifier table (AAR Standard Manual of ATCS).
    #[test]
    fn address_type_digit_table() {
        assert_eq!(AddressType::from_digit(0), AddressType::Network);
        assert_eq!(AddressType::from_digit(1), AddressType::Locomotive);
        assert_eq!(AddressType::from_digit(2), AddressType::Host);
        assert_eq!(AddressType::from_digit(3), AddressType::WaysideWireline);
        assert_eq!(AddressType::from_digit(4), AddressType::OtherMobile);
        assert_eq!(AddressType::from_digit(5), AddressType::WaysideRf);
        assert_eq!(AddressType::from_digit(7), AddressType::Other(7));
    }

    /// The Siemens manuals' example: CP Rail, code line 8, control point
    /// 1, equipment 03, device 02.
    #[test]
    fn type7_wayside_split() {
        let a = AtcsAddress::parse("71050080010302").unwrap();
        assert_eq!(a.addr_type, AddressType::Other(7));
        assert_eq!(a.railroad, 105);
        assert_eq!((a.line, a.group), (Some(8), Some(1)));
        assert_eq!((a.subnode, a.device), (Some(3), Some(2)));
        assert_eq!(a.dotted(), "7.105.008.001.03.02");
        assert_eq!(a.railroad_name().unwrap().0, "CP");
        // Ten digits: code line and group only.
        let a = AtcsAddress::parse("7802005003").unwrap();
        assert_eq!((a.line, a.group, a.subnode), (Some(5), Some(3), None));
        assert_eq!(a.dotted(), "7.802.005.003");
    }

    /// The source of the real Atcssample1 frames and the 10-digit
    /// locomotive address of the real ATCSspec200 frames (not the 12-digit
    /// layout, so its tail stays unsplit).
    #[test]
    fn real_recording_addresses() {
        let a = AtcsAddress::parse("78026750380202").unwrap();
        assert_eq!(a.dotted(), "7.802.675.038.02.02");
        assert_eq!(a.railroad_name().unwrap().0, "UP");
        let l = AtcsAddress::parse("1802211701").unwrap();
        assert_eq!((l.vehicle, l.device), (None, None));
        assert_eq!(l.dotted(), "1.802.211701");
        let l = AtcsAddress::parse("180200211701").unwrap();
        assert_eq!((l.vehicle, l.device), (Some(2117), Some(1)));
        assert_eq!(l.dotted(), "1.802.002117.01");
    }

    #[test]
    fn rejects_non_digits_and_empty() {
        assert!(AtcsAddress::parse("").is_none());
        assert!(AtcsAddress::parse("21x5").is_none());
    }
}
