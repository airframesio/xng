//! Per-type narrowband front ends for the sonde types other than RS41.
//!
//! A frequency discriminator stops working once the noise in its input
//! bandwidth is about as strong as the signal (the FM threshold). The
//! shared 96 kS/s channel is 24 kHz wide so that M10/M20 (9.6 kBd) fit,
//! which puts most types 5 to 10 dB above that threshold before a bit is
//! lost. Each type therefore gets its own channel filter, as narrow as its
//! signal, and a detector matched to its tones and symbol rate:
//!
//! 1. [`CarrierTracker`] finds the sonde's carrier in an averaged spectrum
//!    (midway between the two strongest tone peaks above the noise floor;
//!    every type is a 2-FSK signal with its tones either side of the
//!    carrier) and follows it, so the narrow filters stay on
//!    the signal when the sonde or the receiver drifts.
//! 2. The channel is mixed down by that estimate once.
//! 3. [`Fir`] filters low-pass and decimate: once to 48 kS/s for all, then
//!    per type to its own bandwidth and a few samples per symbol.
//! 4. [`ToneDetector`] correlates each symbol with both tones (iMet-4,
//!    whose data are audio tones on the FM carrier, uses [`FmDemod`]).

use num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use std::f64::consts::TAU;
use std::sync::Arc;

/// Spectrum size: 1920 points = 50 Hz bins at 96 kS/s.
const FFT_N: usize = 1920;
/// Spectrum averaging per block (20 ms): about 1 s of memory.
const SPEC_ALPHA: f32 = 0.02;
/// Carrier search half-width (Hz): inside the shared channel filter.
const SEARCH_HZ: f64 = 10_000.0;
/// Excess power (over the median bin) a signal must reach, in all, to move
/// the estimate: this many times the floor of one bin.
const MIN_EXCESS_BINS: f32 = 6.0;
/// The tone search runs every this many blocks (100 ms).
const SEARCH_EVERY: u32 = 5;
/// Bins under this many times the floor count as noise.
const FLOOR_FACTOR: f32 = 1.5;
/// Spectrum smoothing half-width for the tone search.
const SMOOTH_HZ: f64 = 150.0;
/// Closest two tones can be (twice the smallest deviation, MTS01 ~ 550 Hz).
const MIN_SPLIT_HZ: f64 = 700.0;
/// The weaker tone must reach this fraction of the stronger.
const SECOND_TONE: f32 = 0.08;
/// Estimate smoothing per block.
const TRACK_ALPHA: f64 = 0.5;
/// A weaker tone this many times the noise floor (smoothed excess) is a
/// signal beyond doubt: an estimate that far from the current one is taken
/// at once. Before a sonde starts sending (MTS01 sends a burst every two
/// seconds) the tracker can sit on a noise peak kHz away; noise never comes
/// near this.
const SNAP_FLOOR: f32 = 10.0;
/// ... when it differs by more than this.
const SNAP_HZ: f64 = 300.0;
/// The first lock needs the weaker tone this far above the floor: noise
/// alone stays under 1, a sonde at its decoding threshold is 2.5 or more.
/// Unlocked, the channel stays at 0 Hz, where a channel is normally put.
const LOCK_FLOOR: f32 = 2.0;
/// ... and two searches in a row within this of each other: the first
/// search after a burst starts still averages what came before (on the
/// MTS01 sample it lands 300 Hz off), and locking there would mix the
/// first frame down wrong.
const LOCK_AGREE_HZ: f64 = 150.0;

/// Carrier estimate from the averaged spectrum.
pub struct CarrierTracker {
    rate: f64,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    block: Vec<Complex<f32>>,
    spectrum: Vec<f32>,
    blocks: u32,
    carrier_hz: f64,
    locked: bool,
    /// Unlocked: the last locked-strength estimate, waiting for a second.
    lock_candidate: Option<f64>,
    search_hz: f64,
    min_split_hz: f64,
}

