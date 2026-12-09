//! Analog FPV channel plans: the 5.8 GHz bands every VTX and goggle shares
//! (A, B, E, F "Fat Shark", R "Raceband"), the low and extended 5 GHz bands
//! (D, U, O, L, H) and the common 1.2/1.3 GHz plan.
//!
//! The tables are the published plans (frequencies in MHz, channels 1–8).
//! Several bands share a frequency or sit a megahertz apart (F7 and R7 are
//! both 5880 MHz, A4 5805 / R5 5806): a detector cannot tell which band the
//! pilot selected, so [`aliases`] lists every name of a frequency and
//! [`nearest`] picks the most widely used one.

use serde::Serialize;

/// One band of eight channels.
#[derive(Debug, Clone, Copy)]
pub struct Band {
    /// Short id used in channel labels ("R" in "R5").
    pub id: &'static str,
    pub name: &'static str,
    /// The scan group this band belongs to (see [`GROUPS`]).
    pub group: &'static str,
    /// Channel 1..=8 centre frequencies, MHz.
    pub mhz: [u32; 8],
}

/// Every plan, in preference order: when two bands share a frequency the
/// earlier one names it (Raceband and Fat Shark are what most pilots fly).
pub const BANDS: &[Band] = &[
    Band { id: "R", name: "Raceband", group: "5g8", mhz: [5658, 5695, 5732, 5769, 5806, 5843, 5880, 5917] },
    Band { id: "F", name: "Fat Shark / ImmersionRC", group: "5g8", mhz: [5740, 5760, 5780, 5800, 5820, 5840, 5860, 5880] },
    Band { id: "A", name: "Boscam A", group: "5g8", mhz: [5865, 5845, 5825, 5805, 5785, 5765, 5745, 5725] },
    Band { id: "B", name: "Boscam B", group: "5g8", mhz: [5733, 5752, 5771, 5790, 5809, 5828, 5847, 5866] },
    Band { id: "E", name: "Boscam E / DJI", group: "5g8", mhz: [5705, 5685, 5665, 5645, 5885, 5905, 5925, 5945] },
    Band { id: "H", name: "Band H", group: "5g8x", mhz: [5653, 5693, 5733, 5773, 5813, 5853, 5893, 5933] },
    Band { id: "D", name: "Band D / low race", group: "5g3", mhz: [5362, 5399, 5436, 5473, 5510, 5547, 5584, 5621] },
    Band { id: "U", name: "Band U", group: "5g3", mhz: [5325, 5348, 5366, 5384, 5402, 5420, 5438, 5456] },
    Band { id: "O", name: "Band O", group: "5g3", mhz: [5474, 5492, 5510, 5528, 5546, 5564, 5582, 5600] },
    Band { id: "L", name: "Band L / low band", group: "5g3", mhz: [5333, 5373, 5413, 5453, 5493, 5533, 5573, 5613] },
    Band { id: "1G2", name: "1.2/1.3 GHz", group: "1g2", mhz: [1080, 1120, 1160, 1200, 1240, 1280, 1320, 1360] },
];

/// Scan groups: (name, what it covers).
pub const GROUPS: &[(&str, &str)] = &[
    ("5g8", "5.8 GHz bands A, B, E, F and R (5645-5945 MHz)"),
    ("5g8x", "5.8 GHz band H (5653-5933 MHz)"),
    ("5g3", "low 5 GHz bands D, U, O and L (5325-5621 MHz)"),
    ("1g2", "1.2/1.3 GHz (1080-1360 MHz)"),
];

/// A named channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ChannelName {
    /// Band id ("R").
    pub band: &'static str,
    /// Channel number, 1..=8.
    pub channel: u8,
    /// Nominal centre frequency, Hz.
    pub freq_hz: u64,
}

impl ChannelName {
    /// "R5"; the 1.2 GHz plan reads "1G2-5".
    pub fn label(&self) -> String {
        if self.band.len() > 1 {
            format!("{}-{}", self.band, self.channel)
        } else {
            format!("{}{}", self.band, self.channel)
        }
    }

    pub fn band_name(&self) -> &'static str {
        BANDS.iter().find(|b| b.id == self.band).map(|b| b.name).unwrap_or("")
    }
}

fn all() -> impl Iterator<Item = ChannelName> {
    BANDS.iter().flat_map(|b| {
        b.mhz
            .iter()
            .enumerate()
            .map(move |(i, &m)| ChannelName { band: b.id, channel: i as u8 + 1, freq_hz: m as u64 * 1_000_000 })
    })
}

