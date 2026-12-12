//! ITC channel numbers. Channels are 25 kHz apart in 220-222 MHz.

/// Center frequency of an ITC channel number.
pub fn frequency_hz(channel: u32) -> u64 {
    217_587_500 + u64::from(channel) * 25_000
}

/// Channel number of a center frequency, when it is on the raster.
pub fn channel_of(frequency_hz: u64) -> Option<u32> {
    let off = frequency_hz.checked_sub(217_587_500)?;
    (off % 25_000 == 0)
        .then_some((off / 25_000) as u32)
        .filter(|c| (80..=220).contains(c))
}

/// Channels the open monitors list as in use (itcmon's default table):
/// nationwide wayside and common channels, plus regional ones.
pub const KNOWN_CHANNELS: [u32; 27] = [
    101, 102, 107, 108, 113, 114, 125, 126, 127, 128, 131, 132, 134, 141, 142, 147, 148, 153, 154,
    165, 166, 167, 168, 171, 172, 174, 176,
];

/// What a channel is used for, where the open monitors say.
pub fn usage(channel: u32) -> Option<&'static str> {
    match channel {
        102 => Some("national common channel"),
        101 | 113 | 114 | 125 | 126 | 127 => Some("national wayside channel"),
        141 | 142 | 153 | 154 | 165 | 166 | 167 => Some("national"),
        131 | 132 | 171 | 172 => Some("regional"),
        107 | 108 | 128 | 134 | 147 | 148 | 168 | 174 => Some("Chicago and New York"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_102_is_the_common_channel() {
        assert_eq!(frequency_hz(102), 220_137_500);
        assert_eq!(channel_of(220_137_500), Some(102));
        assert_eq!(channel_of(220_140_000), None);
        assert_eq!(frequency_hz(176), 221_987_500);
    }
}