impl CarrierTracker {
    pub fn new(rate: f64) -> Self {
        Self::with_search(rate, SEARCH_HZ, MIN_SPLIT_HZ)
    }

    /// A tracker that looks for the carrier up to `search_hz` either side
    /// of the channel center, for signals whose tones are at least
    /// `min_split_hz` apart (wider channels and deviations).
    pub fn with_search(rate: f64, search_hz: f64, min_split_hz: f64) -> Self {
        let n = ((FFT_N as f64) * rate / 96_000.0).round() as usize;
        let fft = FftPlanner::new().plan_fft_forward(n);
        let window = (0..n)
            .map(|i| (0.5 - 0.5 * (TAU * i as f64 / n as f64).cos()) as f32)
            .collect();
        Self {
            rate,
            fft,
            window,
            block: Vec::with_capacity(n),
            spectrum: vec![0.0; n],
            blocks: 0,
            carrier_hz: 0.0,
            locked: false,
            lock_candidate: None,
            search_hz,
            min_split_hz,
        }
    }

    /// Carrier estimate (Hz from the channel center).
    pub fn carrier_hz(&self) -> f64 {
        self.carrier_hz
    }

    /// Whether a signal has been seen.
    pub fn locked(&self) -> bool {
        self.locked
    }

    /// Add a sample; true when the estimate may have changed.
    pub fn push(&mut self, x: Complex<f32>) -> bool {
        self.block.push(x);
        if self.block.len() == self.window.len() {
            self.update();
            return true;
        }
        false
    }

    fn update(&mut self) {
        let n = self.window.len();
        for (v, w) in self.block.iter_mut().zip(&self.window) {
            *v *= *w;
        }
        self.fft.process(&mut self.block);
        let alpha = if self.blocks < 10 { 0.3 } else { SPEC_ALPHA };
        for (s, v) in self.spectrum.iter_mut().zip(&self.block) {
            *s += alpha * (v.norm_sqr() - *s);
        }
        self.block.clear();
        self.blocks += 1;
        if self.blocks < 5 || !self.blocks.is_multiple_of(SEARCH_EVERY) {
            return;
        }

        let bin_hz = self.rate / n as f64;
        let half = ((self.search_hz / bin_hz) as i64).min(n as i64 / 2 - 1);
        let bins: Vec<(f64, f32)> = (-half..=half)
            .map(|k| {
                let i = k.rem_euclid(n as i64) as usize;
                (k as f64 * bin_hz, self.spectrum[i])
            })
            .collect();
        let mut sorted: Vec<f32> = bins.iter().map(|b| b.1).collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let floor = sorted[sorted.len() / 2].max(1e-20);
        let excess: Vec<f32> = bins
            .iter()
            .map(|&(_, s)| (s - FLOOR_FACTOR * floor).max(0.0))
            .collect();
        let total: f32 = excess.iter().sum();
        if total < MIN_EXCESS_BINS * floor {
            return;
        }
        // The carrier is midway between the two tones, not at the spectrum's
        // centroid: data with long runs of one tone (MTS01 padding) weights
        // the tones unequally. Find the strongest peak of the smoothed
        // spectrum, then the strongest one at least MIN_SPLIT_HZ away from
        // it; with no second tone strong enough, keep the estimate.
        let len = excess.len();
        let w = ((SMOOTH_HZ / bin_hz) as usize).max(1);
        let smooth: Vec<f32> = (0..len)
            .map(|i| {
                let lo = i.saturating_sub(w);
                let hi = (i + w + 1).min(len);
                excess[lo..hi].iter().sum::<f32>() / (hi - lo) as f32
            })
            .collect();
        let argmax = |skip: &dyn Fn(usize) -> bool| {
            (0..len)
                .filter(|&i| !skip(i))
                .max_by(|&a, &b| smooth[a].total_cmp(&smooth[b]))
        };
        let Some(p1) = argmax(&|_| false) else { return };
        let split = (self.min_split_hz / bin_hz) as usize;
        let Some(p2) = argmax(&|i: usize| i.abs_diff(p1) < split) else {
            return;
        };
        if smooth[p2] < SECOND_TONE * smooth[p1] {
            return;
        }
        // Each peak refined by a parabola through its neighbors.
        let refine = |i: usize| -> f64 {
            if i == 0 || i + 1 >= len {
                return bins[i].0;
            }
            let (l, c, r) = (smooth[i - 1], smooth[i], smooth[i + 1]);
            let d = l - 2.0 * c + r;
            let f = if d < 0.0 {
                (0.5 * (l - r) / d).clamp(-0.5, 0.5)
            } else {
                0.0
            };
            bins[i].0 + f as f64 * bin_hz
        };
        let est = 0.5 * (refine(p1) + refine(p2));
        if !self.locked {
            if smooth[p2] < LOCK_FLOOR * floor {
                self.lock_candidate = None;
                return;
            }
            let agrees = self
                .lock_candidate
                .is_some_and(|c| (c - est).abs() <= LOCK_AGREE_HZ);
            if !agrees {
                self.lock_candidate = Some(est);
                return;
            }
        }
        let snap = smooth[p2] >= SNAP_FLOOR * floor && (est - self.carrier_hz).abs() > SNAP_HZ;
        if self.locked && !snap {
            self.carrier_hz += TRACK_ALPHA * (est - self.carrier_hz);
        } else {
            self.carrier_hz = est;
            self.locked = true;
        }
    }
}

