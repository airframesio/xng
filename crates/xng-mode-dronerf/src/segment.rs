//! Wideband burst segmenter: short-time spectrum, per-bin noise floor,
//! threshold, and time/frequency linking into burst boxes.
//!
//! Private to this crate so it runs standalone. The encrypted-link detector
//! (`xng-mode-dronelink`) owns the shared extractor; [`Burst`] uses the same
//! six field names and units as its `BurstFeatures`, so swapping this module
//! for that extractor is mechanical.

use num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use std::collections::VecDeque;
use std::sync::Arc;

/// One detected burst: a box in time and frequency.
#[derive(Debug, Clone, PartialEq)]
pub struct Burst {
    /// Start, seconds since the start of the stream.
    pub t_start_s: f64,
    pub duration_s: f64,
    /// Centre relative to the capture centre, Hz.
    pub center_offset_hz: f64,
    pub bandwidth_hz: f64,
    /// Mean in-box power, dBFS.
    pub power_db: f32,
    /// Mean in-box power over the noise floor of the same bins, dB.
    pub snr_db: f32,
    /// The burst ran into [`MAX_BURST_S`] and was cut; the rest follows as
    /// another burst. A run of these is a continuous transmission.
    pub truncated: bool,
}

/// Target width of one spectrum bin, Hz.
const BIN_HZ: f64 = 100_000.0;
/// Target length of one averaged spectrum row, s.
const ROW_S: f64 = 40e-6;
/// Rows per noise-floor block.
const BLOCK_ROWS: usize = 512;
/// Detection threshold over the floor (power ratio) for one cell.
const THRESHOLD: f32 = 4.0;
/// Bins of a run may be this far apart, Hz (OFDM nulls, FSK tone spacing).
const GAP_HZ: f64 = 250_000.0;
/// A track survives this many rows without a matching run.
const GAP_ROWS: u64 = 2;
/// Longest burst kept as one box, s.
pub const MAX_BURST_S: f64 = 0.030;
/// Weakest burst reported: mean power over the floor across the box.
const MIN_SNR: f64 = 4.0;
/// Shortest burst reported, rows.
const MIN_ROWS: u64 = 3;

struct Track {
    lo: usize,
    hi: usize,
    first_row: u64,
    last_row: u64,
    /// Rows that had a matching run.
    hits: u64,
    continued: bool,
}

pub struct Segmenter {
    fs: f64,
    n: usize,
    k: usize,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    /// Window power gain, to turn bin power into dBFS.
    win_gain: f32,
    pending: Vec<Complex<f32>>,
    /// Rows of the current block (absolute power, fftshifted).
    block: Vec<Vec<f32>>,
    floor: Vec<f32>,
    have_floor: bool,
    /// Recent rows as power over floor, newest last, each with the floor
    /// it was divided by.
    rows: VecDeque<(u64, Vec<f32>, Arc<[f32]>)>,
    next_row: u64,
    tracks: Vec<Track>,
    gap_bins: usize,
    max_rows: u64,
    scratch: Vec<Complex<f32>>,
    /// Scale from the 25th percentile of a row cell to its mean.
    pct_to_mean: f32,
}

