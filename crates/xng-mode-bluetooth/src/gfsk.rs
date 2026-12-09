//! Shared GFSK front end for the 1 Msym/s Bluetooth physical layers
//! (LE 1M: modulation index 0.5; BR: 0.28–0.35; both Gaussian BT = 0.5).
//!
//! The detector is a one-symbol differential phase detector:
//! `m[n] = arg(x[n] · conj(x[n − sps]))` is the phase the carrier turned
//! through over the last symbol period. With no carrier offset a one turns
//! it by `+hπ` and a zero by `−hπ`; a carrier offset adds a constant. The
//! soft values are kept for every sample so a packet searcher can pick the
//! best sampling phase after the fact instead of running a timing loop:
//! Bluetooth packets are short (≤ 3 ms) against a ±50 ppm symbol clock, so
//! one fixed phase per packet is enough.

use num_complex::Complex;
use xng_dsp::fir::{lowpass_taps, Fir};

/// Symbol rate of LE 1M and BR (symbols per second).
pub const SYMBOL_RATE: f64 = 1_000_000.0;

/// Block length (samples) of the noise-floor tracker.
const NOISE_BLOCK: usize = 512;
/// Blocks remembered by the noise-floor tracker.
const NOISE_BLOCKS: usize = 96;

/// Channel-select filter + differential detector + sample history.
pub struct Front {
    sps: usize,
    fir: Fir,
    filtered: Vec<Complex<f32>>,
    /// The last `sps` filtered samples (delay line for the detector).
    delay: Vec<Complex<f32>>,
    delay_pos: usize,
    /// Soft symbol values, one per sample; `mf[0]` is absolute index `base`.
    mf: Vec<f32>,
    /// Instantaneous power, parallel to `mf`.
    pw: Vec<f32>,
    base: u64,
    /// Smoothed channel power (for the level meter).
    level: f32,
    block_acc: f32,
    block_n: usize,
    blocks: [f32; NOISE_BLOCKS],
    block_pos: usize,
    blocks_filled: usize,
}

impl Front {
    /// `sps` samples per symbol (≥ 2); `cutoff_hz` is the one-sided width
    /// of the channel-select filter.
    pub fn new(sps: usize, cutoff_hz: f64) -> Self {
        assert!(sps >= 2, "at least two samples per symbol");
        let rate = sps as f64 * SYMBOL_RATE;
        let taps = lowpass_taps((cutoff_hz / rate).min(0.45), 8 * sps + 1);
        Self {
            sps,
            fir: Fir::new(taps),
            filtered: Vec::new(),
            delay: vec![Complex::new(0.0, 0.0); sps],
            delay_pos: 0,
            mf: Vec::new(),
            pw: Vec::new(),
            base: 0,
            level: 0.0,
            block_acc: 0.0,
            block_n: 0,
            blocks: [0.0; NOISE_BLOCKS],
            block_pos: 0,
            blocks_filled: 0,
        }
    }

    pub fn sps(&self) -> usize {
        self.sps
    }

    /// Filter and detect a block of channel-rate IQ, appending to history.
    pub fn push(&mut self, iq: &[Complex<f32>]) {
        self.filtered.clear();
        self.fir.process(iq, &mut self.filtered);
        self.mf.reserve(self.filtered.len());
        self.pw.reserve(self.filtered.len());
        for &x in &self.filtered {
            let old = self.delay[self.delay_pos];
            self.delay[self.delay_pos] = x;
            self.delay_pos = (self.delay_pos + 1) % self.sps;
            let p = x.norm_sqr();
            self.mf.push((x * old.conj()).arg());
            self.pw.push(p);
            self.level += 0.001 * (p - self.level);
            self.block_acc += p;
            self.block_n += 1;
            if self.block_n == NOISE_BLOCK {
                self.blocks[self.block_pos] = self.block_acc / NOISE_BLOCK as f32;
                self.block_pos = (self.block_pos + 1) % NOISE_BLOCKS;
                self.blocks_filled = (self.blocks_filled + 1).min(NOISE_BLOCKS);
                self.block_acc = 0.0;
                self.block_n = 0;
            }
        }
    }

    /// Absolute index of the first sample still in history.
    pub fn base(&self) -> u64 {
        self.base
    }

    /// One past the absolute index of the newest sample.
    pub fn end(&self) -> u64 {
        self.base + self.mf.len() as u64
    }

    /// Soft value at absolute index `n` (must be within history).
    #[inline]
    pub fn mf(&self, n: u64) -> f32 {
        self.mf[(n - self.base) as usize]
    }

    /// Soft values from absolute index `from` to the end of history.
    #[inline]
    pub fn mf_from(&self, from: u64) -> &[f32] {
        &self.mf[(from - self.base) as usize..]
    }

    /// Mean power over absolute indexes `[from, to)`, clamped to history.
    pub fn mean_power(&self, from: u64, to: u64) -> f32 {
        let a = from.max(self.base) - self.base;
        let b = (to.min(self.end()) - self.base).max(a);
        let s = &self.pw[a as usize..b as usize];
        if s.is_empty() { 0.0 } else { s.iter().sum::<f32>() / s.len() as f32 }
    }

    /// Instantaneous power at absolute index `n`.
    #[inline]
    pub fn power(&self, n: u64) -> f32 {
        self.pw[(n - self.base) as usize]
    }

