//! Groups bursts into emitters and measures what a single burst cannot
//! show: the frame period, the hop set and the carrier raster.

use crate::features::{BurstFeatures, Modulation};
use serde::{Deserialize, Serialize};

/// One transmitter as seen over an observation window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Emitter {
    pub modulation: Modulation,
    /// Bursts in the window.
    pub bursts: u32,
    /// Median occupied bandwidth, Hz.
    pub bandwidth_hz: f64,
    /// Median burst length, ms.
    pub burst_ms: f64,
    /// Frame period, ms, when the bursts keep one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_ms: Option<f64>,
    /// Distinct carrier positions.
    pub hops: u32,
    /// Lowest and highest burst centre relative to the capture centre, Hz.
    pub span_hz: (f64, f64),
    /// Carrier raster step, Hz, when the hop centres sit on one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raster_step_hz: Option<f64>,
    /// Offset of the carriers from that raster, Hz (carrier error of the
    /// emitter plus that of the receiver).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raster_offset_hz: Option<f64>,
    /// Median symbol rate, Bd (FSK).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baud: Option<f64>,
    /// Median RMS frequency deviation, Hz (FSK and chirp).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freq_dev_hz: Option<f64>,
    /// Median chirp rate, Hz/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chirp_rate_hz_s: Option<f64>,
    /// LoRa spreading factor implied by the chirp rate and bandwidth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spreading_factor: Option<f64>,
    /// Median OFDM useful symbol time, µs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ofdm_symbol_us: Option<f64>,
    /// Median cyclic-prefix correlation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cp_corr: Option<f64>,
    /// Median turn-on time, µs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rise_us: Option<f64>,
    /// Median SNR, dB.
    pub snr_db: f64,
    /// Median power, dBFS.
    pub power_db: f64,
    /// Share of the window the emitter was on the air.
    pub duty: f64,
    /// Start of the first and last burst, s since stream start.
    pub first_s: f64,
    pub last_s: f64,
}

