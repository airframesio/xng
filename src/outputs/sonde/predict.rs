//! Offline landing prediction from the flight's own track.
//!
//! Winds come from the flight itself: each pair of track points gives the
//! horizontal drift between their altitudes, averaged into 250 m layers.
//! The descent under a parachute is modeled with the rate growing with the
//! thinning air (rate ~ 1 / sqrt(density)), its sea-level value fitted to
//! what the sonde has shown so far. A sonde still climbing is first carried
//! up to an assumed burst altitude at its observed ascent rate. No network
//! is needed, so this works for stations without internet; SondeHub's
//! model-wind prediction is shown next to it when available.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use super::tracker::TrackPoint;

/// Altitude layer height for the wind profile.
const LAYER_M: f64 = 250.0;
/// Integration step.
const STEP_S: f64 = 10.0;
/// A path point is kept every this many steps.
const KEEP_EVERY: usize = 3;
/// Sea-level descent rate assumed before the sonde has shown its own.
pub const DEFAULT_DESCENT_MS: f64 = 5.0;
/// Burst altitude assumed for a sonde still climbing (typical for the
/// 350-600 g balloons met offices fly).
pub const DEFAULT_BURST_M: f64 = 30_000.0;
const EARTH_R: f64 = 6_371_000.0;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Prediction {
    /// `local` (this module) or `sondehub`.
    pub source: String,
    pub made_at: DateTime<Utc>,
    pub landing_lat: f64,
    pub landing_lon: f64,
    pub landing_alt: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landing_time: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub burst_alt: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub burst_lat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub burst_lon: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub descent_rate: Option<f64>,
    /// `[lat, lon, alt]` along the predicted path.
    pub path: Vec<[f64; 3]>,
}

/// Air density relative to sea level, International Standard Atmosphere
/// (troposphere to 11 km, isothermal above).
pub fn density_ratio(alt_m: f64) -> f64 {
    let h = alt_m.clamp(-500.0, 50_000.0);
    if h <= 11_000.0 {
        let t = 1.0 - 2.255_77e-5 * h;
        t.powf(4.255_88)
    } else {
        let at_tropopause = (1.0f64 - 2.255_77e-5 * 11_000.0).powf(4.255_88);
        at_tropopause * (-(h - 11_000.0) / 6_341.6).exp()
    }
}

/// Standard-atmosphere pressure (hPa) at an altitude, used for the Skew-T
/// when the sonde does not report pressure.
pub fn pressure_hpa(alt_m: f64) -> f64 {
    let h = alt_m.clamp(-500.0, 50_000.0);
    if h <= 11_000.0 {
        1013.25 * (1.0 - 2.255_77e-5 * h).powf(5.255_88)
    } else if h <= 20_000.0 {
        226.32 * (-(h - 11_000.0) / 6_341.6).exp()
    } else {
        // 20-32 km layer, lapse +1 K/km from 216.65 K.
        54.749 * (1.0 + (h - 20_000.0) / 216_650.0).powf(-34.163)
    }
}

/// Descent rate at `alt` for a parachute whose sea-level rate is `sea_ms`.
fn descent_at(sea_ms: f64, alt: f64) -> f64 {
    sea_ms / density_ratio(alt).sqrt()
}

/// Mean wind (east, north m/s) per altitude layer, from consecutive points.
#[derive(Debug, Default, Clone)]
pub struct WindProfile {
    layers: Vec<Option<(f64, f64)>>,
}

impl WindProfile {
    pub fn from_track(points: &[TrackPoint]) -> Self {
        let mut sum: Vec<(f64, f64, u32)> = Vec::new();
        // Pairs at least 20 s apart, so GPS noise averages out.
        let mut i = 0;
        while i < points.len() {
            let a = &points[i];
            let Some(j) = (i + 1..points.len()).find(|&j| (points[j].t - a.t).num_milliseconds() >= 20_000) else {
                break;
            };
            let b = &points[j];
            let dt = (b.t - a.t).num_milliseconds() as f64 / 1000.0;
            if dt > 0.0 && dt < 600.0 {
                let (e, n) = offset_m(a.lat, a.lon, b.lat, b.lon);
                let (u, v) = (e / dt, n / dt);
                // Faster than a jet stream: a bad fix, not wind.
                if u.hypot(v) < 120.0 {
                    let layer = (((a.alt + b.alt) / 2.0).max(0.0) / LAYER_M) as usize;
                    if sum.len() <= layer {
                        sum.resize(layer + 1, (0.0, 0.0, 0));
                    }
                    sum[layer].0 += u;
                    sum[layer].1 += v;
                    sum[layer].2 += 1;
                }
            }
            i = j;
        }
        Self {
            layers: sum
                .into_iter()
                .map(|(u, v, n)| (n > 0).then(|| (u / n as f64, v / n as f64)))
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.layers.iter().all(Option::is_none)
    }

    /// Wind at `alt`: its layer, else the nearest layer with data.
    pub fn at(&self, alt: f64) -> (f64, f64) {
        let want = (alt.max(0.0) / LAYER_M) as usize;
        let mut best: Option<(usize, (f64, f64))> = None;
        for (k, w) in self.layers.iter().enumerate() {
            if let Some(w) = w {
                let d = k.abs_diff(want);
                if best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, *w));
                }
            }
        }
        best.map(|(_, w)| w).unwrap_or((0.0, 0.0))
    }
}

