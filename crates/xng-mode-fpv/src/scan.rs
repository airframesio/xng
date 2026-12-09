//! Hop plans: which capture centres cover a set of channels.
//!
//! A 20 MS/s radio sees one or two 5.8 GHz channels at a time, so covering
//! the band means retuning. The plan groups neighbouring channels into as
//! few captures as the sample rate allows and keeps every channel well
//! inside its capture, where the whole carrier is visible.

use crate::{channels, WIDE_RATE};

/// Capture centres (Hz, ascending) that cover `channel_hz` at
/// `sample_rate`. Every channel lies within 17.5 % of the sample rate of a
/// centre. A capture aimed at a single channel is tuned a little off it, so
/// the radio's DC spike does not sit on the carrier.
pub fn plan(channel_hz: &[u64], sample_rate: f64) -> Vec<u64> {
    let mut ch: Vec<u64> = channel_hz.to_vec();
    ch.sort_unstable();
    ch.dedup();
    // A narrow radio sees a slice of one channel at a time.
    let span = if sample_rate >= WIDE_RATE { (sample_rate * 0.35) as u64 } else { 0 };
    let mut out = Vec::new();
    let mut i = 0;
    while i < ch.len() {
        let first = ch[i];
        let mut last = first;
        while i < ch.len() && ch[i] - first <= span {
            last = ch[i];
            i += 1;
        }
        let mid = (first + last) / 2;
        out.push(if first == last { mid + (sample_rate * 0.11) as u64 } else { mid });
    }
    out
}

/// The plan for named band groups ("5g8", "5g3", "1g2", "all", ...).
pub fn plan_for_groups(groups: &[&str], sample_rate: f64) -> Result<Vec<u64>, String> {
    Ok(plan(&channels::group_freqs(groups)?, sample_rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_channel_is_inside_a_capture() {
        for rate in [8e6, 10e6, 20e6, 40e6, 56e6] {
            let ch = channels::group_freqs(&["5g8"]).unwrap();
            let hops = plan(&ch, rate);
            for c in &ch {
                let d = hops.iter().map(|h| h.abs_diff(*c)).min().unwrap();
                assert!((d as f64) <= rate * 0.176, "{c} is {d} Hz from a hop at {rate} S/s");
            }
            assert!(hops.windows(2).all(|w| w[0] < w[1]));
        }
        // 20 MS/s: 39 channels in far fewer captures.
        let hops = plan(&channels::group_freqs(&["5g8"]).unwrap(), 20e6);
        assert!(hops.len() <= 30, "{} hops", hops.len());
    }

    #[test]
    fn narrow_radio_visits_each_channel() {
        let hops = plan_for_groups(&["1g2"], 2.4e6).unwrap();
        assert_eq!(hops.len(), 8);
        assert_eq!(hops[0], 1_080_000_000 + 264_000);
    }
}
