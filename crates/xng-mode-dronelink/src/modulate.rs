//! Synthetic drone link signals for loopback tests and the benchmark.
//!
//! Each generator produces the on-air *shape* of a link (bandwidth, burst
//! length, timing, hopping, OFDM numerology) with random payload: what a
//! receiver that cannot decrypt the link sees. A [`Scene`] places bursts on
//! a timeline and renders any stretch of it with noise, so long captures
//! never have to sit in memory.

use num_complex::Complex;
use rustfft::FftPlanner;

/// Deterministic xorshift generator (no `rand` dependency).
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// Uniform in [0, 1).
    pub fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.uniform() * n as f64) as usize % n.max(1)
    }
    /// Complex Gaussian with unit total variance.
    pub fn gauss(&mut self) -> Complex<f32> {
        let u = self.uniform().max(1e-12);
        let v = self.uniform();
        let r = (-u.ln()).sqrt();
        let a = 2.0 * std::f64::consts::PI * v;
        Complex::new((r * a.cos()) as f32, (r * a.sin()) as f32)
    }
}

/// Scale a burst to a mean power of `power` (linear, 1.0 = full scale).
fn set_power(x: &mut [Complex<f32>], power: f64) {
    let p: f64 = x.iter().map(|s| s.norm_sqr() as f64).sum::<f64>() / x.len().max(1) as f64;
    if p > 0.0 {
        let g = (power / p).sqrt() as f32;
        x.iter_mut().for_each(|s| *s *= g);
    }
}

/// An OFDM burst at the capture rate.
///
/// `spacing_hz` is the subcarrier spacing, `cp_fraction` the cyclic prefix
/// as a share of the useful symbol (LTE normal: 0.07, 802.11: 0.25).
/// Subcarriers that fall outside the capture are left out, as a receiver
/// narrower than the signal would see it.
#[allow(clippy::too_many_arguments)]
pub fn ofdm_burst(
    rate: f64,
    offset_hz: f64,
    bandwidth_hz: f64,
    spacing_hz: f64,
    cp_fraction: f64,
    duration_s: f64,
    power: f64,
    rng: &mut Rng,
) -> Vec<Complex<f32>> {
    // Build at a native rate that is a power-of-two multiple of the
    // spacing and at least 1.5 times the capture rate, then interpolate.
    let nfft = ((rate.max(bandwidth_hz) * 1.5 / spacing_hz).ceil() as usize).next_power_of_two();
    let native = nfft as f64 * spacing_hz;
    let cp = (cp_fraction * nfft as f64).round() as usize;
    let sym = nfft + cp;
    let nsym = ((duration_s * native) / sym as f64).ceil().max(1.0) as usize;
    let half_used = (bandwidth_hz / spacing_hz / 2.0).floor() as i64;
    let fft = FftPlanner::<f32>::new().plan_fft_inverse(nfft);
    let mut out_native: Vec<Complex<f32>> = Vec::with_capacity(nsym * sym);
    let mut buf = vec![Complex::new(0.0f32, 0.0); nfft];
    for _ in 0..nsym {
        buf.iter_mut().for_each(|b| *b = Complex::new(0.0, 0.0));
        for k in -half_used..=half_used {
            if k == 0 {
                continue;
            }
            let f = offset_hz + k as f64 * spacing_hz;
            if f.abs() > rate * 0.49 {
                continue;
            }
            let q = rng.next_u64();
            let v = Complex::new(
                if q & 1 == 0 { 1.0 } else { -1.0 },
                if q & 2 == 0 { 1.0 } else { -1.0 },
            );
            buf[k.rem_euclid(nfft as i64) as usize] = v;
        }
        fft.process(&mut buf);
        out_native.extend_from_slice(&buf[nfft - cp..]);
        out_native.extend_from_slice(&buf);
    }
    let n_out = (duration_s * rate).round() as usize;
    let mut out = resample(&out_native, native, rate, n_out);
    let step = 2.0 * std::f64::consts::PI * offset_hz / rate;
    for (i, s) in out.iter_mut().enumerate() {
        let ph = step * i as f64;
        *s *= Complex::new(ph.cos() as f32, ph.sin() as f32);
    }
    set_power(&mut out, power);
    out
}

