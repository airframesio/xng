//! Splits one capture into a few channels cheaply.
//!
//! xng's own channelizers compute every channel of a capture with one large
//! FFT, which is right for a computer watching twelve channels and wrong for
//! a chip watching four: the transform costs the same whichever channels are
//! wanted, and its blocks do not fit fast memory. VHF air band channels sit on
//! a 25 kHz grid, so here one short windowed fold (`TAPS` multiplies per
//! output) serves every channel, and each channel adds one small DFT bin.

use crate::modes::Iq;
use std::f64::consts::PI;

/// Grid the channels sit on, Hz.
pub const GRID: u32 = 25_000;

pub struct Bank {
    /// Bins across the capture: rate / GRID. Even.
    m: usize,
    hop: usize,
    /// Window, `m * PER_BIN` long.
    h: Vec<f32>,
    bins: Vec<Bin>,
    /// Input not used up yet, after the last `h.len() - 1` samples.
    buf: Vec<Iq>,
    /// Sample number of the next output, modulo `m`.
    at: usize,
    fold: Vec<Iq>,
}

struct Bin {
    k: usize,
    /// e^{+j2πki/m} for the half fold.
    tw: Vec<Iq>,
    /// e^{-j2πkn/m} by sample number.
    turn: Vec<Iq>,
}

/// Window length in periods of the grid. Four puts images 70 dB down at the
/// output rates used here.
const PER_BIN: usize = 4;