    /// Drop history before absolute index `keep_from`.
    pub fn trim(&mut self, keep_from: u64) {
        let drop = keep_from.saturating_sub(self.base).min(self.mf.len() as u64) as usize;
        // Compact only once a worthwhile amount has accumulated.
        if drop >= 16_384 || (drop > 0 && drop == self.mf.len()) {
            self.mf.drain(..drop);
            self.pw.drain(..drop);
            self.base += drop as u64;
        }
    }

    /// Smoothed channel power in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }

    /// Noise-floor estimate (linear power): the quietest recent block.
    /// `None` until a few blocks have been seen.
    pub fn noise_power(&self) -> Option<f32> {
        if self.blocks_filled < 4 {
            return None;
        }
        self.blocks[..self.blocks_filled].iter().copied().reduce(f32::min)
    }
}

/// Convert a soft-value offset (radians per symbol) to a carrier offset in Hz.
pub fn offset_hz(radians_per_symbol: f32) -> f32 {
    radians_per_symbol / std::f32::consts::TAU * SYMBOL_RATE as f32
}

pub fn dbfs(power: f32) -> f32 {
    10.0 * power.max(1e-12).log10()
}

/// GFSK modulator (Gaussian BT = 0.5) for loopback tests and corpus
/// generation: `bits` in transmit order to complex baseband at
/// `sps` samples per symbol, with `h` the modulation index. A one is a
/// positive frequency deviation. The burst has `sps * 4` samples of ramp
/// padding on both sides.
pub fn modulate(bits: &[u8], sps: usize, h: f64, amplitude: f32) -> Vec<Complex<f32>> {
    // Gaussian pulse: B·T = 0.5, truncated to ±1.5 symbols.
    let bt = 0.5f64;
    let sigma = (2f64.ln()).sqrt() / (2.0 * std::f64::consts::PI * bt); // in symbols
    let half = (3 * sps) / 2;
    let g: Vec<f64> = (0..=2 * half)
        .map(|i| {
            let t = (i as f64 - half as f64) / sps as f64;
            (-t * t / (2.0 * sigma * sigma)).exp()
        })
        .collect();
    let gsum: f64 = g.iter().sum();
    let pad = 4 * sps;
    // NRZ at sample rate.
    let mut nrz = vec![0f64; bits.len() * sps + 2 * half];
    for (i, &b) in bits.iter().enumerate() {
        for k in 0..sps {
            nrz[half + i * sps + k] = if b != 0 { 1.0 } else { -1.0 };
        }
    }
    let n = bits.len() * sps;
    let mut out = Vec::with_capacity(n + 2 * pad);
    let mut phase = 0f64;
    let step = std::f64::consts::PI * h / sps as f64;
    let total = n + 2 * pad;
    for i in 0..total {
        // Shaped frequency for burst sample (i - pad); zero outside.
        let f = if i >= pad && i < pad + n {
            let c = i - pad;
            let mut acc = 0.0;
            for (k, &gk) in g.iter().enumerate() {
                acc += gk * nrz[c + k];
            }
            acc / gsum
        } else {
            0.0
        };
        phase += step * f;
        // Raised-cosine power ramp over the padding.
        let ramp = if i < pad {
            0.5 - 0.5 * (std::f64::consts::PI * i as f64 / pad as f64).cos()
        } else if i >= pad + n {
            0.5 + 0.5 * (std::f64::consts::PI * (i - pad - n) as f64 / pad as f64).cos()
        } else {
            1.0
        };
        let a = amplitude as f64 * ramp;
        out.push(Complex::new((a * phase.cos()) as f32, (a * phase.sin()) as f32));
    }
    out
}

/// Deterministic test impairments: carrier offset and white Gaussian noise.
pub mod testing {
    use num_complex::Complex;

    /// Small xorshift generator so tests need no extra dependency.
    pub struct Rng(pub u64);

    impl Rng {
        pub fn next_u64(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        pub fn uniform(&mut self) -> f32 {
            ((self.next_u64() >> 40) as f32 + 0.5) / (1u64 << 24) as f32
        }

        /// Standard normal by Box–Muller.
        pub fn normal(&mut self) -> f32 {
            let (u1, u2) = (self.uniform(), self.uniform());
            (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
        }
    }

    /// Rotate `iq` by a carrier offset of `hz` at `rate` samples/s.
    pub fn shift(iq: &mut [Complex<f32>], hz: f64, rate: f64) {
        let w = std::f64::consts::TAU * hz / rate;
        for (i, x) in iq.iter_mut().enumerate() {
            let (s, c) = (w * i as f64).sin_cos();
            *x *= Complex::new(c as f32, s as f32);
        }
    }

    /// Add complex noise of total power `power` per sample.
    pub fn add_noise(iq: &mut [Complex<f32>], power: f32, rng: &mut Rng) {
        let s = (power / 2.0).sqrt();
        for x in iq.iter_mut() {
            *x += Complex::new(s * rng.normal(), s * rng.normal());
        }
    }

    /// `n` samples of noise only.
    pub fn noise(n: usize, power: f32, rng: &mut Rng) -> Vec<Complex<f32>> {
        let mut v = vec![Complex::new(0.0, 0.0); n];
        add_noise(&mut v, power, rng);
        v
    }
}
