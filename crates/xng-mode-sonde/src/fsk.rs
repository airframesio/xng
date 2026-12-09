//! Shared 2-FSK front end for the sonde types other than RS41.
//!
//! Every radiosonde in the 400-406 MHz band is a 2-FSK transmitter, so one
//! frequency discriminator serves them all: [`Discriminator`] turns channel IQ
//! into an instantaneous-frequency stream (with the residual carrier offset
//! removed), and one [`SymbolSlicer`] per symbol rate integrates that stream
//! over each symbol and returns a soft value (positive = high tone). Each type
//! then finds its own sync word in the soft symbols and applies its own line
//! coding (NRZ, Manchester, ...).

use num_complex::Complex;

/// Carrier-offset (discriminator DC) tracking factor.
const FREQ_ALPHA: f32 = 0.0005;
/// Channel power smoothing for the level estimate.
const LEVEL_ALPHA: f32 = 0.005;

/// Per-sample FM discriminator with slow DC removal.
pub struct Discriminator {
    prev: Complex<f32>,
    offset: f32,
    level: f32,
}

impl Discriminator {
    pub fn new() -> Self {
        Self {
            prev: Complex::new(0.0, 0.0),
            offset: 0.0,
            level: 0.0,
        }
    }

    /// Replace `out` with one frequency sample (radians/sample, DC removed)
    /// per input sample.
    pub fn process(&mut self, input: &[Complex<f32>], out: &mut Vec<f32>) {
        self.run(input, out);
    }

    fn run(&mut self, input: &[Complex<f32>], out: &mut Vec<f32>) {
        out.clear();
        out.reserve(input.len());
        for &x in input {
            self.level += LEVEL_ALPHA * (x.norm_sqr() - self.level);
            let f = (x * self.prev.conj()).arg();
            self.prev = x;
            self.offset += FREQ_ALPHA * (f - self.offset);
            out.push(f - self.offset);
        }
    }

    /// Smoothed channel power in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }
}

impl Default for Discriminator {
    fn default() -> Self {
        Self::new()
    }
}

/// Integrate-and-dump symbol slicer with zero-crossing timing recovery.
pub struct SymbolSlicer {
    sps: f64,
    timing: f64,
    acc: f32,
    prev: f32,
    gain: f64,
}

impl SymbolSlicer {
    /// `sample_rate` / `baud` samples per symbol (non-integer is fine).
    pub fn new(sample_rate: f64, baud: f64) -> Self {
        Self {
            sps: sample_rate / baud,
            timing: 0.0,
            acc: 0.0,
            prev: 0.0,
            gain: 0.02,
        }
    }

    /// Samples per symbol.
    pub fn sps(&self) -> f64 {
        self.sps
    }

    /// Feed discriminator samples; append one soft symbol per symbol period.
    pub fn process(&mut self, freq: &[f32], out: &mut Vec<f32>) {
        let sps = self.sps;
        for &f in freq {
            // Tone changes cross zero on symbol boundaries: pull the timing
            // phase toward 0 (mod sps) at each crossing.
            if f != 0.0 && self.prev != 0.0 && (f < 0.0) != (self.prev < 0.0) {
                let mut err = self.timing;
                if err > sps / 2.0 {
                    err -= sps;
                }
                self.timing -= self.gain * err;
            }
            self.prev = f;
            self.acc += f;
            self.timing += 1.0;
            if self.timing >= sps {
                self.timing -= sps;
                out.push(self.acc / sps as f32);
                self.acc = 0.0;
            }
        }
    }
}

/// Bit slicer for raw (uncentered) discriminator output: zero-crossing
/// timing, each bit the mean over a centered part of its period, centered
/// between slowly decaying peak trackers of the two tones.
///
/// For signals that idle on one tone or send mostly one bit value (WxR-301D
/// frames are mostly zero bytes, CF-06 idles on its low tone), where a
/// running mean of the frequency (as [`Discriminator`] removes) drifts
/// toward that tone.
pub struct CenteredSlicer {
    sps: f64,
    /// Part of each bit integrated, starting this far into it.
    from: f64,
    to: f64,
    timing: f64,
    prev: f32,
    acc: f32,
    n: u32,
    gain: f64,
    hi: f32,
    lo: f32,
}

/// Per-bit decay of the tone peak trackers toward each other.
const PEAK_DECAY: f32 = 0.0005;