fn median(v: &mut [f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let m = v.len() / 2;
    v.select_nth_unstable_by(m, |a, b| a.total_cmp(b));
    Some(v[m])
}

fn med_of<F: Fn(&BurstFeatures) -> Option<f64>>(b: &[&BurstFeatures], f: F) -> Option<f64> {
    let mut v: Vec<f64> = b.iter().filter_map(|x| f(x)).collect();
    // A measurement most bursts lack is not a property of the emitter.
    if v.len() * 2 < b.len() {
        return None;
    }
    median(&mut v)
}

fn med_any<F: Fn(&BurstFeatures) -> Option<f64>>(b: &[&BurstFeatures], f: F) -> Option<f64> {
    let mut v: Vec<f64> = b.iter().filter_map(|x| f(x)).collect();
    median(&mut v)
}

/// ln of how far `x / y` is from the nearest ratio n/m with n, m <= 4.
pub fn harmonic_ratio(x: f64, y: f64) -> f64 {
    let mut best = f64::INFINITY;
    for n in 1..=4 {
        for m in 1..=4 {
            let d = (x * m as f64 / (y * n as f64)).ln();
            if d.abs() < best.abs() {
                best = d;
            }
        }
    }
    best
}

/// The symbol rate most bursts agree on (within 0.5 %), the higher one on
/// a tie; `None` when under half the bursts show a rate.
fn commonest(b: &[&BurstFeatures]) -> Option<f64> {
    let v: Vec<f64> = b.iter().filter_map(|x| x.baud).collect();
    if v.len() * 2 < b.len() {
        return None;
    }
    let mut best = (0usize, 0.0f64);
    for &x in &v {
        let n = v.iter().filter(|y| (**y / x - 1.0).abs() < 0.005).count();
        if n > best.0 || (n == best.0 && x > best.1) {
            best = (n, x);
        }
    }
    let mut near: Vec<f64> = v.into_iter().filter(|y| (*y / best.1 - 1.0).abs() < 0.005).collect();
    median(&mut near)
}

/// Fewest bursts that make an emitter.
const MIN_BURSTS: usize = 4;

/// Group the bursts of one window (`window_s` long) into emitters.
pub fn emitters(bursts: &[BurstFeatures], window_s: f64) -> Vec<Emitter> {
    // Drop the pieces a burst's turn-on splatter leaves next to it: a
    // shorter burst starting with a longer one on the same carrier.
    let mut keep: Vec<&BurstFeatures> = Vec::with_capacity(bursts.len());
    for (i, b) in bursts.iter().enumerate() {
        let shadowed = bursts.iter().enumerate().any(|(j, o)| {
            i != j
                && o.duration_s > 2.0 * b.duration_s
                && (o.t_start_s - b.t_start_s).abs() < 3e-4
                && (o.center_offset_hz - b.center_offset_hz).abs() < o.bandwidth_hz.max(b.bandwidth_hz)
        });
        if !shadowed {
            keep.push(b);
        }
    }
    // Greedy clusters on modulation, bandwidth and the clock a burst shows.
    struct Cluster<'a> {
        m: Modulation,
        bw: f64,
        clock: Option<f64>,
        dur: f64,
        items: Vec<&'a BurstFeatures>,
    }
    let clock = |b: &BurstFeatures| match b.modulation {
        Modulation::Fsk => b.baud,
        Modulation::Ofdm => b.ofdm_symbol_us,
        Modulation::Chirp => b.chirp_rate_hz_s.map(f64::abs),
        Modulation::Other => None,
    };
    keep.sort_by(|a, b| a.bandwidth_hz.total_cmp(&b.bandwidth_hz));
    let mut clusters: Vec<Cluster> = Vec::new();
    for b in keep {
        let c = clock(b);
        let hit = clusters.iter_mut().find(|k| {
            k.m == b.modulation
                && (b.bandwidth_hz / k.bw).ln().abs() < 0.30
                && (b.duration_s / k.dur).ln().abs() < 0.50
                && match (c, k.clock) {
                    // FSK symbol-rate lines can land on a multiple or a
                    // fraction of the rate: those are one emitter.
                    (Some(x), Some(y)) if b.modulation == Modulation::Fsk => harmonic_ratio(x, y).abs() < 0.04,
                    // A chirp-rate line is a symbol wide; rates of
                    // neighbouring spreading factors differ by 2.
                    (Some(x), Some(y)) if b.modulation == Modulation::Chirp => (x / y).ln().abs() < 0.25,
                    (Some(x), Some(y)) => (x / y).ln().abs() < 0.04,
                    _ => true,
                }
        });
        match hit {
            Some(k) => {
                k.items.push(b);
                // Running medians would be exact; the mean of a tight
                // cluster is close enough to steer membership.
                let n = k.items.len() as f64;
                k.bw += (b.bandwidth_hz - k.bw) / n;
                k.dur += (b.duration_s - k.dur) / n;
                if k.clock.is_none() {
                    k.clock = c;
                }
            }
            None => clusters.push(Cluster { m: b.modulation, bw: b.bandwidth_hz, clock: c, dur: b.duration_s, items: vec![b] }),
        }
    }
    // In noise the modulation test misses on some bursts of an emitter and
    // leaves them as `Other`. Bursts of the same width and length as a
    // recognised cluster belong to it.
    for k in &mut clusters {
        k.bw = median(&mut k.items.iter().map(|x| x.bandwidth_hz).collect::<Vec<_>>()).unwrap_or(k.bw);
        k.dur = median(&mut k.items.iter().map(|x| x.duration_s).collect::<Vec<_>>()).unwrap_or(k.dur);
    }
    let mut i = 0;
    while i < clusters.len() {
        if clusters[i].m == Modulation::Other {
            let (bw, dur) = (clusters[i].bw, clusters[i].dur);
            let n_other = clusters[i].items.len();
            let home = clusters
                .iter()
                .position(|k| {
                    k.m != Modulation::Other
                        && 3 * k.items.len() >= n_other
                        && (bw / k.bw).ln().abs() < 0.20
                        && (dur / k.dur).ln().abs() < 0.20
                });
            if let Some(h) = home {
                let moved = clusters.remove(i);
                let h = if h > i { h - 1 } else { h };
                clusters[h].items.extend(moved.items);
                continue;
            }
        }
        i += 1;
    }
    let mut out: Vec<Emitter> = clusters
        .into_iter()
        .filter(|c| c.items.len() >= MIN_BURSTS)
        .map(|mut c| {
            c.items.sort_by(|a, b| a.t_start_s.total_cmp(&b.t_start_s));
            describe(c.m, &c.items, window_s)
        })
        .collect();
    out.sort_by(|a, b| (b.bursts as f64 * b.snr_db.max(1.0)).total_cmp(&(a.bursts as f64 * a.snr_db.max(1.0))));
    out
}

