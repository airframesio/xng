//! The Remote ID advertising-data layer: where an Open Drone ID message sits
//! inside the AdvData of a Bluetooth advertisement.
//!
//! ASTM F3411 puts every broadcast in one *Service Data - 16 bit UUID* AD
//! structure:
//!
//! ```text
//! len | 0x16 | 0xFA 0xFF | 0x0D | counter | message (25) or message pack
//!       type   UUID FFFA   app    1 byte
//! ```
//!
//! Bluetooth 4 legacy advertising carries one 25-byte message per
//! advertisement (31 bytes of AdvData is exactly enough), Bluetooth 5
//! extended advertising carries a message pack of up to nine.

/// AD type "Service Data - 16 bit UUID" (Bluetooth Assigned Numbers).
pub const AD_SERVICE_DATA_16: u8 = 0x16;
/// The 16-bit UUID assigned to ASTM International for Remote ID.
pub const ASTM_UUID: u16 = 0xFFFA;
/// The application code that marks Open Drone ID inside ASTM service data.
pub const ODID_APP_CODE: u8 = 0x0D;
/// Length of one Open Drone ID message.
pub const MESSAGE_LEN: usize = 25;

/// One AD structure: its type and its data (without the length and type).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdStructure<'a> {
    pub ad_type: u8,
    pub data: &'a [u8],
}

/// Walk the AD structures of an advertisement's AdvData. Stops at the first
/// zero length (early termination, Core Vol 3 Part C §11) or at a structure
/// that runs past the end.
pub fn ad_structures(adv_data: &[u8]) -> impl Iterator<Item = AdStructure<'_>> {
    let mut rest = adv_data;
    core::iter::from_fn(move || {
        let (&len, tail) = rest.split_first()?;
        let len = len as usize;
        if len == 0 || len > tail.len() {
            return None;
        }
        let (body, next) = tail.split_at(len);
        rest = next;
        Some(AdStructure { ad_type: body[0], data: &body[1..] })
    })
}

/// A Remote ID broadcast lifted out of AdvData.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RidServiceData<'a> {
    /// The transport's message counter (one byte, wraps at 255).
    pub counter: u8,
    /// What follows the counter: one 25-byte message, or a message pack.
    pub payload: &'a [u8],
}

impl RidServiceData<'_> {
    /// Message type nibble of the first payload byte (0xF = message pack).
    pub fn message_type(&self) -> Option<u8> {
        self.payload.first().map(|b| b >> 4)
    }

    /// Whether the payload is a message pack rather than a single message.
    pub fn is_pack(&self) -> bool {
        self.message_type() == Some(0xF)
    }
}

/// Why AdvData that looks like Remote ID was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RidAdError {
    /// ASTM service data with an application code other than 0x0D.
    UnknownAppCode(u8),
    /// The service data ends before a whole message.
    Truncated { have: usize },
}

/// Find the Remote ID service data in an advertisement.
///
/// `Ok(None)` means the advertisement is not Remote ID at all; an `Err` means
/// it claims to be (ASTM UUID) but cannot be used.
pub fn find_remote_id(adv_data: &[u8]) -> Result<Option<RidServiceData<'_>>, RidAdError> {
    let mut err = None;
    for ad in ad_structures(adv_data) {
        if ad.ad_type != AD_SERVICE_DATA_16 || ad.data.len() < 2 {
            continue;
        }
        if u16::from_le_bytes([ad.data[0], ad.data[1]]) != ASTM_UUID {
            continue;
        }
        let body = &ad.data[2..];
        let Some((&app, body)) = body.split_first() else {
            err = Some(RidAdError::Truncated { have: 0 });
            continue;
        };
        if app != ODID_APP_CODE {
            err = Some(RidAdError::UnknownAppCode(app));
            continue;
        }
        let Some((&counter, payload)) = body.split_first() else {
            err = Some(RidAdError::Truncated { have: 0 });
            continue;
        };
        if payload.len() < MESSAGE_LEN {
            err = Some(RidAdError::Truncated { have: payload.len() });
            continue;
        }
        return Ok(Some(RidServiceData { counter, payload }));
    }
    match err {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_adv(counter: u8, msg: &[u8; 25]) -> Vec<u8> {
        let mut v = vec![0x1E, 0x16, 0xFA, 0xFF, 0x0D, counter];
        v.extend_from_slice(msg);
        v
    }

    #[test]
    fn finds_a_legacy_message() {
        let mut msg = [0u8; 25];
        msg[0] = 0x12; // location, protocol version 2
        let adv = legacy_adv(7, &msg);
        assert_eq!(adv.len(), 31, "one message fills legacy AdvData exactly");
        let rid = find_remote_id(&adv).unwrap().unwrap();
        assert_eq!(rid.counter, 7);
        assert_eq!(rid.payload, &msg);
        assert_eq!(rid.message_type(), Some(1));
        assert!(!rid.is_pack());
    }

    #[test]
    fn skips_other_structures_first() {
        let mut adv = vec![0x02, 0x01, 0x06, 0x03, 0x03, 0xFA, 0xFF];
        adv.extend(legacy_adv(1, &[0xF0; 25]));
        let rid = find_remote_id(&adv).unwrap().unwrap();
        assert!(rid.is_pack());
    }

    #[test]
    fn other_advertisements_are_not_remote_id() {
        // Flags + a complete local name + another 16-bit service's data.
        let adv = [0x02, 0x01, 0x06, 0x04, 0x09, b'a', b'b', b'c', 0x04, 0x16, 0x0F, 0x18, 0x64];
        assert_eq!(find_remote_id(&adv), Ok(None));
        assert_eq!(find_remote_id(&[]), Ok(None));
    }

    #[test]
    fn reports_why_astm_data_is_unusable() {
        let adv = [0x05, 0x16, 0xFA, 0xFF, 0x0C, 0x00];
        assert_eq!(find_remote_id(&adv), Err(RidAdError::UnknownAppCode(0x0C)));
        let adv = [0x07, 0x16, 0xFA, 0xFF, 0x0D, 0x01, 0x00, 0x00];
        assert_eq!(find_remote_id(&adv), Err(RidAdError::Truncated { have: 2 }));
    }

    #[test]
    fn malformed_lengths_end_the_walk() {
        assert_eq!(ad_structures(&[0x05, 0x16, 0xFA]).count(), 0);
        assert_eq!(ad_structures(&[0x02, 0x01, 0x06, 0x00, 0x02, 0x01, 0x06]).count(), 1);
    }
}
