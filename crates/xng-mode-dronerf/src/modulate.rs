//! Synthetic emitters for loopback tests and the benchmark: FSK hoppers,
//! LoRa-style chirp hoppers and OFDM bursts, each with its own clock error,
//! carrier error and turn-on ramp, in white noise.

use num_complex::Complex;
use rustfft::FftPlanner;

#[derive(Debug, Clone)]
pub enum Waveform {
    /// 2-FSK with linear frequency transitions (GFSK-like).
    Fsk { baud: f64, deviation_hz: f64 },
    /// LoRa up-chirps with a random cyclic shift per symbol.
    Chirp { bandwidth_hz: f64, sf: u32 },
    /// QPSK on every subcarrier, cyclic prefix `cp` of the useful symbol.
    Ofdm { bandwidth_hz: f64, spacing_hz: f64, cp: f64 },
}

#[derive(Debug, Clone)]
pub struct SimEmitter {
    pub waveform: Waveform,
    pub burst_s: f64,
    pub period_s: f64,
    /// Carrier offsets from the capture centre, Hz, hopped in this order.
    pub channels: Vec<f64>,
    /// Peak amplitude (noise RMS is [`SimConfig::noise_rms`]).
    pub amplitude: f32,
    /// Error of the emitter's clock: scales symbol rate and frame rate.
    pub clock_ppm: f64,
    /// Carrier error added to every channel, Hz.
    pub carrier_error_hz: f64,
    /// 0 to 100 % raised-cosine turn-on (and turn-off) time, s.
    pub ramp_s: f64,
    pub start_s: f64,
}