fn describe(m: Modulation, b: &[&BurstFeatures], window_s: f64) -> Emitter {
    let bw = med_of(b, |x| Some(x.bandwidth_hz)).unwrap_or(0.0);
    let starts: Vec<f64> = b.iter().map(|x| x.t_start_s).collect();
    let centres: Vec<f64> = b.iter().map(|x| x.center_offset_hz).collect();
    let (hops, step, offset) = raster(&centres, bw);
    let chirp = med_of(b, |x| x.chirp_rate_hz_s);
    let on: f64 = b.iter().map(|x| x.duration_s).sum();
    Emitter {
        modulation: m,
        bursts: b.len() as u32,
        bandwidth_hz: bw,
        burst_ms: med_of(b, |x| Some(x.duration_s * 1e3)).unwrap_or(0.0),
        period_ms: period(&starts).map(|p| p * 1e3),
        hops,
        span_hz: (
            centres.iter().copied().fold(f64::INFINITY, f64::min),
            centres.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        ),
        raster_step_hz: step,
        raster_offset_hz: offset,
        baud: if m == Modulation::Fsk { commonest(b) } else { None },
        freq_dev_hz: if m != Modulation::Ofdm && m != Modulation::Other {
            med_of(b, |x| Some(x.freq_dev_hz as f64))
        } else {
            None
        },
        chirp_rate_hz_s: chirp,
        spreading_factor: chirp.map(|k| (bw * bw / k.abs()).log2()),
        // Bursts the test missed on were merged in; the ones it read speak
        // for the emitter.
        ofdm_symbol_us: if m == Modulation::Ofdm { med_any(b, |x| x.ofdm_symbol_us) } else { med_of(b, |x| x.ofdm_symbol_us) },
        cp_corr: if m == Modulation::Ofdm {
            med_any(b, |x| x.cp_corr.map(f64::from))
        } else {
            med_of(b, |x| x.cp_corr.map(f64::from))
        },
        rise_us: med_of(b, |x| x.rise_us.map(f64::from)),
        snr_db: med_of(b, |x| Some(x.snr_db as f64)).unwrap_or(0.0),
        power_db: med_of(b, |x| Some(x.power_db as f64)).unwrap_or(0.0),
        duty: if window_s > 0.0 { (on / window_s).min(1.0) } else { 0.0 },
        first_s: starts[0],
        last_s: *starts.last().unwrap(),
    }
}

/// Frame period of sorted start times: the commonest gap, refined by a line
/// fit through the burst indices it implies. `None` when under 70 % of the
/// bursts sit within 3 % of a period of that grid.
pub fn period(starts: &[f64]) -> Option<f64> {
    if starts.len() < MIN_BURSTS {
        return None;
    }
    let gaps: Vec<f64> = starts.windows(2).map(|w| w[1] - w[0]).filter(|g| *g > 1e-5).collect();
    if gaps.len() < 3 {
        return None;
    }
    // Commonest gap: the gap with most others within 3 % of it; ties go to
    // the shortest, since missed bursts only make longer gaps.
    let mut sorted = gaps.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mut best = (0usize, 0.0f64);
    for &g in &sorted {
        let n = sorted.iter().filter(|x| (**x / g - 1.0).abs() < 0.03).count();
        if n > best.0 {
            best = (n, g);
        }
    }
    let p0 = best.1;
    if best.0 * 3 < gaps.len() {
        return None;
    }
    // Index each burst on the grid, fit t = a + n p by least squares.
    let t0 = starts[0];
    let mut idx = Vec::with_capacity(starts.len());
    let mut n_prev = 0f64;
    let mut t_prev = t0;
    let mut inliers = 0usize;
    for &t in starts {
        let steps = ((t - t_prev) / p0).round();
        let err = (t - t_prev) - steps * p0;
        if err.abs() < 0.03 * p0 * steps.max(1.0) {
            inliers += 1;
            n_prev += steps;
            t_prev = t;
            idx.push((n_prev, t));
        }
    }
    if inliers * 10 < starts.len() * 7 || idx.len() < MIN_BURSTS {
        return None;
    }
    let k = idx.len() as f64;
    let (sn, st) = idx.iter().fold((0.0, 0.0), |a, x| (a.0 + x.0, a.1 + x.1));
    let (mn, mt) = (sn / k, st / k);
    let (num, den) = idx.iter().fold((0.0, 0.0), |a, x| (a.0 + (x.0 - mn) * (x.1 - mt), a.1 + (x.0 - mn) * (x.0 - mn)));
    if den <= 0.0 {
        return None;
    }
    let p = num / den;
    if p.is_nan() || p <= 0.0 {
        return None;
    }
    // The gap test above follows a slowly changing spacing from burst to
    // burst; the bursts must also sit on the one grid that was fitted.
    let a = mt - mn * p;
    let on_grid = starts
        .iter()
        .filter(|&&t| {
            let n = ((t - a) / p).round();
            (t - a - n * p).abs() < 0.03 * p
        })
        .count();
    if on_grid * 10 < starts.len() * 7 {
        return None;
    }
    Some(p)
}

