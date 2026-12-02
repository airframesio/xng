//! Per-sonde flight tracking: a smoothed ascent rate, the flight phase and
//! balloon burst detection, from successive GPS fixes.
//!
//! The ascent rate is the least-squares slope of altitude over the last
//! [`WINDOW_S`] seconds of fixes (GPS time), which is steadier than the
//! instantaneous vertical velocity the receiver reports. Burst is declared
//! once the sonde has climbed to at least [`MIN_BURST_ALT_M`] and then
//! falls: either the smoothed rate drops below [`BURST_RATE_MS`] with the
//! altitude [`BURST_DROP_M`] below the maximum, or the sonde's own descent
//! flag is set and the altitude has dropped 100 m. Burst stays set for the
//! rest of the flight.

use std::collections::VecDeque;

/// Ascent rate window, seconds.
pub const WINDOW_S: f64 = 10.0;
/// Lowest maximum altitude for a burst, metres.
pub const MIN_BURST_ALT_M: f64 = 3_000.0;
/// Smoothed vertical speed that counts as falling, m/s.
pub const BURST_RATE_MS: f64 = -4.0;
/// Drop below the maximum altitude needed with the rate test, metres.
pub const BURST_DROP_M: f64 = 300.0;

/// Flight phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Ground,
    Ascent,
    Descent,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Ground => "ground",
            Phase::Ascent => "ascent",
            Phase::Descent => "descent",
        }
    }
}

/// What the tracker knows after a fix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackState {
    pub ascent_rate_ms: Option<f64>,
    pub phase: Phase,
    pub burst: bool,
    pub max_alt_m: f64,
}

#[derive(Debug, Clone, Default)]
pub struct FlightTracker {
    fixes: VecDeque<(f64, f64)>,
    max_alt: Option<f64>,
    burst: bool,
}

impl FlightTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a fix: `t_s` is GPS time in seconds (any monotonic epoch),
    /// `alt_m` the altitude. `flight_mode` / `descending` are the sonde's
    /// own status flags.
    pub fn update(
        &mut self,
        t_s: f64,
        alt_m: f64,
        flight_mode: bool,
        descending: bool,
    ) -> TrackState {
        // A time jump backwards (or far forwards) means a restart or a
        // different flight under the same serial: start the window again.
        if let Some(&(last, _)) = self.fixes.back() {
            if t_s <= last {
                if t_s < last - 60.0 {
                    self.fixes.clear();
                } else {
                    return self.state(flight_mode);
                }
            } else if t_s - last > 600.0 {
                self.fixes.clear();
            }
        }
        self.fixes.push_back((t_s, alt_m));
        while self.fixes.front().is_some_and(|&(t, _)| t < t_s - WINDOW_S) {
            self.fixes.pop_front();
        }
        let max = self.max_alt.map_or(alt_m, |m| m.max(alt_m));
        self.max_alt = Some(max);

        let rate = self.rate();
        if !self.burst && max >= MIN_BURST_ALT_M {
            let by_rate = rate.is_some_and(|r| r < BURST_RATE_MS) && alt_m < max - BURST_DROP_M;
            let by_flag = flight_mode && descending && alt_m < max - 100.0;
            self.burst = by_rate || by_flag;
        }
        self.state(flight_mode)
    }

    fn state(&self, flight_mode: bool) -> TrackState {
        let rate = self.rate();
        let phase = if self.burst || rate.is_some_and(|r| r < -2.0) {
            Phase::Descent
        } else if flight_mode || rate.is_some_and(|r| r > 1.5) {
            Phase::Ascent
        } else {
            Phase::Ground
        };
        TrackState {
            ascent_rate_ms: rate,
            phase,
            burst: self.burst,
            max_alt_m: self.max_alt.unwrap_or(0.0),
        }
    }

    /// Least-squares slope of altitude over time in the window.
    fn rate(&self) -> Option<f64> {
        let n = self.fixes.len();
        if n < 3 {
            return None;
        }
        let span = self.fixes.back()?.0 - self.fixes.front()?.0;
        if span < 2.0 {
            return None;
        }
        let nf = n as f64;
        let mt = self.fixes.iter().map(|f| f.0).sum::<f64>() / nf;
        let ma = self.fixes.iter().map(|f| f.1).sum::<f64>() / nf;
        let (mut num, mut den) = (0.0, 0.0);
        for &(t, a) in &self.fixes {
            num += (t - mt) * (a - ma);
            den += (t - mt) * (t - mt);
        }
        (den > 0.0).then(|| num / den)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascent_burst_descent() {
        let mut tr = FlightTracker::new();
        let mut t = 0.0;
        // 60 s on the ground.
        for _ in 0..60 {
            let s = tr.update(t, 50.0, false, false);
            assert_eq!(s.phase, Phase::Ground);
            t += 1.0;
        }
        // Climb at 5 m/s to 30 km.
        let mut alt = 50.0;
        while alt < 30_000.0 {
            alt += 5.0;
            let s = tr.update(t, alt, true, false);
            t += 1.0;
            assert!(!s.burst);
        }
        let s = tr.update(t, alt, true, false);
        assert!((s.ascent_rate_ms.unwrap() - 4.5).abs() < 1.0);
        assert_eq!(s.phase, Phase::Ascent);
        // Fall at 40 m/s.
        let mut burst_at = None;
        for i in 0..30 {
            alt -= 40.0;
            t += 1.0;
            let s = tr.update(t, alt, true, false);
            if s.burst && burst_at.is_none() {
                burst_at = Some(i);
            }
        }
        let i = burst_at.expect("burst detected");
        assert!(i < 12, "burst seen after {i} s");
        let s = tr.update(t + 1.0, alt - 40.0, true, false);
        assert_eq!(s.phase, Phase::Descent);
        assert!(s.max_alt_m >= 30_000.0);
    }

    #[test]
    fn no_burst_below_minimum_altitude() {
        let mut tr = FlightTracker::new();
        for i in 0..100 {
            tr.update(i as f64, 1000.0 + (i as f64) * 10.0, true, false);
        }
        for i in 100..140 {
            let s = tr.update(i as f64, 2000.0 - (i - 100) as f64 * 20.0, true, false);
            assert!(!s.burst);
        }
    }
}
