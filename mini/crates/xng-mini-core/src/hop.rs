//! Which Wi-Fi channel to listen on, and when to move.

use xng_wifi::channels::RID_HOP_PLAN;

/// Walks xng's Remote ID hop plan, leaving out what the radio cannot tune.
#[derive(Debug, Clone)]
pub struct Hopper {
    has_5ghz: bool,
    next: usize,
    current: u8,
}

impl Hopper {
    /// How long to stay on each channel: xng's own default.
    pub const DWELL_MS: u32 = 300;

    pub fn new(has_5ghz: bool) -> Self {
        Self { has_5ghz, next: 0, current: 0 }
    }

    /// The next channel. Never the one just returned: a 2.4 GHz radio skips
    /// the 5 GHz entries, which would otherwise leave runs of channel 6.
    pub fn next_channel(&mut self) -> u8 {
        loop {
            let ch = RID_HOP_PLAN[self.next] as u8;
            self.next = (self.next + 1) % RID_HOP_PLAN.len();
            if (self.has_5ghz || ch <= 14) && ch != self.current {
                self.current = ch;
                return ch;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_2ghz_radio_alternates_with_channel_6() {
        let mut h = Hopper::new(false);
        let got: Vec<u8> = (0..8).map(|_| h.next_channel()).collect();
        assert_eq!(got, [6, 1, 6, 11, 6, 1, 6, 11]);
    }

    #[test]
    fn a_dual_band_radio_visits_the_whole_plan() {
        let mut h = Hopper::new(true);
        let got: Vec<u8> = (0..RID_HOP_PLAN.len()).map(|_| h.next_channel()).collect();
        assert!(RID_HOP_PLAN.iter().all(|c| got.contains(&(*c as u8))));
        assert!(got.windows(2).all(|w| w[0] != w[1]));
    }
}