/// Distinct carriers, and the raster they sit on.
fn raster(centres: &[f64], bw: f64) -> (u32, Option<f64>, Option<f64>) {
    let q = (bw / 4.0).max(50_000.0);
    let mut slots: Vec<i64> = centres.iter().map(|c| (c / q).round() as i64).collect();
    slots.sort_unstable();
    slots.dedup();
    // Neighbouring slots are one carrier seen with a little error.
    let mut hops = 0u32;
    let mut last: Option<i64> = None;
    for s in slots {
        if last.map_or(true, |l| s - l > 1) {
            hops += 1;
        }
        last = Some(s);
    }
    if hops < 4 {
        return (hops, None, None);
    }
    // The coarsest step on which the centres agree in phase.
    for step in [5e6, 2e6, 1e6, 5e5, 2.5e5] {
        let (mut s, mut c) = (0f64, 0f64);
        for x in centres {
            let a = 2.0 * std::f64::consts::PI * (x / step);
            s += a.sin();
            c += a.cos();
        }
        let r = (s * s + c * c).sqrt() / centres.len() as f64;
        if r > 0.9 {
            let off = s.atan2(c) / (2.0 * std::f64::consts::PI) * step;
            // Carriers closer together than the step all land on one grid
            // point and agree in phase for free: the step must space them.
            let mut pos: Vec<i64> = centres.iter().map(|x| ((x - off) / step).round() as i64).collect();
            pos.sort_unstable();
            pos.dedup();
            if pos.len() < 3 {
                continue;
            }
            return (hops, Some(step), Some(off));
        }
    }
    (hops, None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn period_survives_missed_bursts() {
        let p = 0.009_000_5;
        let starts: Vec<f64> = (0..60).filter(|i| i % 7 != 3).map(|i| 0.01 + i as f64 * p).collect();
        let got = period(&starts).unwrap();
        assert!((got / p - 1.0).abs() < 1e-6, "{got}");
    }

    #[test]
    fn random_starts_have_no_period() {
        let mut s = 99u64;
        let mut t = 0.0;
        let starts: Vec<f64> = (0..80)
            .map(|_| {
                s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                t += 0.001 + (s >> 40) as f64 / (1u64 << 24) as f64 * 0.02;
                t
            })
            .collect();
        assert!(period(&starts).is_none());
    }

    #[test]
    fn two_spacings_are_not_one_period() {
        let mut t = 0.0;
        let starts: Vec<f64> = (0..41)
            .map(|i| {
                if i > 0 {
                    t += if i <= 20 { 0.010 } else { 0.0102 };
                }
                t
            })
            .collect();
        assert!(period(&starts).is_none());
    }

    #[test]
    fn raster_step_must_separate_the_carriers() {
        let centres: Vec<f64> = (0..40).map(|i| (i % 4) as f64 * 250e3).collect();
        let (hops, step, _) = raster(&centres, 100_000.0);
        assert_eq!(hops, 4);
        assert_eq!(step, Some(2.5e5));
    }

    #[test]
    fn raster_offset_is_recovered() {
        let centres: Vec<f64> = (0..30).map(|i| ((i * 7) % 40 - 20) as f64 * 1e6 + 23_000.0).collect();
        let (hops, step, off) = raster(&centres, 500_000.0);
        assert_eq!(hops, 30);
        assert_eq!(step, Some(5e6).filter(|_| false).or(Some(1e6)));
        assert!((off.unwrap() - 23_000.0).abs() < 100.0);
    }
}
