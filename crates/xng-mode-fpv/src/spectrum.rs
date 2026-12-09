//! Averaged power spectrum of one dwell, the noise floor, and the wide
//! occupied regions in it.
//!
//! An analog VTX is a continuous FM carrier several megahertz wide, so the
//! detector looks for wide humps over the floor rather than for peaks. Each
//! hump comes back with what a power-only scanner cannot see: its width, how
//! flat it is, and how much of the dwell it was on the air (Wi-Fi is bursty,
//! a VTX never stops).

use num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

/// Coarse bands kept per FFT frame for the duty-cycle measurement.
const COARSE: usize = 64;

/// One occupied stretch of the spectrum.
#[derive(Debug, Clone)]
pub struct Region {
    /// Edges and power-weighted centre, Hz from the capture centre.
    pub lo_hz: f64,
    pub hi_hz: f64,
    pub centroid_hz: f64,
    /// Signal power in the region (noise removed), linear, per sample.
    pub power: f64,
    /// Signal power over the noise power in the region's own width, dB.
    pub snr_db: f32,
    /// Highest smoothed bin over the floor, dB.
    pub peak_db: f32,
    /// Spectral flatness of the region's middle 70 % (geometric over
    /// arithmetic mean): near 1 for OFDM's flat top, low for FM video.
    pub flatness: f32,
    /// Share of the region's power in its strongest 300 kHz: near 1 when a
    /// bare carrier dominates it.
    pub peak_fraction: f32,
    /// Fraction of the dwell's FFT frames in which the region was on.
    pub duty: f32,
    /// The region runs into the usable edge of the capture.
    pub clipped_lo: bool,
    pub clipped_hi: bool,
}

impl Region {
    pub fn bandwidth_hz(&self) -> f64 {
        self.hi_hz - self.lo_hz
    }
}

/// The spectrum of one dwell.
#[derive(Debug, Clone)]
pub struct Analysis {
    pub regions: Vec<Region>,
    /// Noise floor used, linear power per FFT bin.
    pub floor: f64,
    /// The floor measured in this dwell alone (before the tracker).
    pub local_floor: f64,
    /// Total power per sample over the dwell.
    pub total_power: f64,
    /// Power-weighted centre of everything in the usable span, Hz.
    pub centroid_hz: f64,
    pub frames: usize,
}

/// Welch accumulator: Hann-windowed FFT frames, no overlap.
pub struct Psd {
    n: usize,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    /// Window power, for normalizing to power per sample.
    wnorm: f64,
    buf: Vec<Complex<f32>>,
    fill: usize,
    acc: Vec<f64>,
    frames: usize,
    /// `frames × COARSE` band powers, for duty.
    coarse: Vec<f32>,
    sample_rate: f64,
    stride: usize,
    seen: usize,
}