/// Complex low-pass filter and decimator (windowed sinc, real taps).
pub struct Fir {
    taps: Vec<f32>,
    dec: usize,
    /// Doubled ring: the last `taps.len()` samples are always contiguous.
    ring: Vec<Complex<f32>>,
    pos: usize,
    phase: usize,
    out_rate: f64,
}

impl Fir {
    /// `rate` in, low-pass at `cutoff_hz` (one-sided, flat to there), keep
    /// every `dec`-th sample.
    pub fn new(rate: f64, cutoff_hz: f64, dec: usize) -> Self {
        // Transition band half the cutoff wide; Blackman window.
        let trans = (cutoff_hz * 0.5).max(500.0);
        let ntaps = (((5.5 * rate / trans) as usize) | 1).clamp(15, 511);
        let fc = (cutoff_hz + trans / 2.0) / rate;
        let m = (ntaps - 1) as f64 / 2.0;
        let mut taps: Vec<f32> = (0..ntaps)
            .map(|i| {
                let t = i as f64 - m;
                let sinc = if t == 0.0 {
                    2.0 * fc
                } else {
                    (TAU * fc * t).sin() / (std::f64::consts::PI * t)
                };
                let x = TAU * i as f64 / (ntaps - 1) as f64;
                let w = 0.42 - 0.5 * x.cos() + 0.08 * (2.0 * x).cos();
                (sinc * w) as f32
            })
            .collect();
        let g: f32 = taps.iter().sum();
        for t in &mut taps {
            *t /= g;
        }
        Self {
            ring: vec![Complex::new(0.0, 0.0); 2 * ntaps],
            taps,
            dec: dec.max(1),
            pos: 0,
            phase: 0,
            out_rate: rate / dec.max(1) as f64,
        }
    }

    /// Output sample rate.
    pub fn rate(&self) -> f64 {
        self.out_rate
    }

    /// Filter and decimate `input`, appending to `out`.
    pub fn process(&mut self, input: &[Complex<f32>], out: &mut Vec<Complex<f32>>) {
        let n = self.taps.len();
        for &x in input {
            self.ring[self.pos] = x;
            self.ring[self.pos + n] = x;
            self.pos += 1;
            if self.pos == n {
                self.pos = 0;
            }
            self.phase += 1;
            if self.phase < self.dec {
                continue;
            }
            self.phase = 0;
            let w = &self.ring[self.pos..self.pos + n];
            let mut acc = Complex::new(0f32, 0f32);
            for (v, t) in w.iter().zip(&self.taps) {
                acc += v * *t;
            }
            out.push(acc);
        }
    }
}