impl CenteredSlicer {
    /// `window`: the centered fraction of each bit to integrate (1 = all).
    pub fn new(sample_rate: f64, baud: f64, window: f64) -> Self {
        let sps = sample_rate / baud;
        let w = window.clamp(0.05, 1.0);
        Self {
            sps,
            from: (0.5 - w / 2.0) * sps,
            to: (0.5 + w / 2.0) * sps,
            timing: 0.0,
            prev: 0.0,
            acc: 0.0,
            n: 0,
            gain: 0.05,
            hi: 0.0,
            lo: 0.0,
        }
    }

    /// Midpoint of the two tones as tracked so far (radians/sample).
    pub fn center(&self) -> f32 {
        0.5 * (self.hi + self.lo)
    }

    /// Feed raw discriminator samples; appends one soft bit per bit period
    /// (positive = high tone).
    pub fn process(&mut self, freq: &[f32], out: &mut Vec<f32>) {
        let sps = self.sps;
        for &raw in freq {
            let f = raw - 0.5 * (self.hi + self.lo);
            if f != 0.0 && self.prev != 0.0 && (f < 0.0) != (self.prev < 0.0) {
                let mut err = self.timing;
                if err > sps / 2.0 {
                    err -= sps;
                }
                self.timing -= self.gain * err;
            }
            self.prev = f;
            if self.timing >= self.from && self.timing < self.to {
                self.acc += f;
                self.n += 1;
            }
            self.timing += 1.0;
            if self.timing >= sps {
                self.timing -= sps;
                let v = if self.n > 0 {
                    self.acc / self.n as f32
                } else {
                    0.0
                };
                out.push(v);
                // Track the tones on the uncentered bit value.
                let u = v + 0.5 * (self.hi + self.lo);
                let span = self.hi - self.lo;
                self.hi = u.max(self.hi - PEAK_DECAY * span);
                self.lo = u.min(self.lo + PEAK_DECAY * span);
                self.acc = 0.0;
                self.n = 0;
            }
        }
    }
}

/// Raw FM discriminator (radians/sample, nothing removed).
#[derive(Default)]
pub struct RawDiscriminator {
    prev: Complex<f32>,
}

impl RawDiscriminator {
    /// Replace `out` with one frequency sample per input sample.
    pub fn process(&mut self, input: &[Complex<f32>], out: &mut Vec<f32>) {
        out.clear();
        out.reserve(input.len());
        for &x in input {
            out.push((x * self.prev.conj()).arg());
            self.prev = x;
        }
    }
}

impl SymbolSlicer {
    /// For a sliding one-symbol correlator (such as
    /// [`ToneDetector`](crate::narrow::ToneDetector)): same timing
    /// recovery, but each symbol is the correlator's output half a symbol
    /// after the zero crossing, where its window covers exactly that symbol,
    /// instead of an average that spreads over the neighbours.
    pub fn process_peak(&mut self, corr: &[f32], out: &mut Vec<f32>) {
        let sps = self.sps;
        let half = sps / 2.0;
        for &f in corr {
            if f != 0.0 && self.prev != 0.0 && (f < 0.0) != (self.prev < 0.0) {
                let mut err = self.timing;
                if err > half {
                    err -= sps;
                }
                self.timing -= self.gain * err;
            }
            self.prev = f;
            let before = self.timing;
            self.timing += 1.0;
            // Interpolate between this sample and the last at the midpoint.
            if before < half && self.timing >= half {
                let a = ((half - before) as f32).clamp(0.0, 1.0);
                out.push(self.acc + a * (f - self.acc));
            }
            self.acc = f;
            if self.timing >= sps {
                self.timing -= sps;
            }
        }
    }
}

/// Count of sign mismatches between soft symbols and a 0/1 pattern.
pub fn hamming_to_pattern(soft: &[f32], pattern: &[u8], inverted: bool) -> u32 {
    soft.iter()
        .zip(pattern)
        .filter(|(s, &p)| ((**s >= 0.0) ^ inverted) != (p == 1))
        .count() as u32
}

/// Parse a pattern written as "0101..." into bits.
pub fn bits_from_str(s: &str) -> Vec<u8> {
    s.bytes()
        .filter(|b| *b == b'0' || *b == b'1')
        .map(|b| b - b'0')
        .collect()
}
