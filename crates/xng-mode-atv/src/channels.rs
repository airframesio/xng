//! Names of the analog FPV video channels.
//!
//! A small private table so a tuned frequency can be shown as "F4" or
//! "R1". The analog FPV detection mode carries the full channel plans; this
//! lookup is to be replaced by it.

/// The 5.8 GHz bands every analog FPV transmitter and receiver share
/// (band letter, the eight channel frequencies in MHz).
const BANDS_5G8: [(&str, [u32; 8]); 6] = [
    ("A", [5865, 5845, 5825, 5805, 5785, 5765, 5745, 5725]),
    ("B", [5733, 5752, 5771, 5790, 5809, 5828, 5847, 5866]),
    ("E", [5705, 5685, 5665, 5645, 5885, 5905, 5925, 5945]),
    ("F", [5740, 5760, 5780, 5800, 5820, 5840, 5860, 5880]),
    ("R", [5658, 5695, 5732, 5769, 5806, 5843, 5880, 5917]),
    // Lettered "D" to match the analog FPV detection mode (some charts
    // call this series "L").
    ("D", [5362, 5399, 5436, 5473, 5510, 5547, 5584, 5621]),
];

/// A named channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Channel {
    pub band: &'static str,
    /// 1..=8.
    pub channel: u8,
    pub freq_hz: u64,
}

impl Channel {
    pub fn label(&self) -> String {
        format!("{}{}", self.band, self.channel)
    }
}

/// The channel nearest `freq_hz`, if one lies within `tol_hz`. Where two
/// bands share a frequency (F7 and R7 at 5880 MHz) the first listed wins.
pub fn nearest(freq_hz: u64, tol_hz: u64) -> Option<Channel> {
    let mut best: Option<(u64, Channel)> = None;
    for (band, freqs) in BANDS_5G8 {
        for (i, mhz) in freqs.iter().enumerate() {
            let f = *mhz as u64 * 1_000_000;
            let d = f.abs_diff(freq_hz);
            if d <= tol_hz && best.as_ref().is_none_or(|b| d < b.0) {
                best = Some((
                    d,
                    Channel {
                        band,
                        channel: i as u8 + 1,
                        freq_hz: f,
                    },
                ));
            }
        }
    }
    best.map(|b| b.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(nearest(5_800_000_000, 2_000_000).unwrap().label(), "F4");
        assert_eq!(nearest(5_658_500_000, 2_000_000).unwrap().label(), "R1");
        assert_eq!(nearest(5_925_000_000, 2_000_000).unwrap().label(), "E7");
        assert!(nearest(1_090_000_000, 2_000_000).is_none());
    }
}
