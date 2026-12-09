//! Narrowband AM carrier detector.
//!
//! An AM transmission keeps a steady carrier for its whole length, and that
//! carrier is a single spectral line: measured in a ~31 Hz FFT bin it stands
//! far higher above the noise than the channel's power does over the full
//! 8 kHz filter (about 24 dB of processing gain), and it does not dip between
//! words the way the voice does. So a weak call whose channel power barely
//! clears the noise, and swings with every syllable, still shows a carrier
//! that is clearly present from key-up to key-down.
//!
//! Every 10 ms block the detector takes a windowed FFT of the last 32 ms of
//! channel IQ, smooths each bin's power over a few frames and finds the
//! strongest bin inside the filter passband. That bin is compared with
//!
//! - the median bin of the passband (the noise right now; voice sidebands
//!   lift it a little, which only makes the test stricter), and
//! - the bin's own background, which follows it up slowly (60 s) and down
//!   quickly, so a birdie or a stuck carrier at a fixed frequency fades out
//!   the way the power squelch lets a stuck carrier close.
//!
//! A carrier is reported only when that ratio clears the threshold and the
//! peak stays on the same frequency (within two bins) from frame to frame:
//! the noise's strongest bin jumps around the passband, a transmitter's does
//! not. The background starts at the passband median, so a call already on
//! the air when the receiver starts is still seen as a carrier.

use std::sync::Arc;

use num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use crate::CHANNEL_RATE;

/// FFT length at the 16 kHz channel rate: 32 ms, 31.25 Hz bins.
const N: usize = 512;
/// Weight of the newest frame in the per-bin power average when the bin
/// rises, and when it falls (falls are followed quickly, so key-down is
/// seen within a frame or two instead of after a long decay).
const SMOOTH: f32 = 0.35;
const SMOOTH_DOWN: f32 = 0.7;
/// Per-bin background: rate toward a lower value, per frame.
const BG_DOWN: f32 = 0.25;
/// Ratio of the peak to the noise (dB) needed to count as a carrier.
pub const ON_DB: f32 = 11.0;
/// Once a carrier is present it is kept down to this ratio (dB).
pub const OFF_DB: f32 = 8.0;
/// The newest frame alone must still show the peak this far over the noise
/// (dB), so key-down is seen at once instead of after the average decays.
const INSTANT_DB: f32 = 3.0;
/// Most the peak may move between frames and still be the same carrier.
const MAX_STEP_BINS: usize = 2;
/// Stay this far inside the filter edge when looking for the carrier (Hz).
const EDGE_MARGIN_HZ: f64 = 400.0;

/// What one block's look at the spectrum found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CarrierReading {
    pub present: bool,
    /// Peak over the noise reference (dB).
    pub snr_db: f32,
    /// Carrier offset from the channel center (Hz).
    pub offset_hz: f32,
}

pub struct CarrierDetector {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    ring: Vec<Complex<f32>>,
    head: usize,
    filled: usize,
    buf: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    avg: Vec<f32>,
    inst: Vec<f32>,
    bg: Vec<f32>,
    started: bool,
    /// FFT bins searched (indices into the unshifted FFT output).
    bins: Vec<usize>,
    sorted: Vec<f32>,
    prev_peak: Option<usize>,
    present: bool,
}

impl CarrierDetector {
    /// `half_bw_hz` is the one-sided passband of the channel filter.
    pub fn new(half_bw_hz: f64) -> Self {
        let fft = FftPlanner::new().plan_fft_forward(N);
        let window = (0..N)
            .map(|i| {
                let x = std::f32::consts::TAU * i as f32 / N as f32;
                0.5 - 0.5 * x.cos()
            })
            .collect();
        let bin_hz = CHANNEL_RATE / N as f64;
        let reach = ((half_bw_hz - EDGE_MARGIN_HZ).max(bin_hz * 4.0) / bin_hz).floor() as i64;
        let reach = reach.min(N as i64 / 2 - 1);
        let bins = (-reach..=reach).map(|k| k.rem_euclid(N as i64) as usize).collect::<Vec<_>>();
        let scratch = vec![Complex::new(0.0, 0.0); fft.get_inplace_scratch_len()];
        Self {
            fft,
            window,
            ring: vec![Complex::new(0.0, 0.0); N],
            head: 0,
            filled: 0,
            buf: vec![Complex::new(0.0, 0.0); N],
            scratch,
            avg: vec![0.0; N],
            inst: vec![0.0; N],
            bg: vec![0.0; N],
            started: false,
            sorted: Vec::with_capacity(bins.len()),
            bins,
            prev_peak: None,
            present: false,
        }
    }

    /// Forget everything (a scanning receiver retuned).
    pub fn reset(&mut self) {
        self.filled = 0;
        self.started = false;
        self.prev_peak = None;
        self.present = false;
    }

    pub fn is_present(&self) -> bool {
        self.present
    }