/// FM discriminator with slow residual-carrier removal (for iMet-4, whose
/// data is audio tones on the FM carrier).
pub struct FmDemod {
    prev: Complex<f32>,
    offset: f32,
    alpha: f32,
}

impl FmDemod {
    pub fn new(rate: f64) -> Self {
        Self {
            prev: Complex::new(0.0, 0.0),
            offset: 0.0,
            // About 20 ms, as the shared discriminator.
            alpha: (48.0 / rate) as f32,
        }
    }

    /// Append one frequency sample (radians/sample) per input sample.
    pub fn process(&mut self, input: &[Complex<f32>], out: &mut Vec<f32>) {
        for &x in input {
            let f = (x * self.prev.conj()).arg();
            self.prev = x;
            self.offset += self.alpha * (f - self.offset);
            out.push(f - self.offset);
        }
    }
}

/// Non-coherent two-tone detector: correlates the filtered channel with
/// each tone over one symbol and outputs the difference of the two
/// magnitudes, sample by sample. Unlike a discriminator it does not break
/// down when the noise in the filter's bandwidth approaches the signal:
/// each symbol's energy is collected over the whole symbol first.
pub struct ToneDetector {
    /// Doubled ring of the last symbol's samples.
    ring: Vec<Complex<f32>>,
    pos: usize,
    /// High tone reference over one symbol (the low tone is its conjugate).
    tone: Vec<Complex<f32>>,
}

impl ToneDetector {
    /// Input at `rate` (filtered, carrier at 0 Hz); tones at +/- `dev_hz`;
    /// one symbol at `baud`.
    pub fn new(rate: f64, dev_hz: f64, baud: f64) -> Self {
        let len = ((rate / baud).round() as usize).max(2);
        let tone = (0..len)
            .map(|k| Complex::from_polar(1.0, (-TAU * dev_hz * k as f64 / rate) as f32))
            .collect();
        Self {
            ring: vec![Complex::new(0.0, 0.0); 2 * len],
            pos: 0,
            tone,
        }
    }

    /// Append one soft value (positive = high tone) per input sample: the
    /// high tone's magnitude over the last symbol minus the low tone's.
    pub fn process(&mut self, input: &[Complex<f32>], out: &mut Vec<f32>) {
        let len = self.tone.len();
        for &x in input {
            self.ring[self.pos] = x;
            self.ring[self.pos + len] = x;
            self.pos += 1;
            if self.pos == len {
                self.pos = 0;
            }
            let w = &self.ring[self.pos..self.pos + len];
            let (mut hi, mut lo) = (Complex::new(0f32, 0f32), Complex::new(0f32, 0f32));
            for (v, t) in w.iter().zip(&self.tone) {
                hi += v * t;
                lo += v * t.conj();
            }
            out.push(hi.norm() - lo.norm());
        }
    }
}

/// [`ToneDetector`] for tones that wander: each side correlates with
/// several frequencies and keeps the strongest. LMS6-1680's tones move
/// over 20 kHz (they sag toward the carrier during runs of one bit), more
/// than one symbol's correlator tolerates. Each correlation is a sliding
/// sum, so the cost does not grow with the symbol length.
pub struct ToneBank {
    len: usize,
    pos: usize,
    /// Per frequency: rotation per sample, current phasor, the last
    /// symbol's rotated samples (high and low tone) and their sums.
    step: Vec<Complex<f64>>,
    phasor: Vec<Complex<f64>>,
    hi_ring: Vec<Vec<Complex<f64>>>,
    lo_ring: Vec<Vec<Complex<f64>>>,
    hi: Vec<Complex<f64>>,
    lo: Vec<Complex<f64>>,
    /// Samples since the sums were last added up afresh.
    since: usize,
}