/// Windowed-sinc interpolation of an oversampled signal to `rate_out`.
fn resample(x: &[Complex<f32>], rate_in: f64, rate_out: f64, n_out: usize) -> Vec<Complex<f32>> {
    const A: i64 = 6;
    let ratio = rate_in / rate_out;
    let mut out = Vec::with_capacity(n_out);
    for i in 0..n_out {
        let t = i as f64 * ratio;
        let c = t.floor() as i64;
        let mut acc = Complex::new(0.0f32, 0.0);
        for j in (c - A + 1)..=(c + A) {
            if j < 0 || j as usize >= x.len() {
                continue;
            }
            let d = t - j as f64;
            let w = if d.abs() < 1e-9 {
                1.0
            } else {
                let pd = std::f64::consts::PI * d;
                (pd.sin() / pd) * ((pd / A as f64).sin() / (pd / A as f64))
            };
            acc += x[j as usize] * w as f32;
        }
        out.push(acc);
    }
    out
}

/// A LoRa-style burst: up-chirps of `2^sf / bandwidth` seconds with random
/// symbols.
pub fn lora_burst(
    rate: f64,
    offset_hz: f64,
    bandwidth_hz: f64,
    sf: u32,
    duration_s: f64,
    power: f64,
    rng: &mut Rng,
) -> Vec<Complex<f32>> {
    let n = (duration_s * rate).round() as usize;
    let chips = (1u64 << sf) as f64;
    let ts = chips / bandwidth_hz;
    let mut out = Vec::with_capacity(n);
    let mut phase = 0.0f64;
    let mut sym_index = u64::MAX;
    let mut start = 0.0f64;
    for i in 0..n {
        let t = i as f64 / rate;
        let k = (t / ts) as u64;
        if k != sym_index {
            sym_index = k;
            start = rng.below(chips as usize) as f64 / chips;
        }
        let frac = (start + (t - k as f64 * ts) / ts).fract();
        let f = offset_hz + (frac - 0.5) * bandwidth_hz;
        phase += 2.0 * std::f64::consts::PI * f / rate;
        out.push(Complex::new(phase.cos() as f32, phase.sin() as f32));
    }
    set_power(&mut out, power);
    out
}

/// A GFSK burst with random bits (FLRC, CC2500, A7105 and Bluetooth style).
pub fn gfsk_burst(
    rate: f64,
    offset_hz: f64,
    bit_rate: f64,
    deviation_hz: f64,
    duration_s: f64,
    power: f64,
    rng: &mut Rng,
) -> Vec<Complex<f32>> {
    let n = (duration_s * rate).round() as usize;
    let spb = rate / bit_rate;
    // Three boxcar passes of half a bit approximate the Gaussian filter.
    let w = ((spb * 0.5).round() as usize).max(1);
    let mut f: Vec<f64> = Vec::with_capacity(n);
    let mut bit = 1.0;
    let mut last = u64::MAX;
    for i in 0..n {
        let k = (i as f64 / spb) as u64;
        if k != last {
            last = k;
            bit = if rng.next_u64() & 1 == 0 { 1.0 } else { -1.0 };
        }
        f.push(bit * deviation_hz);
    }
    for _ in 0..3 {
        let mut acc = 0.0;
        let mut g = vec![0.0; n];
        for i in 0..n {
            acc += f[i];
            if i >= w {
                acc -= f[i - w];
            }
            g[i] = acc / w.min(i + 1) as f64;
        }
        f = g;
    }
    let mut phase = 0.0f64;
    let mut out = Vec::with_capacity(n);
    for v in f {
        phase += 2.0 * std::f64::consts::PI * (offset_hz + v) / rate;
        out.push(Complex::new(phase.cos() as f32, phase.sin() as f32));
    }
    set_power(&mut out, power);
    out
}