impl Bank {
    /// `offsets` are channel centers from the capture center, each a whole
    /// multiple of [`GRID`]. `pass_hz` is half the width to keep.
    pub fn new(rate: u32, out_rate: u32, offsets: &[i64], pass_hz: f64) -> Result<Self, String> {
        if !rate.is_multiple_of(GRID) || !rate.is_multiple_of(out_rate) || !(rate / GRID).is_multiple_of(2) {
            return Err(format!("{rate} S/s does not divide into {GRID} Hz bins at {out_rate} S/s"));
        }
        let m = (rate / GRID) as usize;
        let hop = (rate / out_rate) as usize;
        let n = m * PER_BIN;
        // Kaiser windowed sinc: flat to `pass_hz`, stopped where the output
        // rate would fold back onto it.
        let stop = out_rate as f64 - pass_hz;
        let cut = (pass_hz + stop) / 2.0 / rate as f64;
        let beta = 7.0;
        let mid = (n - 1) as f64 / 2.0;
        let mut h: Vec<f64> = (0..n)
            .map(|i| {
                let t = i as f64 - mid;
                let sinc = if t == 0.0 { 2.0 * cut } else { (2.0 * PI * cut * t).sin() / (PI * t) };
                let r = t / (mid + 0.5);
                sinc * bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / bessel_i0(beta)
            })
            .collect();
        let sum: f64 = h.iter().sum();
        h.iter_mut().for_each(|x| *x /= sum);
        let turn = |x: f64| Iq::new((2.0 * PI * x).cos() as f32, (2.0 * PI * x).sin() as f32);
        let bins = offsets
            .iter()
            .map(|&o| {
                if o % GRID as i64 != 0 {
                    return Err(format!("{o} Hz is not on the {GRID} Hz grid"));
                }
                let k = (o / GRID as i64).rem_euclid(m as i64) as usize;
                Ok(Bin {
                    k,
                    tw: (0..m / 2).map(|i| turn((k * i % m) as f64 / m as f64)).collect(),
                    turn: (0..m).map(|i| turn(-((k * i % m) as f64) / m as f64)).collect(),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            m,
            hop,
            h: h.into_iter().map(|x| x as f32).collect(),
            bins,
            buf: vec![Iq::new(0.0, 0.0); n - 1],
            at: 0,
            fold: vec![Iq::new(0.0, 0.0); m],
        })
    }

    /// Appends each channel's new samples to its buffer in `out`.
    pub fn process(&mut self, iq: &[Iq], out: &mut [Vec<Iq>]) {
        self.buf.extend_from_slice(iq);
        let (m, n, half) = (self.m, self.h.len(), self.m / 2);
        let mut start = 0;
        while start + n <= self.buf.len() {
            let x = &self.buf[start..start + n];
            // The window is symmetric, so running it forwards or backwards is
            // the same. y[i] gathers the samples i, i + m, ... before the newest.
            let (x0, rest) = x.split_at(m);
            let (x1, rest) = rest.split_at(m);
            let (x2, x3) = rest.split_at(m);
            let (h0, rest) = self.h.split_at(m);
            let (h1, rest) = rest.split_at(m);
            let (h2, h3) = rest.split_at(m);
            for i in 0..m {
                let j = m - 1 - i;
                self.fold[i] = x3[j] * h3[j] + x2[j] * h2[j] + x1[j] * h1[j] + x0[j] * h0[j];
            }
            // Turning half way round flips the sign of odd bins only, so half
            // the products are shared by all bins of one parity.
            let (lo, hi) = self.fold.split_at_mut(half);
            for (a, b) in lo.iter_mut().zip(hi.iter_mut()) {
                (*a, *b) = (*a + *b, *a - *b);
            }
            for (bin, o) in self.bins.iter().zip(out.iter_mut()) {
                let y: &[Iq] = if bin.k % 2 == 0 { lo } else { hi };
                let (mut re, mut im) = (0.0f32, 0.0f32);
                for (v, w) in y.iter().zip(&bin.tw) {
                    re += v.re * w.re - v.im * w.im;
                    im += v.re * w.im + v.im * w.re;
                }
                o.push(Iq::new(re, im) * bin.turn[self.at]);
            }
            self.at = (self.at + self.hop) % m;
            start += self.hop;
        }
        let keep = self.buf.len() - start;
        self.buf.copy_within(start.., 0);
        self.buf.truncate(keep);
    }
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > sum * 1e-12 {
        term *= (x / (2.0 * k)) * (x / (2.0 * k));
        sum += term;
        k += 1.0;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: f64, hz: f64, n: usize) -> Vec<Iq> {
        (0..n)
            .map(|i| {
                let p = 2.0 * PI * (hz * i as f64 / rate).fract();
                Iq::new(p.cos() as f32, p.sin() as f32)
            })
            .collect()
    }

    fn run(hz: f64, offsets: &[i64], out_rate: u32, block: usize) -> Vec<Vec<Iq>> {
        let mut b = Bank::new(1_200_000, out_rate, offsets, 8_500.0).unwrap();
        let mut out = vec![Vec::new(); offsets.len()];
        for c in tone(1.2e6, hz, 60_000).chunks(block) {
            b.process(c, &mut out);
        }
        out
    }

    fn db(v: &[Iq]) -> f32 {
        let v = &v[50..];
        10.0 * (v.iter().map(|x| x.norm_sqr()).sum::<f32>() / v.len() as f32).log10()
    }

    #[test]
    fn a_channel_comes_out_at_baseband_whatever_the_block_size() {
        let whole = run(-324_000.0, &[-325_000, 50_000], 50_000, 60_000);
        let pieces = run(-324_000.0, &[-325_000, 50_000], 50_000, 777);
        assert_eq!(whole, pieces);
        assert!(db(&whole[0]).abs() < 0.1, "{}", db(&whole[0]));
        // 1 kHz above the channel: turns 1/50 per sample.
        let step = (whole[0][101] * whole[0][100].conj()).arg() as f64;
        assert!((step - 2.0 * PI / 50.0).abs() < 1e-3, "{step}");
    }

    #[test]
    fn signals_elsewhere_stay_out() {
        for hz in [-324_000.0, 100_000.0, 50_000.0 + 42_000.0, 50_000.0 - 45_000.0, 550_000.0] {
            let out = run(hz, &[50_000], 50_000, 4096);
            assert!(db(&out[0]) < -60.0, "{hz}: {}", db(&out[0]));
        }
    }

    #[test]
    fn passband_is_flat() {
        for hz in [0.0, 4_000.0, -8_000.0] {
            let v = db(&run(75_000.0 + hz, &[75_000], 48_000, 4096)[0]);
            assert!(v.abs() < 0.3, "{hz}: {v}");
        }
    }
}