    /// Feed one block of channel IQ; returns the reading for the window
    /// ending with it (`None` until the first window is full).
    pub fn push(&mut self, block: &[Complex<f32>]) -> Option<CarrierReading> {
        for &x in block {
            self.ring[self.head] = x;
            self.head = (self.head + 1) % N;
        }
        self.filled = (self.filled + block.len()).min(N);
        if self.filled < N {
            return None;
        }
        for i in 0..N {
            self.buf[i] = self.ring[(self.head + i) % N] * self.window[i];
        }
        self.fft.process_with_scratch(&mut self.buf, &mut self.scratch);
        for &k in &self.bins {
            let p = self.buf[k].norm_sqr();
            self.inst[k] = p;
            let a = self.avg[k];
            // A drop of 10 dB or more in one frame is key-down (or a noise
            // bin's dip): start over from it instead of decaying.
            self.avg[k] = if !self.started || p < 0.1 * a {
                p
            } else if p < a {
                a + SMOOTH_DOWN * (p - a)
            } else {
                a + SMOOTH * (p - a)
            };
        }
        self.sorted.clear();
        self.sorted.extend(self.bins.iter().map(|&k| self.avg[k]));
        let mid = self.sorted.len() / 2;
        let median = *self.sorted.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1;
        let median = median.max(1e-30);
        let median_db = 10.0 * median.log10();
        if !self.started {
            for &k in &self.bins {
                self.bg[k] = median_db;
            }
            self.started = true;
        }

        let (mut best, mut snr_db) = (self.bins[0], f32::NEG_INFINITY);
        // Backgrounds (dB): down quickly, up over a minute (100 frames a
        // second), like the power squelch's floor.
        let up = 1.0 - (-0.01f32 / 60.0).exp();
        for &k in &self.bins {
            let a = 10.0 * self.avg[k].max(1e-30).log10();
            let r = a - median_db.max(self.bg[k]);
            if r > snr_db {
                snr_db = r;
                best = k;
            }
            let b = &mut self.bg[k];
            *b += if a < *b { BG_DOWN } else { up } * (a - *b);
        }

        let instant_db = 10.0 * self.inst[best].max(1e-30).log10() - median_db.max(self.bg[best]);
        let steady = self.prev_peak.is_some_and(|p| bin_distance(p, best) <= MAX_STEP_BINS);
        self.prev_peak = Some(best);
        let need = if self.present { OFF_DB } else { ON_DB };
        self.present = steady && snr_db >= need && instant_db >= INSTANT_DB;
        let signed = if best > N / 2 { best as i64 - N as i64 } else { best as i64 };
        Some(CarrierReading {
            present: self.present,
            snr_db,
            offset_hz: (signed as f64 * CHANNEL_RATE / N as f64) as f32,
        })
    }
}

fn bin_distance(a: usize, b: usize) -> usize {
    let d = a.abs_diff(b);
    d.min(N - d)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lcg(u64);
    impl Lcg {
        fn gauss(&mut self) -> f32 {
            let mut u = || {
                self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                ((self.0 >> 11) as f64 / (1u64 << 53) as f64).max(1e-12)
            };
            let (a, b) = (u(), u());
            ((-2.0 * a.ln()).sqrt() * (std::f64::consts::TAU * b).cos()) as f32
        }
    }

    fn noise(rng: &mut Lcg, n: usize, sigma: f32) -> Vec<Complex<f32>> {
        (0..n).map(|_| Complex::new(rng.gauss() * sigma, rng.gauss() * sigma)).collect()
    }

    #[test]
    fn noise_alone_is_never_a_carrier() {
        let mut d = CarrierDetector::new(4_000.0);
        let mut rng = Lcg(7);
        let mut hits = 0;
        for _ in 0..6_000 {
            let b = noise(&mut rng, 160, 1.0);
            if d.push(&b).is_some_and(|r| r.present) {
                hits += 1;
            }
        }
        // A minute of noise: at most a stray frame, never a run.
        assert!(hits <= 3, "{hits}");
    }

    #[test]
    fn weak_carrier_is_found_and_offset_measured() {
        // Carrier 3 dB below the noise power in the whole channel.
        let mut d = CarrierDetector::new(4_000.0);
        let mut rng = Lcg(3);
        let amp = (0.5f32).sqrt() * 2f32.sqrt();
        let mut phase = 0.0f32;
        let mut present = 0;
        let mut last = None;
        for i in 0..300 {
            let mut b = noise(&mut rng, 160, 1.0);
            if i >= 100 {
                for x in b.iter_mut() {
                    phase += std::f32::consts::TAU * 1_200.0 / 16_000.0;
                    *x += Complex::from_polar(amp, phase);
                }
            }
            if let Some(r) = d.push(&b) {
                if i >= 110 && r.present {
                    present += 1;
                }
                last = Some(r);
            }
        }
        assert!(present >= 185, "{present}");
        assert!((last.unwrap().offset_hz - 1_200.0).abs() < 40.0);
    }

    #[test]
    fn carrier_on_the_air_at_start_is_seen() {
        let mut d = CarrierDetector::new(4_000.0);
        let mut rng = Lcg(5);
        let mut phase = 0.0f32;
        let mut seen = false;
        for _ in 0..30 {
            let mut b = noise(&mut rng, 160, 1.0);
            for x in b.iter_mut() {
                phase += std::f32::consts::TAU * -500.0 / 16_000.0;
                *x += Complex::from_polar(4.0, phase);
            }
            seen |= d.push(&b).is_some_and(|r| r.present);
        }
        assert!(seen);
    }

    #[test]
    fn birdie_fades_out() {
        // A fixed tone that never stops stops counting within a few minutes,
        // like a stuck carrier in the power squelch.
        let mut d = CarrierDetector::new(4_000.0);
        let mut rng = Lcg(9);
        let mut phase = 0.0f32;
        let mut last = true;
        for _ in 0..(100 * 240) {
            let mut b = noise(&mut rng, 160, 1.0);
            for x in b.iter_mut() {
                phase += std::f32::consts::TAU * 2_000.0 / 16_000.0;
                *x += Complex::from_polar(1.0, phase);
            }
            if let Some(r) = d.push(&b) {
                last = r.present;
            }
        }
        assert!(!last);
    }
}
