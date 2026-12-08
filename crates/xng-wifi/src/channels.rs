//! Wi-Fi channel numbering (IEEE 802.11-2020 Annex E) and the channel sets
//! Remote ID transmitters use.

/// Centre frequency in MHz of a 2.4 GHz or 5 GHz channel number.
pub fn channel_to_mhz(channel: u16) -> Option<u32> {
    match channel {
        1..=13 => Some(2407 + 5 * channel as u32),
        14 => Some(2484),
        32..=177 => Some(5000 + 5 * channel as u32),
        _ => None,
    }
}

/// Channel number of a centre frequency in MHz (2.4, 5 and 6 GHz bands).
pub fn mhz_to_channel(mhz: u32) -> Option<u16> {
    match mhz {
        2412..=2472 if (mhz - 2407) % 5 == 0 => Some(((mhz - 2407) / 5) as u16),
        2484 => Some(14),
        5160..=5885 if mhz % 5 == 0 => Some(((mhz - 5000) / 5) as u16),
        5955..=7115 if (mhz - 5950) % 5 == 0 => Some(((mhz - 5950) / 5) as u16),
        _ => None,
    }
}

/// ASTM F3411-22a Wi-Fi beacon Remote ID is unrestricted in channel, but
/// the specification's Wi-Fi NAN transport and most beacon implementations
/// sit on channel 6 (2437 MHz); 5 GHz transmitters use channel 149
/// (5745 MHz). Listening there first finds the most drones soonest.
pub const RID_PRIMARY_CHANNELS: &[u16] = &[6, 149];

/// Default hop plan: the three non-overlapping 2.4 GHz channels with 6
/// revisited between each (a DSSS beacon is usually still decodable one
/// channel off, so 1/6/11 covers the band), then the 5 GHz U-NII-3 and
/// U-NII-1 channels drones use.
pub const RID_HOP_PLAN: &[u16] = &[6, 1, 6, 11, 6, 149, 6, 36, 6, 153, 6, 157, 6, 161, 6, 165, 6, 40, 6, 44, 6, 48];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        for ch in (1..=14).chain([36, 40, 149, 165]) {
            let mhz = channel_to_mhz(ch).unwrap();
            assert_eq!(mhz_to_channel(mhz), Some(ch));
        }
        assert_eq!(channel_to_mhz(6), Some(2437));
        assert_eq!(channel_to_mhz(149), Some(5745));
        assert_eq!(mhz_to_channel(2438), None);
        assert_eq!(mhz_to_channel(5955), Some(1));
    }
}