impl SimEmitter {
    pub fn new(waveform: Waveform, burst_s: f64, period_s: f64, channels: Vec<f64>) -> Self {
        Self {
            waveform,
            burst_s,
            period_s,
            channels,
            amplitude: 0.1,
            clock_ppm: 0.0,
            carrier_error_hz: 0.0,
            ramp_s: 5e-6,
            start_s: 0.002,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SimConfig {
    pub sample_rate: f64,
    pub duration_s: f64,
    pub noise_rms: f32,
    pub seed: u64,
    pub emitters: Vec<SimEmitter>,
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn unit(&mut self) -> f32 {
        ((self.next() >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    }
    fn gauss(&mut self, sigma: f32) -> Complex<f32> {
        let r = (-2.0 * self.unit().ln()).sqrt() * sigma;
        let a = 2.0 * std::f32::consts::PI * self.unit();
        Complex::new(r * a.cos(), r * a.sin())
    }
}

/// `n_bursts` evenly spread carrier offsets, in a scrambled hop order.
pub fn hop_channels(count: usize, first_hz: f64, step_hz: f64) -> Vec<f64> {
    // A stride coprime with the count visits every channel once.
    let stride = (1..count).rev().find(|s| gcd(*s, count) == 1 && *s * 2 > count).unwrap_or(1);
    (0..count).map(|i| first_hz + ((i * stride) % count) as f64 * step_hz).collect()
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

pub fn generate(cfg: &SimConfig) -> Vec<Complex<f32>> {
    let fs = cfg.sample_rate;
    let n = (cfg.duration_s * fs) as usize;
    let mut rng = Rng(cfg.seed | 1);
    let sigma = cfg.noise_rms / std::f32::consts::SQRT_2;
    let mut out: Vec<Complex<f32>> = (0..n).map(|_| rng.gauss(sigma)).collect();
    for (ei, e) in cfg.emitters.iter().enumerate() {
        let mut rng = Rng(cfg.seed.wrapping_mul(31).wrapping_add(ei as u64 * 7919) | 1);
        let k = 1.0 + e.clock_ppm * 1e-6;
        let period = e.period_s / k;
        let burst = e.burst_s / k;
        // Without these the loop below would never end, or divide by zero.
        assert!(period.is_finite() && period > 0.0, "emitter {ei}: period must be positive");
        assert!(!e.channels.is_empty(), "emitter {ei}: needs at least one channel");
        let mut i = 0usize;
        loop {
            let t0 = e.start_s + i as f64 * period;
            if t0 + burst >= cfg.duration_s {
                break;
            }
            let carrier = e.channels[i % e.channels.len()] + e.carrier_error_hz;
            let len = (burst * fs) as usize;
            let base = baseband(&e.waveform, len, fs, k, &mut rng);
            let s0 = (t0 * fs) as usize;
            let ramp = (e.ramp_s * fs).max(1.0);
            // Fractional start so the frame clock is not quantised to samples.
            let frac = t0 * fs - s0 as f64;
            for (j, b) in base.iter().enumerate() {
                let edge = (j as f64).min((len - 1 - j) as f64);
                let w = if edge < ramp { 0.5 - 0.5 * (std::f64::consts::PI * edge / ramp).cos() } else { 1.0 };
                let ph = 2.0 * std::f64::consts::PI * carrier * ((j as f64 - frac) / fs + t0);
                let (s, c) = ph.sin_cos();
                if let Some(o) = out.get_mut(s0 + j) {
                    *o += *b * Complex::new(c as f32, s as f32) * (w as f32 * e.amplitude);
                }
            }
            i += 1;
        }
    }
    out
}

fn baseband(w: &Waveform, len: usize, fs: f64, clock: f64, rng: &mut Rng) -> Vec<Complex<f32>> {
    match *w {
        Waveform::Fsk { baud, deviation_hz } => {
            let sps = fs / (baud * clock);
            let nsym = (len as f64 / sps).ceil() as usize + 2;
            // Alternating preamble (a third of the burst), then random data.
            let bits: Vec<f64> = (0..nsym)
                .map(|i| if i < nsym / 3 { (i % 2) as f64 } else { (rng.next() >> 33 & 1) as f64 } * 2.0 - 1.0)
                .collect();
            let mut ph = 0f64;
            (0..len)
                .map(|j| {
                    // Linear transition over the middle half of a symbol.
                    let x = j as f64 / sps;
                    let s = x.floor() as usize;
                    let f = x - s as f64;
                    let (a, b) = (bits[s], bits[s + 1]);
                    let lvl = if f < 0.75 { a } else { a + (b - a) * (f - 0.75) / 0.5 };
                    let prev = if s > 0 { bits[s - 1] } else { a };
                    let lvl = if f < 0.25 { prev + (a - prev) * (f + 0.25) / 0.5 } else { lvl };
                    ph += 2.0 * std::f64::consts::PI * deviation_hz * lvl / fs;
                    let (sn, c) = ph.sin_cos();
                    Complex::new(c as f32, sn as f32)
                })
                .collect()
        }
        Waveform::Chirp { bandwidth_hz, sf } => {
            let bw = bandwidth_hz * clock;
            let tsym = (1u64 << sf) as f64 / bw;
            let rate = bw / tsym;
            let mut ph = 0f64;
            let mut shift = 0f64;
            let mut sym = usize::MAX;
            (0..len)
                .map(|j| {
                    let t = j as f64 / fs;
                    let s = (t / tsym) as usize;
                    if s != sym {
                        sym = s;
                        // Preamble symbols are unshifted.
                        shift = if s < 8 { 0.0 } else { (rng.next() >> 20) as f64 % (1u64 << sf) as f64 / (1u64 << sf) as f64 };
                    }
                    let f = -bw / 2.0 + (shift * bw + rate * (t - s as f64 * tsym)) % bw;
                    ph += 2.0 * std::f64::consts::PI * f / fs;
                    let (sn, c) = ph.sin_cos();
                    Complex::new(c as f32, sn as f32)
                })
                .collect()
        }
        Waveform::Ofdm { bandwidth_hz, spacing_hz, cp } => {
            let nfft = (fs / (spacing_hz * clock)).round() as usize;
            let carriers = ((bandwidth_hz / spacing_hz) as usize).min(nfft - 2);
            let ncp = (cp * nfft as f64).round() as usize;
            let ifft = FftPlanner::<f32>::new().plan_fft_inverse(nfft);
            let scale = 1.0 / (carriers as f32).sqrt();
            let mut out = Vec::with_capacity(len + nfft + ncp);
            let mut buf = vec![Complex::new(0.0, 0.0); nfft];
            while out.len() < len {
                buf.fill(Complex::new(0.0, 0.0));
                for c in 1..=carriers / 2 {
                    for idx in [c, nfft - c] {
                        let q = rng.next() >> 30;
                        buf[idx] = Complex::new(if q & 1 == 0 { 0.707 } else { -0.707 }, if q & 2 == 0 { 0.707 } else { -0.707 });
                    }
                }
                ifft.process(&mut buf);
                out.extend(buf[nfft - ncp..].iter().map(|v| v * scale));
                out.extend(buf.iter().map(|v| v * scale));
            }
            out.truncate(len);
            out
        }
    }
}