/// East/north metres from (lat1, lon1) to (lat2, lon2) (equirectangular,
/// fine at the few-km spacing of track points).
pub fn offset_m(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> (f64, f64) {
    let mut dlon = lon2 - lon1;
    if dlon > 180.0 {
        dlon -= 360.0;
    } else if dlon < -180.0 {
        dlon += 360.0;
    }
    let lat_mid = ((lat1 + lat2) / 2.0).to_radians();
    (dlon.to_radians() * EARTH_R * lat_mid.cos(), (lat2 - lat1).to_radians() * EARTH_R)
}

fn move_by(lat: f64, lon: f64, east: f64, north: f64) -> (f64, f64) {
    let lat2 = lat + (north / EARTH_R).to_degrees();
    let mut lon2 = lon + (east / (EARTH_R * lat.to_radians().cos().max(0.01))).to_degrees();
    if lon2 > 180.0 {
        lon2 -= 360.0;
    } else if lon2 < -180.0 {
        lon2 += 360.0;
    }
    (lat2.clamp(-90.0, 90.0), lon2)
}

/// Great-circle distance in metres.
pub fn distance_m(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dp = p2 - p1;
    let dl = (lon2 - lon1).to_radians();
    let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * EARTH_R * a.sqrt().asin()
}

/// Inputs for one prediction.
pub struct PredictInput<'a> {
    pub points: &'a [TrackPoint],
    /// The sonde is coming down (burst seen).
    pub descending: bool,
    /// Ground altitude at the landing area.
    pub ground_alt: f64,
    /// Assumed burst altitude while climbing.
    pub burst_alt: f64,
}

/// Mean vertical rate over the last `secs` of the track.
pub fn recent_rate(points: &[TrackPoint], secs: i64) -> Option<f64> {
    let last = points.last()?;
    let first = points.iter().rev().take_while(|p| (last.t - p.t).num_seconds() <= secs).last()?;
    let dt = (last.t - first.t).num_milliseconds() as f64 / 1000.0;
    (dt >= 5.0).then(|| (last.alt - first.alt) / dt)
}