impl Psd {
    pub fn new(sample_rate: f64) -> Self {
        // About 5 kHz per bin, between 1024 and 8192 points.
        let n = ((sample_rate / 5_000.0) as usize).next_power_of_two().clamp(1024, 8192);
        let window: Vec<f32> = (0..n)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos())
            .collect();
        let wnorm = window.iter().map(|w| (*w as f64) * (*w as f64)).sum::<f64>();
        Self {
            n,
            fft: FftPlanner::new().plan_fft_forward(n),
            window,
            wnorm,
            buf: vec![Complex::new(0.0, 0.0); n],
            fill: 0,
            acc: vec![0.0; n],
            frames: 0,
            coarse: Vec::new(),
            sample_rate,
            // About 1200 frames a second, whatever the rate.
            stride: ((sample_rate / n as f64 / 1200.0).round() as usize).max(1),
            seen: 0,
        }
    }

    pub fn bins(&self) -> usize {
        self.n
    }

    pub fn frames(&self) -> usize {
        self.frames
    }

    pub fn reset(&mut self) {
        self.fill = 0;
        self.frames = 0;
        self.acc.iter_mut().for_each(|a| *a = 0.0);
        self.coarse.clear();
    }

    pub fn push(&mut self, iq: &[Complex<f32>]) {
        let mut rest = iq;
        while !rest.is_empty() {
            let take = (self.n - self.fill).min(rest.len());
            // Frames that will not be transformed are only counted.
            let wanted = (self.seen + 1) % self.stride == 0;
            if wanted {
                for (k, s) in rest[..take].iter().enumerate() {
                    self.buf[self.fill + k] = *s * self.window[self.fill + k];
                }
            }
            self.fill += take;
            rest = &rest[take..];
            if self.fill == self.n {
                self.fill = 0;
                // One frame in `stride` is transformed: the spectrum of a
                // dwell needs tens of frames, not every sample.
                self.seen += 1;
                if self.seen % self.stride != 0 {
                    continue;
                }
                self.fft.process(&mut self.buf);
                self.frames += 1;
                let per = self.n / COARSE;
                let half = self.n / 2;
                let scale = 1.0 / self.wnorm;
                let start = self.coarse.len();
                self.coarse.resize(start + COARSE, 0.0);
                // Bin order after the shift: most negative frequency first.
                for i in 0..self.n {
                    let p = self.buf[(i + half) % self.n].norm_sqr() as f64 * scale;
                    self.acc[i] += p;
                    self.coarse[start + i / per] += p as f32;
                }
            }
        }
    }

    fn bin_hz(&self) -> f64 {
        self.sample_rate / self.n as f64
    }

    fn freq_of(&self, bin: f64) -> f64 {
        (bin - self.n as f64 / 2.0) * self.bin_hz()
    }

    /// Mean power per bin (linear), most negative frequency first. Summed
    /// over all bins it is the mean power per sample.
    pub fn mean(&self) -> Vec<f64> {
        let k = self.frames.max(1) as f64;
        self.acc.iter().map(|a| a / k / self.n as f64).collect()
    }

    /// Find the wide regions of this dwell. `tracked_floor` is the lowest
    /// floor seen lately (per bin); a dwell filled edge to edge by one
    /// transmitter has no floor of its own.
    pub fn analyze(&self, threshold_db: f32, min_width_hz: f64, tracked_floor: Option<f64>) -> Analysis {
        let n = self.n;
        let mut p = self.mean();
        // The LO spike of a direct-conversion radio: replace the bins around
        // DC with their neighbours.
        let dc = n / 2;
        let w = ((20_000.0 / self.bin_hz()).ceil() as usize).clamp(1, n / 64);
        let side = (p[dc - 2 * w..dc - w].iter().sum::<f64>() + p[dc + w + 1..dc + 2 * w + 1].iter().sum::<f64>())
            / (2 * w) as f64;
        for b in p.iter_mut().take(dc + w + 1).skip(dc - w) {
            *b = b.min(side);
        }
        // Usable span: the outer 6 % each side is the anti-alias roll-off.
        let guard = (n as f64 * 0.06) as usize;
        let (u0, u1) = (guard, n - guard);
        let total_power: f64 = p.iter().sum();

        // Floor: a low percentile of the usable bins. With K averaged frames
        // a bin is a mean of K exponentials, so the 20th percentile sits a
        // little under the mean; the correction is small and ignored.
        let mut sorted: Vec<f64> = p[u0..u1].to_vec();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let local_floor = sorted[sorted.len() / 5].max(1e-30);
        let floor = match tracked_floor {
            // Trust the dwell unless it reads well above what the band has
            // shown before (then something is filling it).
            Some(t) if local_floor > t * 2.0 => t * 2.0,
            _ => local_floor,
        };

        // Smooth to about 300 kHz.
        let sm = ((300_000.0 / self.bin_hz()) as usize).max(1) | 1;
        let mut smooth = vec![0.0f64; n];
        let mut run = 0.0;
        let h = sm / 2;
        for i in 0..n + h {
            if i < n {
                run += p[i];
            }
            if i >= sm {
                run -= p[i - sm];
            }
            if i >= h {
                let c = i - h;
                let cnt = (c + h + 1).min(n) - c.saturating_sub(h);
                smooth[c] = run / cnt as f64;
            }
        }

        let thr = floor * 10f64.powf(threshold_db as f64 / 10.0);
        let gap_bins = (1_500_000.0 / self.bin_hz()) as usize;
        let mut spans: Vec<(usize, usize)> = Vec::new();
        let mut i = u0;
        while i < u1 {
            if smooth[i] > thr {
                let s = i;
                while i < u1 && smooth[i] > thr {
                    i += 1;
                }
                match spans.last_mut() {
                    Some(last) if s - last.1 <= gap_bins => last.1 = i,
                    _ => spans.push((s, i)),
                }
            } else {
                i += 1;
            }
        }

        let per = n / COARSE;
        let mut regions = Vec::new();
        for (s, e) in spans {
            let width = (e - s) as f64 * self.bin_hz();
            if width < min_width_hz {
                continue;
            }
            let noise = floor * (e - s) as f64;
            let sum: f64 = p[s..e].iter().sum();
            let power = (sum - noise).max(0.0);
            if power <= 0.0 {
                continue;
            }
            let mut m1 = 0.0;
            for (k, v) in p[s..e].iter().enumerate() {
                m1 += (v - floor).max(0.0) * (s + k) as f64;
            }
            let m0: f64 = p[s..e].iter().map(|v| (v - floor).max(0.0)).sum();
            let centroid_bin = if m0 > 0.0 { m1 / m0 + 0.5 } else { (s + e) as f64 / 2.0 };
            let peak = smooth[s..e].iter().cloned().fold(0.0, f64::max);
            // Flatness of the middle 70 %.
            let trim = (e - s) * 15 / 100;
            let core = &smooth[s + trim..e - trim];
            let am = core.iter().sum::<f64>() / core.len().max(1) as f64;
            let gm = (core.iter().map(|v| v.max(1e-30).ln()).sum::<f64>() / core.len().max(1) as f64).exp();
            // Duty: frames in which the region's coarse bands hold at least
            // a quarter of their mean signal power over the floor.
            let (c0, c1) = (s / per, e.div_ceil(per).min(COARSE));
            // `coarse` holds unnormalized frame sums: n times the per-bin mean.
            let cnoise = floor * self.n as f64 * ((c1 - c0) * per) as f64;
            let csig: f64 = p[c0 * per..c1 * per].iter().sum::<f64>() * self.n as f64 - cnoise;
            let mut on = 0usize;
            for f in 0..self.frames {
                let row = &self.coarse[f * COARSE..(f + 1) * COARSE];
                let v: f64 = row[c0..c1].iter().map(|x| *x as f64).sum();
                if v - cnoise > 0.25 * csig {
                    on += 1;
                }
            }
            regions.push(Region {
                lo_hz: self.freq_of(s as f64),
                hi_hz: self.freq_of(e as f64),
                centroid_hz: self.freq_of(centroid_bin),
                power,
                snr_db: (10.0 * (power / noise).log10()) as f32,
                peak_db: (10.0 * (peak / floor).log10()) as f32,
                flatness: (gm / am.max(1e-30)) as f32,
                peak_fraction: (((peak - floor) * sm as f64 / power).clamp(0.0, 1.0)) as f32,
                duty: on as f32 / self.frames.max(1) as f32,
                clipped_lo: s <= u0 + 1,
                clipped_hi: e >= u1 - 1,
            });
        }

        let mut m0 = 0.0;
        let mut m1 = 0.0;
        for (k, v) in p[u0..u1].iter().enumerate() {
            m0 += v;
            m1 += v * (u0 + k) as f64;
        }
        Analysis {
            regions,
            floor,
            local_floor,
            total_power,
            centroid_hz: self.freq_of(m1 / m0.max(1e-30) + 0.5),
            frames: self.frames,
        }
    }

    /// Mean power (linear, per sample) within `half_width_hz` of `offset_hz`.
    pub fn band_power(&self, offset_hz: f64, half_width_hz: f64) -> Option<f64> {
        let n = self.n as f64;
        let lo = ((offset_hz - half_width_hz) / self.bin_hz() + n / 2.0).floor();
        let hi = ((offset_hz + half_width_hz) / self.bin_hz() + n / 2.0).ceil();
        let guard = n * 0.06;
        if lo < guard - 1.0 || hi > n - guard + 1.0 || self.frames == 0 {
            return None;
        }
        let k = self.frames as f64 * n;
        Some(self.acc[lo as usize..hi as usize].iter().sum::<f64>() / k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, seed: u64) -> Vec<Complex<f32>> {
        let mut s = seed;
        let mut next = move || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((s >> 33) as f64 / (1u64 << 31) as f64) as f32
        };
        (0..n)
            .map(|_| {
                let (u1, u2) = (next().max(1e-9), next());
                let r = (-u1.ln()).sqrt();
                Complex::new(r * (2.0 * std::f32::consts::PI * u2).cos(), r * (2.0 * std::f32::consts::PI * u2).sin())
            })
            .collect()
    }

    #[test]
    fn noise_has_no_regions_and_unit_power() {
        let mut psd = Psd::new(20e6);
        psd.push(&noise(800_000, 1));
        let a = psd.analyze(5.0, 1.5e6, None);
        assert!(a.regions.is_empty(), "{:?}", a.regions);
        assert!((a.total_power - 1.0).abs() < 0.05, "power {}", a.total_power);
        let per_bin = 1.0 / psd.bins() as f64;
        assert!((a.floor / per_bin - 1.0).abs() < 0.2, "floor {} vs {}", a.floor, per_bin);
    }

    #[test]
    fn a_wide_carrier_is_one_region() {
        // Noise plus a 4 MHz wide chirping carrier 20 dB up at +3 MHz.
        let fs = 20e6;
        let mut x = noise(800_000, 2);
        let mut ph = 0.0f64;
        for (i, s) in x.iter_mut().enumerate() {
            let f = 3e6 + 2e6 * (2.0 * std::f64::consts::PI * 15_000.0 * i as f64 / fs).sin();
            ph += 2.0 * std::f64::consts::PI * f / fs;
            *s += Complex::new(ph.cos() as f32, ph.sin() as f32) * 10.0;
        }
        let mut psd = Psd::new(fs);
        psd.push(&x);
        let a = psd.analyze(5.0, 1.5e6, None);
        assert_eq!(a.regions.len(), 1, "{:?}", a.regions);
        let r = &a.regions[0];
        assert!((r.centroid_hz - 3e6).abs() < 0.3e6, "centroid {}", r.centroid_hz);
        assert!(r.bandwidth_hz() > 3.5e6 && r.bandwidth_hz() < 6e6, "bw {}", r.bandwidth_hz());
        assert!(r.duty > 0.95);
        assert!((10.0 * (r.power / 100.0).log10()).abs() < 1.0, "power {}", r.power);
    }
}