/// The channel whose nominal frequency is `freq_hz` (within 500 kHz).
pub fn lookup(freq_hz: u64) -> Option<ChannelName> {
    nearest(freq_hz, 500_000)
}

/// The closest channel within `tol_hz`; ties and near-ties (within 1 MHz of
/// the closest) go to the band listed first in [`BANDS`].
pub fn nearest(freq_hz: u64, tol_hz: u64) -> Option<ChannelName> {
    aliases(freq_hz, tol_hz).into_iter().next()
}

/// Every channel name within 1 MHz of the closest channel to `freq_hz`
/// (itself within `tol_hz`), preferred band first.
pub fn aliases(freq_hz: u64, tol_hz: u64) -> Vec<ChannelName> {
    let best = all().map(|c| c.freq_hz.abs_diff(freq_hz)).min().unwrap_or(u64::MAX);
    if best > tol_hz {
        return Vec::new();
    }
    all().filter(|c| c.freq_hz.abs_diff(freq_hz) <= best + 1_000_000).collect()
}

/// Channel frequencies (Hz, ascending, duplicates removed) of the scan
/// groups named in `groups` ("5g8", "5g8x", "5g3", "1g2", or "all").
pub fn group_freqs(groups: &[&str]) -> Result<Vec<u64>, String> {
    let mut out = Vec::new();
    for g in groups {
        let g = g.trim().to_ascii_lowercase();
        if g != "all" && !GROUPS.iter().any(|(n, _)| *n == g) {
            let names: Vec<&str> = GROUPS.iter().map(|(n, _)| *n).collect();
            return Err(format!("unknown FPV band group '{g}' (use {} or all)", names.join(", ")));
        }
        for b in BANDS.iter().filter(|b| g == "all" || b.group == g) {
            out.extend(b.mhz.iter().map(|&m| m as u64 * 1_000_000));
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_entries() {
        assert_eq!(lookup(5_800_000_000).unwrap().label(), "F4");
        assert_eq!(lookup(5_658_000_000).unwrap().label(), "R1");
        assert_eq!(lookup(5_917_000_000).unwrap().label(), "R8");
        assert_eq!(lookup(5_865_000_000).unwrap().label(), "A1");
        assert_eq!(lookup(5_725_000_000).unwrap().label(), "A8");
        assert_eq!(lookup(5_945_000_000).unwrap().label(), "E8");
        assert_eq!(lookup(5_925_000_000).unwrap().label(), "E7");
        assert_eq!(lookup(5_362_000_000).unwrap().label(), "D1");
        assert_eq!(lookup(1_280_000_000).unwrap().label(), "1G2-6");
        assert!(lookup(5_000_000_000).is_none());
    }

    #[test]
    fn shared_frequencies_list_every_name() {
        // 5880 MHz is both Raceband 7 and Fat Shark 8.
        let a: Vec<String> = aliases(5_880_000_000, 500_000).iter().map(|c| c.label()).collect();
        assert_eq!(a, ["R7", "F8"]);
        // A4 5805 and R5 5806 are one megahertz apart: the measured carrier
        // cannot separate them, so both are named, Raceband first.
        let a: Vec<String> = aliases(5_805_400_000, 4_000_000).iter().map(|c| c.label()).collect();
        assert_eq!(a, ["R5", "A4"]);
        assert_eq!(nearest(5_805_400_000, 4_000_000).unwrap().label(), "R5");
    }

    #[test]
    fn every_band_has_eight_distinct_channels() {
        for b in BANDS {
            let mut m = b.mhz.to_vec();
            m.sort_unstable();
            m.dedup();
            assert_eq!(m.len(), 8, "band {}", b.id);
        }
    }

    #[test]
    fn groups() {
        let f = group_freqs(&["5g8"]).unwrap();
        assert_eq!((f[0], *f.last().unwrap()), (5_645_000_000, 5_945_000_000));
        // 40 channels, two shared (5880 F8/R7 and none other exactly equal).
        assert_eq!(f.len(), 39);
        assert!(group_freqs(&["2g4"]).is_err());
        assert_eq!(group_freqs(&["all"]).unwrap().len(), group_freqs(&["5g8", "5g8x", "5g3", "1g2"]).unwrap().len());
    }
}