/// What a scheduled burst is made of.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Waveform {
    /// OFDM: subcarrier spacing (Hz) and cyclic prefix fraction.
    Ofdm { spacing_hz: f64, cp_fraction: f64 },
    /// LoRa chirps with this spreading factor.
    Lora { sf: u32 },
    /// GFSK at this bit rate and deviation (Hz).
    Gfsk { bit_rate: f64, deviation_hz: f64 },
}

/// One burst on the timeline (truth for scoring).
#[derive(Debug, Clone, PartialEq)]
pub struct TruthBurst {
    pub t_start_s: f64,
    pub duration_s: f64,
    pub offset_hz: f64,
    pub bandwidth_hz: f64,
    /// Which emitter of the scene sent it.
    pub emitter: usize,
}

struct Placed {
    start: u64,
    iq: Vec<Complex<f32>>,
}

/// A frequency-hopping link: bursts of one shape every `period_s` on a
/// pseudo-random channel of an evenly spaced set.
#[derive(Debug, Clone, Copy)]
pub struct Hopper {
    pub waveform: Waveform,
    pub bandwidth_hz: f64,
    pub burst_s: f64,
    pub period_s: f64,
    /// Lowest channel centre relative to the capture centre, Hz.
    pub first_offset_hz: f64,
    pub channel_spacing_hz: f64,
    pub channels: usize,
    /// Every this many slots one is left out (the receive slot of a link
    /// with telemetry); 0 = none.
    pub skip_every: usize,
    /// Random start-time error per burst, s (Bluetooth traffic is not
    /// strictly periodic: use `slots` instead).
    pub jitter_s: f64,
}

/// A capture scene: noise plus scheduled bursts.
pub struct Scene {
    pub rate: f64,
    /// Noise power per sample (linear).
    pub noise_power: f64,
    placed: Vec<Placed>,
    pub truth: Vec<TruthBurst>,
    emitters: usize,
    seed: u64,
}

impl Scene {
    pub fn new(rate: f64, noise_power: f64, seed: u64) -> Self {
        Self { rate, noise_power, placed: Vec::new(), truth: Vec::new(), emitters: 0, seed }
    }

    /// Linear power of a signal `snr_db` above the noise *in its own
    /// bandwidth*.
    pub fn power_for(&self, snr_db: f64, bandwidth_hz: f64) -> f64 {
        self.noise_power * (bandwidth_hz.min(self.rate) / self.rate) * 10f64.powf(snr_db / 10.0)
    }

    fn new_emitter(&mut self) -> usize {
        self.emitters += 1;
        self.emitters - 1
    }

    #[allow(clippy::too_many_arguments)]
    fn place(
        &mut self,
        emitter: usize,
        t: f64,
        wf: Waveform,
        offset: f64,
        bw: f64,
        dur: f64,
        power: f64,
        rng: &mut Rng,
    ) {
        if offset.abs() - bw / 2.0 > self.rate / 2.0 {
            return; // wholly outside the capture
        }
        let iq = match wf {
            Waveform::Ofdm { spacing_hz, cp_fraction } => {
                ofdm_burst(self.rate, offset, bw, spacing_hz, cp_fraction, dur, power, rng)
            }
            Waveform::Lora { sf } => lora_burst(self.rate, offset, bw, sf, dur, power, rng),
            Waveform::Gfsk { bit_rate, deviation_hz } => {
                gfsk_burst(self.rate, offset, bit_rate, deviation_hz, dur, power, rng)
            }
        };
        self.placed.push(Placed { start: (t * self.rate).round() as u64, iq });
        self.truth.push(TruthBurst {
            t_start_s: t,
            duration_s: dur,
            offset_hz: offset,
            bandwidth_hz: bw,
            emitter,
        });
    }