/// Predict the landing point, or `None` with too little track.
pub fn predict(input: &PredictInput) -> Option<Prediction> {
    let points = input.points;
    let last = points.last()?;
    if points.len() < 10 {
        return None;
    }
    let winds = WindProfile::from_track(points);
    // A short window on the way down, so the climb before a burst just
    // seen doesn't dilute the fall rate.
    let rate = recent_rate(points, if input.descending { 20 } else { 60 })?;
    let mut path = Vec::new();
    let (mut lat, mut lon, mut alt) = (last.lat, last.lon, last.alt);
    let mut t = last.t;
    let mut steps = 0usize;
    let push = |path: &mut Vec<[f64; 3]>, lat: f64, lon: f64, alt: f64| path.push([round6(lat), round6(lon), alt.round()]);
    push(&mut path, lat, lon, alt);

    let mut burst = None;
    if !input.descending {
        // Still climbing: carry it up at its own rate (a stalled reading
        // falls back to a typical 5 m/s).
        let up = if rate > 1.0 { rate } else { 5.0 };
        let top = input.burst_alt.max(alt + 100.0);
        while alt < top && steps < 50_000 {
            let (u, v) = winds.at(alt);
            (lat, lon) = move_by(lat, lon, u * STEP_S, v * STEP_S);
            alt = (alt + up * STEP_S).min(top);
            t += Duration::milliseconds((STEP_S * 1000.0) as i64);
            steps += 1;
            if steps % KEEP_EVERY == 0 {
                push(&mut path, lat, lon, alt);
            }
        }
        burst = Some((lat, lon, alt));
        push(&mut path, lat, lon, alt);
    }

    // Sea-level parachute rate fitted to the observed descent.
    let sea = if input.descending && rate < -1.0 {
        (-rate * density_ratio(last.alt).sqrt()).clamp(2.0, 15.0)
    } else {
        DEFAULT_DESCENT_MS
    };
    while alt > input.ground_alt && steps < 100_000 {
        let (u, v) = winds.at(alt);
        let down = descent_at(sea, alt);
        let step = STEP_S.min((alt - input.ground_alt) / down);
        (lat, lon) = move_by(lat, lon, u * step, v * step);
        alt -= down * step;
        t += Duration::milliseconds((step * 1000.0) as i64);
        steps += 1;
        if steps % KEEP_EVERY == 0 {
            push(&mut path, lat, lon, alt);
        }
    }
    let alt = input.ground_alt;
    push(&mut path, lat, lon, alt);
    Some(Prediction {
        source: "local".into(),
        made_at: Utc::now(),
        landing_lat: round6(lat),
        landing_lon: round6(lon),
        landing_alt: alt,
        landing_time: Some(t),
        burst_alt: burst.map(|b| b.2),
        burst_lat: burst.map(|b| round6(b.0)),
        burst_lon: burst.map(|b| round6(b.1)),
        descent_rate: Some((sea * 10.0).round() / 10.0),
        path,
    })
}

fn round6(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(t: DateTime<Utc>, lat: f64, lon: f64, alt: f64) -> TrackPoint {
        TrackPoint { t, lat, lon, alt, ..Default::default() }
    }

    #[test]
    fn standard_atmosphere() {
        assert!((density_ratio(0.0) - 1.0).abs() < 1e-9);
        // ISA density at 10 km is 0.3376 of sea level; pressure 264.4 hPa.
        assert!((density_ratio(10_000.0) - 0.3376).abs() < 0.002);
        assert!((pressure_hpa(10_000.0) - 264.4).abs() < 1.0);
        assert!((pressure_hpa(20_000.0) - 54.75).abs() < 0.5);
        assert!((pressure_hpa(30_000.0) - 11.97).abs() < 0.3);
    }

    #[test]
    fn descent_drifts_with_the_ascent_wind() {
        // Ascent from 0 to 6 km at 5 m/s with a steady 10 m/s wind to the east,
        // then descent from 6 km: the landing lies further east.
        let t0 = Utc::now();
        let mut pts = Vec::new();
        let (mut lat, mut lon) = (47.0, 8.0);
        for s in 0..1200 {
            let t = t0 + Duration::seconds(s);
            pts.push(pt(t, lat, lon, s as f64 * 5.0));
            (lat, lon) = move_by(lat, lon, 10.0, 0.0);
        }
        // 30 s of descent at 8 m/s.
        let top = pts.last().unwrap().alt;
        for s in 1..=30 {
            let t = t0 + Duration::seconds(1200 + s);
            pts.push(pt(t, lat, lon, top - s as f64 * 8.0));
            (lat, lon) = move_by(lat, lon, 10.0, 0.0);
        }
        let p = predict(&PredictInput { points: &pts, descending: true, ground_alt: 0.0, burst_alt: DEFAULT_BURST_M }).unwrap();
        let (east, north) = offset_m(lat, lon, p.landing_lat, p.landing_lon);
        assert!(east > 3_000.0 && east < 15_000.0, "east drift {east}");
        assert!(north.abs() < 200.0, "north drift {north}");
        assert!(p.landing_time.unwrap() > pts.last().unwrap().t);
        assert_eq!(p.landing_alt, 0.0);
        assert!(p.burst_alt.is_none());
    }

    #[test]
    fn climbing_sonde_goes_through_burst() {
        let t0 = Utc::now();
        let pts: Vec<_> = (0..120).map(|s| pt(t0 + Duration::seconds(s), 47.0, 8.0 + s as f64 * 1e-4, 100.0 + s as f64 * 5.0)).collect();
        let p = predict(&PredictInput { points: &pts, descending: false, ground_alt: 100.0, burst_alt: 20_000.0 }).unwrap();
        assert_eq!(p.burst_alt, Some(20_000.0));
        assert!(p.landing_lon > 8.0);
        assert!(p.path.iter().any(|q| q[2] >= 19_999.0));
    }
}