/// The sliding sums are added up afresh this often (rounding drift).
const BANK_REFRESH: usize = 1 << 14;

impl ToneBank {
    pub fn new(rate: f64, devs_hz: &[f64], baud: f64) -> Self {
        let len = ((rate / baud).round() as usize).max(2);
        let n = devs_hz.len();
        let zero = Complex::new(0.0, 0.0);
        Self {
            len,
            pos: 0,
            step: devs_hz
                .iter()
                .map(|&dev| Complex::from_polar(1.0, -TAU * dev / rate))
                .collect(),
            phasor: vec![Complex::new(1.0, 0.0); n],
            hi_ring: vec![vec![zero; len]; n],
            lo_ring: vec![vec![zero; len]; n],
            hi: vec![zero; n],
            lo: vec![zero; n],
            since: 0,
        }
    }

    /// As [`ToneDetector::process`], each side its strongest frequency.
    pub fn process(&mut self, input: &[Complex<f32>], out: &mut Vec<f32>) {
        for &x in input {
            let x = Complex::new(x.re as f64, x.im as f64);
            let (mut hi, mut lo) = (0f64, 0f64);
            for f in 0..self.step.len() {
                let p = self.phasor[f];
                let (h, l) = (x * p, x * p.conj());
                self.hi[f] += h - self.hi_ring[f][self.pos];
                self.lo[f] += l - self.lo_ring[f][self.pos];
                self.hi_ring[f][self.pos] = h;
                self.lo_ring[f][self.pos] = l;
                self.phasor[f] = p * self.step[f];
                hi = hi.max(self.hi[f].norm_sqr());
                lo = lo.max(self.lo[f].norm_sqr());
            }
            self.pos += 1;
            if self.pos == self.len {
                self.pos = 0;
            }
            self.since += 1;
            if self.since == BANK_REFRESH {
                self.since = 0;
                for f in 0..self.step.len() {
                    let p = self.phasor[f];
                    self.phasor[f] = p / p.norm();
                    self.hi[f] = self.hi_ring[f].iter().sum();
                    self.lo[f] = self.lo_ring[f].iter().sum();
                }
            }
            out.push((hi.sqrt() - lo.sqrt()) as f32);
        }
    }
}

/// Mixes the channel by the tracked carrier.
pub struct Mixer {
    rate: f64,
    rot: Complex<f64>,
    hz: f64,
    step: Complex<f64>,
    count: u32,
}

impl Mixer {
    pub fn new(rate: f64) -> Self {
        Self {
            rate,
            rot: Complex::new(1.0, 0.0),
            hz: 0.0,
            step: Complex::new(1.0, 0.0),
            count: 0,
        }
    }

    pub fn set(&mut self, hz: f64) {
        if (hz - self.hz).abs() > 0.5 {
            self.hz = hz;
            self.step = Complex::from_polar(1.0, -TAU * hz / self.rate);
        }
    }