impl Segmenter {
    pub fn new(sample_rate: f64) -> Self {
        let mut n = 64usize;
        while (n as f64) < sample_rate / BIN_HZ * 0.75 && n < 8192 {
            n *= 2;
        }
        let k = ((ROW_S * sample_rate / n as f64).round() as usize).max(1);
        let fft = FftPlanner::<f32>::new().plan_fft_forward(n);
        let window: Vec<f32> = (0..n)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos())
            .collect();
        let win_gain = window.iter().map(|w| w * w).sum::<f32>() * n as f32;
        // Wilson-Hilferty quantile of a gamma with shape k (mean 1).
        let kf = k as f32;
        let q = (1.0 - 1.0 / (9.0 * kf) - 0.6745 * (1.0 / (9.0 * kf)).sqrt()).powi(3);
        let row_s = (n * k) as f64 / sample_rate;
        Self {
            fs: sample_rate,
            n,
            k,
            fft,
            window,
            win_gain,
            pending: Vec::new(),
            block: Vec::with_capacity(BLOCK_ROWS),
            floor: vec![0.0; n],
            have_floor: false,
            rows: VecDeque::new(),
            next_row: 0,
            tracks: Vec::new(),
            gap_bins: ((GAP_HZ / (sample_rate / n as f64)).round() as usize).max(1),
            max_rows: (MAX_BURST_S / row_s).ceil() as u64,
            scratch: vec![Complex::new(0.0, 0.0); n],
            pct_to_mean: 1.0 / q.max(0.05),
        }
    }

    /// Samples in one spectrum row.
    pub fn row_len(&self) -> usize {
        self.n * self.k
    }

    pub fn bin_hz(&self) -> f64 {
        self.fs / self.n as f64
    }

    /// First sample a later burst can still start at: everything before it
    /// may be dropped by the caller.
    pub fn earliest_needed_sample(&self) -> u64 {
        let rl = self.row_len() as u64;
        let open = self.tracks.iter().map(|t| t.first_row).min();
        let block_start = self.next_row - self.block.len() as u64;
        open.unwrap_or(block_start).min(block_start) * rl
    }

    /// Feed samples; returns the bursts that ended.
    pub fn process(&mut self, iq: &[Complex<f32>]) -> Vec<Burst> {
        let mut out = Vec::new();
        let rl = self.row_len();
        let mut src = iq;
        if !self.pending.is_empty() {
            let need = rl - self.pending.len();
            let take = need.min(src.len());
            self.pending.extend_from_slice(&src[..take]);
            src = &src[take..];
            if self.pending.len() < rl {
                return out;
            }
            let p = std::mem::take(&mut self.pending);
            self.push_row(&p, &mut out);
        }
        let mut chunks = src.chunks_exact(rl);
        for c in &mut chunks {
            self.push_row(c, &mut out);
        }
        self.pending.extend_from_slice(chunks.remainder());
        out
    }

    /// End of stream: close the open block and every open track.
    pub fn finish(&mut self) -> Vec<Burst> {
        let mut out = Vec::new();
        if !self.block.is_empty() {
            self.run_block(&mut out);
        }
        let tracks = std::mem::take(&mut self.tracks);
        for t in tracks {
            self.close(&t, false, &mut out);
        }
        out
    }

    fn push_row(&mut self, x: &[Complex<f32>], out: &mut Vec<Burst>) {
        let n = self.n;
        let mut row = vec![0f32; n];
        for f in x.chunks_exact(n) {
            for ((s, &v), &w) in self.scratch.iter_mut().zip(f).zip(&self.window) {
                *s = v * w;
            }
            self.fft.process(&mut self.scratch);
            let h = n / 2;
            for (i, s) in self.scratch.iter().enumerate() {
                row[(i + h) % n] += s.norm_sqr();
            }
        }
        let scale = 1.0 / self.k as f32;
        for v in &mut row {
            *v *= scale;
        }
        self.block.push(row);
        self.next_row += 1;
        if self.block.len() == BLOCK_ROWS {
            self.run_block(out);
        }
    }

    fn update_floor(&mut self) {
        let n = self.n;
        let rows = self.block.len();
        let mut col = vec![0f32; rows];
        let mut est = vec![0f32; n];
        for (b, e) in est.iter_mut().enumerate() {
            for (c, r) in col.iter_mut().zip(&self.block) {
                *c = r[b];
            }
            let q = rows / 4;
            col.select_nth_unstable_by(q, |a, b| a.total_cmp(b));
            *e = (col[q] * self.pct_to_mean).max(1e-20);
        }
        // A transmission that fills a bin for the whole block lifts its
        // percentile. Cap each bin at 4x the median over the nearest quarter
        // of the band.
        let half = (n / 8).max(4);
        let mut w = Vec::with_capacity(2 * half + 1);
        let capped: Vec<f32> = (0..n)
            .map(|b| {
                let lo = b.saturating_sub(half);
                let hi = (b + half + 1).min(n);
                w.clear();
                w.extend_from_slice(&est[lo..hi]);
                let m = w.len() / 2;
                w.select_nth_unstable_by(m, |a, b| a.total_cmp(b));
                est[b].min(4.0 * w[m])
            })
            .collect();
        if self.have_floor {
            for (f, &c) in self.floor.iter_mut().zip(&capped) {
                // Fall at once, rise slowly: a busy block must not lift it.
                *f = if c < *f { c } else { *f + 0.2 * (c - *f) };
            }
        } else {
            self.floor = capped;
            self.have_floor = true;
        }
    }

    fn run_block(&mut self, out: &mut Vec<Burst>) {
        self.update_floor();
        let block = std::mem::take(&mut self.block);
        let first = self.next_row - block.len() as u64;
        let floor: Arc<[f32]> = Arc::from(self.floor.as_slice());
        for (i, mut row) in block.into_iter().enumerate() {
            for (v, &f) in row.iter_mut().zip(&self.floor) {
                *v /= f;
            }
            let r = first + i as u64;
            let closing = self.link_row(r, &row);
            // The row goes in first: a burst closed at its length limit
            // ends on this very row.
            self.rows.push_back((r, row, floor.clone()));
            while self.rows.len() as u64 > self.max_rows + 2 * GAP_ROWS + 8 {
                self.rows.pop_front();
            }
            for (t, truncated) in closing {
                self.close(&t, truncated, out);
            }
        }
        self.block = Vec::with_capacity(BLOCK_ROWS);
    }

    /// Extend the open tracks with this row; returns the tracks that
    /// ended, with whether they were cut at the length limit.
    fn link_row(&mut self, r: u64, row: &[f32]) -> Vec<(Track, bool)> {
        let mut closing = Vec::new();
        // Runs of bins above the threshold, gaps up to `gap_bins` bridged.
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut cur: Option<(usize, usize)> = None;
        // The outer 1 % each side is the receiver's filter edge.
        let guard = (self.n / 100).max(1);
        for (b, &v) in row.iter().enumerate().take(self.n - guard).skip(guard) {
            if v > THRESHOLD {
                cur = match cur {
                    Some((lo, hi)) if b - hi <= self.gap_bins + 1 => Some((lo, b)),
                    Some(run) => {
                        runs.push(run);
                        Some((b, b))
                    }
                    None => Some((b, b)),
                };
            }
        }
        runs.extend(cur);
        let mut used = vec![false; runs.len()];
        for t in &mut self.tracks {
            // The run that overlaps this track most.
            let mut best: Option<(usize, usize)> = None;
            for (i, &(lo, hi)) in runs.iter().enumerate() {
                if used[i] {
                    continue;
                }
                let ov = (hi.min(t.hi) + 1).saturating_sub(lo.max(t.lo));
                let small = (hi - lo + 1).min(t.hi - t.lo + 1);
                if ov * 2 >= small && best.map_or(true, |(_, o)| ov > o) {
                    best = Some((i, ov));
                }
            }
            if let Some((i, _)) = best {
                used[i] = true;
                t.lo = t.lo.min(runs[i].0);
                t.hi = t.hi.max(runs[i].1);
                t.last_row = r;
                t.hits += 1;
            }
        }
        // Close what went quiet or grew too long.
        let mut keep = Vec::with_capacity(self.tracks.len());
        let tracks = std::mem::take(&mut self.tracks);
        for t in tracks {
            if r - t.last_row > GAP_ROWS {
                closing.push((t, false));
            } else if t.last_row - t.first_row + 1 >= self.max_rows {
                keep.push(Track {
                    lo: t.lo,
                    hi: t.hi,
                    first_row: r + 1,
                    last_row: r,
                    hits: 0,
                    continued: true,
                });
                closing.push((t, true));
            } else {
                keep.push(t);
            }
        }
        self.tracks = keep;
        for (i, &(lo, hi)) in runs.iter().enumerate() {
            if !used[i] {
                self.tracks.push(Track { lo, hi, first_row: r, last_row: r, hits: 1, continued: false });
            }
        }
        closing
    }

    fn close(&mut self, t: &Track, truncated: bool, out: &mut Vec<Burst>) {
        if t.hits == 0 || t.last_row < t.first_row {
            return;
        }
        let rows = t.last_row - t.first_row + 1;
        if rows < MIN_ROWS && !t.continued {
            return;
        }
        // Mean power over floor per bin across the burst.
        let lo = t.lo.saturating_sub(2);
        let hi = (t.hi + 2).min(self.n - 1);
        let mut mean = vec![0f32; hi - lo + 1];
        // Absolute power: each row times the floor it was divided by (the
        // floor may have moved since).
        let mut abs = vec![0f32; hi - lo + 1];
        let mut cnt = 0u32;
        for (r, row, floor) in &self.rows {
            if *r >= t.first_row && *r <= t.last_row {
                for (i, (m, &v)) in mean.iter_mut().zip(&row[lo..=hi]).enumerate() {
                    *m += v;
                    abs[i] += v * floor[lo + i];
                }
                cnt += 1;
            }
        }
        if cnt == 0 {
            return;
        }
        for m in mean.iter_mut().chain(abs.iter_mut()) {
            *m /= cnt as f32;
        }
        // Edges: 15 dB under the strongest bin (a strong burst's skirts
        // cross the detection threshold too, and must not count), and
        // clear of noise.
        let peak = mean[(t.lo - lo)..=(t.hi - lo)].iter().copied().fold(0f32, f32::max);
        let edge = (peak * 0.03).max(2.0);
        // Walk out from the peak; gaps of up to `gap_bins` stay inside.
        let Some(pk) = mean.iter().position(|&v| v >= peak) else {
            return;
        };
        let (mut a, mut b) = (pk, pk);
        let mut i = pk;
        while i > 0 && pk - i <= (pk - a) + self.gap_bins {
            i -= 1;
            if mean[i] > edge {
                a = i;
            }
        }
        let mut i = pk;
        while i + 1 < mean.len() && i - pk <= (b - pk) + self.gap_bins {
            i += 1;
            if mean[i] > edge {
                b = i;
            }
        }
        let (blo, bhi) = (lo + a, lo + b);
        let binw = self.bin_hz();
        let mut snr = 0f64;
        let mut pw = 0f64;
        for (&m, &p) in mean[a..=b].iter().zip(&abs[a..=b]) {
            snr += m as f64;
            pw += p as f64;
        }
        let width = (bhi - blo + 1) as f64;
        snr = (snr / width - 1.0).max(1e-3);
        if snr < MIN_SNR {
            return;
        }
        let row_s = self.row_len() as f64 / self.fs;
        out.push(Burst {
            t_start_s: t.first_row as f64 * row_s,
            duration_s: rows as f64 * row_s,
            // Bin `n / 2` is DC after the shift.
            center_offset_hz: ((blo + bhi) as f64 / 2.0 - self.n as f64 / 2.0) * binw,
            bandwidth_hz: width * binw,
            power_db: (10.0 * (pw / self.win_gain as f64).max(1e-30).log10()) as f32,
            snr_db: (10.0 * snr.log10()) as f32,
            truncated,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, seed: u64) -> Vec<Complex<f32>> {
        let mut s = seed;
        let mut u = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 11) as f32 / (1u64 << 53) as f32
        };
        (0..n)
            .map(|_| {
                let r = (-2.0 * u().max(1e-12).ln()).sqrt() * 0.01;
                let a = 2.0 * std::f32::consts::PI * u();
                Complex::new(r * a.cos(), r * a.sin())
            })
            .collect()
    }

    #[test]
    fn noise_only_gives_no_bursts() {
        let fs = 20e6;
        let x = noise((fs * 0.3) as usize, 7);
        let mut s = Segmenter::new(fs);
        let mut b = s.process(&x);
        b.extend(s.finish());
        assert!(b.is_empty(), "{b:?}");
    }

    #[test]
    fn tone_burst_is_boxed() {
        let fs = 20e6;
        let mut x = noise((fs * 0.2) as usize, 3);
        let (t0, dur, f) = (0.05, 0.004, 3.0e6);
        for i in (t0 * fs) as usize..((t0 + dur) * fs) as usize {
            let ph = 2.0 * std::f64::consts::PI * f * i as f64 / fs;
            x[i] += Complex::new(ph.cos() as f32, ph.sin() as f32) * 0.05;
        }
        let mut s = Segmenter::new(fs);
        let mut b = Vec::new();
        for c in x.chunks(65_536) {
            b.extend(s.process(c));
        }
        b.extend(s.finish());
        assert_eq!(b.len(), 1, "{b:?}");
        assert!((b[0].t_start_s - t0).abs() < 1e-4);
        assert!((b[0].duration_s - dur).abs() < 2e-4);
        assert!((b[0].center_offset_hz - f).abs() < 1e5);
        assert!(b[0].bandwidth_hz < 5e5);
        assert!(b[0].snr_db > 15.0);
    }
}
