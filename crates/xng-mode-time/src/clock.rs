//! Local clock check: map capture samples to the receiver's wall clock and
//! compare with the time a station says it is.
//!
//! The decoder notes the wall-clock time each block of IQ is handed to it.
//! A live SDR delivers samples at the sample rate, so the time of any past
//! sample follows from the latest note. A file plays faster than real time,
//! so its notes say nothing about when the samples were taken: the clock
//! check is then skipped, unless the caller gives the recording's start time
//! ([`Clock::set_stream_start`]).
//!
//! Station time at the receiver is the broadcast second plus the propagation
//! delay: ground wave at the speed of light for LF, a simple F2-layer hop
//! model (300 km reflection height, hops of at most 4000 km) for HF. The HF
//! figure is an estimate; real skywave paths vary by a millisecond or two.

use chrono::{DateTime, Utc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Speed of light, km per millisecond.
const C_KM_PER_MS: f64 = 299.792_458;
const EARTH_KM: f64 = 6_371.0;
/// HF reflection height and longest single hop.
const F2_KM: f64 = 300.0;
const MAX_HOP_KM: f64 = 4_000.0;

/// Great-circle distance, km.
pub fn distance_km(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, lo1) = (a.0.to_radians(), a.1.to_radians());
    let (la2, lo2) = (b.0.to_radians(), b.1.to_radians());
    let h = ((la2 - la1) / 2.0).sin().powi(2)
        + la1.cos() * la2.cos() * ((lo2 - lo1) / 2.0).sin().powi(2);
    2.0 * EARTH_KM * h.sqrt().min(1.0).asin()
}

/// Propagation delay estimate, milliseconds, and the model used.
pub fn propagation_ms(
    station: (f64, f64),
    receiver: (f64, f64),
    carrier_hz: u64,
) -> (f64, &'static str) {
    let d = distance_km(station, receiver);
    if carrier_hz < 300_000 {
        return (d / C_KM_PER_MS, "ground-wave");
    }
    let hops = (d / MAX_HOP_KM).ceil().max(1.0);
    let half = d / hops / 2.0;
    let path = hops * 2.0 * (half * half + F2_KM * F2_KM).sqrt();
    (path / C_KM_PER_MS, "sky-wave")
}

/// Sample-to-wall-clock map for one channel.
#[derive(Debug, Clone, Default)]
pub struct Clock {
    rate: f64,
    first: Option<(u64, SystemTime)>,
    last: Option<(u64, SystemTime)>,
    stream_start: Option<SystemTime>,
}

/// How a sample's wall-clock time was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reference {
    /// From the arrival time of live samples.
    Live,
    /// From a start time given for a recording.
    StreamStart,
}

impl Reference {
    pub fn as_str(self) -> &'static str {
        match self {
            Reference::Live => "live",
            Reference::StreamStart => "recording-start",
        }
    }
}

impl Clock {
    pub fn new(rate: f64) -> Self {
        Self {
            rate,
            ..Default::default()
        }
    }

    pub fn set_stream_start(&mut self, t: SystemTime) {
        self.stream_start = Some(t);
    }

    /// Note that samples up to (not including) `sample` had arrived at `now`.
    pub fn note(&mut self, sample: u64, now: SystemTime) {
        if self.first.is_none() {
            self.first = Some((sample, now));
        }
        self.last = Some((sample, now));
    }

    /// True once samples have been arriving at about the sample rate for
    /// at least 5 seconds (a file replays much faster).
    pub fn is_live(&self) -> bool {
        let (Some((s0, t0)), Some((s1, t1))) = (self.first, self.last) else {
            return false;
        };
        let audio_s = (s1 - s0) as f64 / self.rate;
        let wall_s = t1
            .duration_since(t0)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        audio_s >= 5.0 && wall_s >= 0.8 * audio_s
    }

    /// Wall-clock time of (fractional) sample `sample`.
    pub fn wall_at(&self, sample: f64) -> Option<(SystemTime, Reference)> {
        if let Some(t0) = self.stream_start {
            return Some((add_secs(t0, sample / self.rate), Reference::StreamStart));
        }
        if !self.is_live() {
            return None;
        }
        let (s1, t1) = self.last?;
        Some((
            add_secs(t1, (sample - s1 as f64) / self.rate),
            Reference::Live,
        ))
    }
}

fn add_secs(t: SystemTime, s: f64) -> SystemTime {
    if s >= 0.0 {
        t + Duration::from_secs_f64(s)
    } else {
        t - Duration::from_secs_f64(-s)
    }
}

/// Milliseconds since the Unix epoch.
pub fn epoch_ms(t: SystemTime) -> f64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64() * 1000.0,
        Err(e) => -e.duration().as_secs_f64() * 1000.0,
    }
}

pub fn utc_ms(t: DateTime<Utc>) -> f64 {
    t.timestamp_millis() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_fort_collins_to_boston() {
        let d = distance_km((40.678, -105.047), (42.36, -71.06));
        assert!((d - 2_850.0).abs() < 40.0, "{d}");
    }

    #[test]
    fn lf_propagation_is_light_time() {
        // DCF77 to Berlin, ~420 km: about 1.4 ms.
        let (ms, model) = propagation_ms((50.016, 9.011), (52.52, 13.405), 77_500);
        assert_eq!(model, "ground-wave");
        assert!((ms - 1.4).abs() < 0.1, "{ms}");
    }

    #[test]
    fn hf_propagation_adds_hop_geometry() {
        // WWV to Boston: one hop, a little longer than the ground distance.
        let (ms, model) = propagation_ms((40.678, -105.047), (42.36, -71.06), 10_000_000);
        assert_eq!(model, "sky-wave");
        assert!(ms > 9.5 && ms < 10.5, "{ms}");
    }

    #[test]
    fn file_replay_is_not_live() {
        let t0 = SystemTime::now();
        let mut c = Clock::new(12_000.0);
        c.note(0, t0);
        // 60 s of samples arrive within 1 s of wall time.
        c.note(720_000, t0 + Duration::from_secs(1));
        assert!(!c.is_live());
        assert!(c.wall_at(0.0).is_none());
        c.set_stream_start(t0);
        let (w, r) = c.wall_at(12_000.0).unwrap();
        assert_eq!(r, Reference::StreamStart);
        assert!((epoch_ms(w) - epoch_ms(t0) - 1000.0).abs() < 0.01);
    }

    #[test]
    fn live_stream_maps_samples_to_arrival_time() {
        let t0 = SystemTime::now();
        let mut c = Clock::new(12_000.0);
        c.note(0, t0);
        c.note(120_000, t0 + Duration::from_secs(10));
        assert!(c.is_live());
        let (w, r) = c.wall_at(60_000.0).unwrap();
        assert_eq!(r, Reference::Live);
        assert!((epoch_ms(w) - epoch_ms(t0) - 5_000.0).abs() < 0.01);
    }
}