    pub fn mix(&mut self, x: Complex<f32>) -> Complex<f32> {
        let y = Complex::new(x.re as f64, x.im as f64) * self.rot;
        self.rot *= self.step;
        self.count += 1;
        if self.count == 1024 {
            self.count = 0;
            self.rot /= self.rot.norm();
        }
        Complex::new(y.re as f32, y.im as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fsk(rate: f64, carrier: f64, dev: f64, baud: f64, n: usize) -> Vec<Complex<f32>> {
        let mut ph = 0f64;
        let mut s = 12345u32;
        let spb = rate / baud;
        let mut bit = 1.0;
        (0..n)
            .map(|i| {
                if i % spb as usize == 0 {
                    s = s.wrapping_mul(1103515245).wrapping_add(12345);
                    bit = if (s >> 16) & 1 == 1 { 1.0 } else { -1.0 };
                }
                ph += TAU * (carrier + bit * dev) / rate;
                Complex::from_polar(1.0, ph as f32)
            })
            .collect()
    }

    #[test]
    fn tracker_finds_an_offset_carrier() {
        let mut t = CarrierTracker::new(96_000.0);
        for x in fsk(96_000.0, 3_150.0, 2_000.0, 2_500.0, 96_000) {
            t.push(x);
        }
        assert!(t.locked());
        assert!(
            (t.carrier_hz() - 3_150.0).abs() < 150.0,
            "{}",
            t.carrier_hz()
        );
    }

    #[test]
    fn filter_passes_the_tones_and_decimates() {
        let x = fsk(96_000.0, 0.0, 2_000.0, 2_500.0, 9_600);
        let mut fir = Fir::new(96_000.0, 3_500.0, 4);
        let mut y = Vec::new();
        fir.process(&x, &mut y);
        assert_eq!(y.len(), 2_400);
        assert_eq!(fir.rate(), 24_000.0);
        let mut f = Vec::new();
        FmDemod::new(24_000.0).process(&y, &mut f);
        // Typical frequency about the deviation, in radians at 24 kS/s.
        let want = (TAU * 2_000.0 / 24_000.0) as f32;
        let mut mag: Vec<f32> = f[200..].iter().map(|v| v.abs()).collect();
        mag.sort_by(|a, b| a.total_cmp(b));
        let typical = mag[mag.len() / 2];
        assert!((typical - want).abs() < 0.25 * want, "{typical} vs {want}");
    }

    #[test]
    fn tone_bank_follows_a_wandering_tone() {
        // Tones that sag from 60 to 44 kHz within a run, as LMS6-1680's do.
        let rate = 192_000.0;
        let baud = 9_616.0;
        let sps = rate / baud;
        let bits = [1, 1, 1, 1, 0, 0, 0, 0, 1, 0, 1, 1, 0, 0, 0, 1];
        let (mut phase, mut iq) = (0f64, Vec::new());
        let mut run = 0usize;
        let mut prev = -1;
        for (n, &b) in bits.iter().enumerate() {
            run = if b == prev { run + 1 } else { 0 };
            prev = b;
            let dev = 60_000.0 - 4_000.0 * run.min(4) as f64;
            let f = if b == 1 { dev } else { -dev };
            let end = ((n + 1) as f64 * sps).round() as usize;
            while iq.len() < end {
                phase += TAU * f / rate;
                iq.push(Complex::from_polar(1.0f32, phase as f32));
            }
        }
        let devs = [42_000.0, 48_000.0, 54_000.0, 60_000.0];
        let mut bank = ToneBank::new(rate, &devs, baud);
        let mut out = Vec::new();
        bank.process(&iq, &mut out);
        for (n, &b) in bits.iter().enumerate() {
            // The window covers exactly bit n at its last sample.
            let v = out[((n + 1) as f64 * sps).round() as usize - 1];
            assert_eq!(v > 0.0, b == 1, "bit {n}: {v}");
        }
    }

    #[test]
    fn tone_detector_tells_the_tones_apart() {
        let rate = 96_000.0;
        let tone = |hz: f64| -> Vec<Complex<f32>> {
            (0..9_600)
                .map(|i| Complex::from_polar(1.0, (TAU * hz * i as f64 / rate) as f32))
                .collect()
        };
        for (hz, sign) in [(2_500.0, 1.0f32), (-2_500.0, -1.0)] {
            let mut d = ToneDetector::new(rate, 2_500.0, 4_800.0);
            let mut out = Vec::new();
            d.process(&tone(hz), &mut out);
            assert_eq!(out.len(), 9_600);
            assert!(out[1_000..].iter().all(|&v| v * sign > 0.5), "{hz} Hz");
        }
    }
}