    /// Add a hopping link from `t0_s` to `t1_s` at `snr_db` (in its own
    /// bandwidth). Returns the emitter index.
    pub fn add_hopper(&mut self, h: Hopper, t0_s: f64, t1_s: f64, snr_db: f64) -> usize {
        let e = self.new_emitter();
        let mut rng = Rng::new(self.seed ^ (0x1000 + e as u64));
        let power = self.power_for(snr_db, h.bandwidth_hz);
        let mut slot = 0usize;
        let mut t = t0_s;
        while t + h.burst_s < t1_s {
            let skip = h.skip_every > 0 && slot % h.skip_every == h.skip_every - 1;
            let ch = rng.below(h.channels);
            if !skip {
                let off = h.first_offset_hz + ch as f64 * h.channel_spacing_hz;
                let j = (rng.uniform() - 0.5) * 2.0 * h.jitter_s;
                self.place(e, (t + j).max(0.0), h.waveform, off, h.bandwidth_hz, h.burst_s, power, &mut rng);
            }
            slot += 1;
            t = t0_s + slot as f64 * h.period_s;
        }
        e
    }

    /// Add Bluetooth-like traffic: 1 Mb/s GFSK bursts of one, three or five
    /// 625 µs slots on 79 channels 1 MHz apart, at random slot starts.
    pub fn add_bluetooth(&mut self, first_offset_hz: f64, t0_s: f64, t1_s: f64, load: f64, snr_db: f64) -> usize {
        let e = self.new_emitter();
        let mut rng = Rng::new(self.seed ^ (0x2000 + e as u64));
        let power = self.power_for(snr_db, 1_000_000.0);
        let wf = Waveform::Gfsk { bit_rate: 1_000_000.0, deviation_hz: 160_000.0 };
        let mut slot = 0u64;
        loop {
            let t = t0_s + slot as f64 * 625e-6;
            if t + 3e-3 > t1_s {
                break;
            }
            if rng.uniform() < load {
                let (dur, used) = match rng.below(4) {
                    0 => (2870e-6, 6),
                    1 => (1622e-6, 4),
                    _ => (366e-6, 2),
                };
                let off = first_offset_hz + rng.below(79) as f64 * 1_000_000.0;
                self.place(e, t, wf, off, 1_000_000.0, dur, power, &mut rng);
                slot += used;
            } else {
                slot += 2;
            }
        }
        e
    }

    /// Add a fixed-channel OFDM link sending frames of `burst_s` every
    /// `period_s` (a TDD video downlink, or Wi-Fi traffic when
    /// `random_gaps` spreads the starts).
    #[allow(clippy::too_many_arguments)]
    pub fn add_ofdm(
        &mut self,
        offset_hz: f64,
        bandwidth_hz: f64,
        spacing_hz: f64,
        cp_fraction: f64,
        burst_s: f64,
        period_s: f64,
        random_gaps: bool,
        t0_s: f64,
        t1_s: f64,
        snr_db: f64,
    ) -> usize {
        let e = self.new_emitter();
        let mut rng = Rng::new(self.seed ^ (0x3000 + e as u64));
        let power = self.power_for(snr_db, bandwidth_hz);
        let wf = Waveform::Ofdm { spacing_hz, cp_fraction };
        let mut t = t0_s;
        while t + burst_s < t1_s {
            let dur = if random_gaps { burst_s * (0.3 + 0.7 * rng.uniform()) } else { burst_s };
            self.place(e, t, wf, offset_hz, bandwidth_hz, dur, power, &mut rng);
            t += if random_gaps { dur + (period_s - burst_s) * 2.0 * rng.uniform() } else { period_s };
        }
        e
    }

    /// Render `len` samples starting at sample `start`.
    pub fn render(&self, start: u64, len: usize) -> Vec<Complex<f32>> {
        let mut rng = Rng::new(self.seed ^ start.wrapping_mul(0x9E37_79B9));
        let g = self.noise_power.sqrt() as f32;
        let mut out: Vec<Complex<f32>> = (0..len).map(|_| rng.gauss() * g).collect();
        let end = start + len as u64;
        for p in &self.placed {
            let pe = p.start + p.iq.len() as u64;
            if pe <= start || p.start >= end {
                continue;
            }
            let a = p.start.max(start);
            let b = pe.min(end);
            for i in a..b {
                out[(i - start) as usize] += p.iq[(i - p.start) as usize];
            }
        }
        out
    }
}
