//! Overlap-save fast-convolution downconverter (Proakis & Manolakis §7.3,
//! Lyons §13.10). Each block of the capture is transformed once, and every
//! channel is read from that one spectrum: a channel multiplies the `L` bins
//! about its center by its filter response and inverse-transforms them,
//! which filters, mixes and decimates by `N / L` in a single step. The
//! forward transform is the only wideband work, and it does not grow with
//! the channel count.
//!
//! Geometry: block FFT size `N`, overlap `V` (channel filters are at most
//! `V + 1` taps, so the last `N − V` outputs of each block are the linear
//! convolution), hop `H = N − V`. A channel at output rate `r` takes
//! `L = r·N/fs` bins and keeps the last `H·L/N` of its `L` outputs; the plan
//! makes both whole numbers, so every channel stays on one continuous sample
//! grid across blocks.
//!
//! Several consumers of one capture (decoders of different modes on one
//! radio) can share the forward transform: plan one [`FastConvPlan`] for all
//! their output rates, transform each block once ([`FastConvDdc::transform`]),
//! and hand every consumer the spectrum ([`FastConvDdc::process_bins`]).

use std::sync::Arc;

use num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use crate::nco::Nco;
use crate::window::blackman_harris;
use crate::IqSample;

/// Full transition (cutoff ± half of it) of a Blackman-Harris windowed sinc,
/// in multiples of `fs / taps`, out to its ~−92 dB sidelobe floor.
const BH_TRANSITION: f64 = 8.0;
/// Widest channel-filter transition used. The channel filter matches the
/// channelizer's ([`ChannelizedDdc`](crate::ChannelizedDdc)): −6 dB at the
/// passband edge and a transition no wider than the passband, so a demod
/// sees the same noise bandwidth whichever front end feeds it.
const MAX_TRANSITION_HZ: f64 = 8_000.0;
/// Overlap as a fraction of the block: `V = N/4` costs a third more forward
/// transform per input sample than a vanishing overlap would.
const OVERLAP_DIV: usize = 4;
/// Smallest and largest block transform considered. Filters lengthen with the
/// capture rate, so blocks do too: ACARS, VDL2 and airband together need
/// 448,000 at 64 MS/s. A block that size no longer fits a desktop CPU's cache,
/// but one transform still costs less than a channelizer bank per session
/// (and, for a session on its own, no more than its bank).
const MIN_N: usize = 1 << 10;
const MAX_N: usize = 1 << 20;

/// Whether the fast-convolution front end may be used: it is unless
/// `XNG_FASTCONV=0`, which keeps the channelizer banks (for A/B runs).
pub fn enabled() -> bool {
    std::env::var("XNG_FASTCONV").as_deref() != Ok("0")
}

/// Block geometry: FFT size `n`, overlap `v`, shared by every consumer of
/// one capture's transform.
#[derive(Clone, Debug, PartialEq)]
pub struct FastConvPlan {
    pub input_rate: f64,
    /// Block FFT size.
    pub n: usize,
    /// Overlap: input samples each block repeats from the one before.
    pub v: usize,
}

impl FastConvPlan {
    /// New input samples per block.
    pub fn hop(&self) -> usize {
        self.n - self.v
    }

    /// Bin spacing (Hz).
    pub fn bin_hz(&self) -> f64 {
        self.input_rate / self.n as f64
    }

    /// Whether `len` input samples are a whole number (≥ 1) of samples at
    /// `rate`.
    fn whole(&self, rate: f64, len: usize) -> bool {
        let x = len as f64 * rate / self.input_rate;
        (x - x.round()).abs() < 1e-6 && x.round() >= 1.0
    }

    /// Smallest geometry serving every `(output_rate, passband)` in `uses`
    /// at `input_rate`: `N` factors into 2, 3, 5 and 7 (rustfft's fast
    /// radices), `V = N/4` is long enough for the longest channel filter,
    /// and both are whole output samples at every rate. Among blocks up to
    /// twice that size, one whose bin spacing puts every offset on a bin is
    /// preferred (no residual mixer). None when no such `N` exists up to
    /// [`MAX_N`], e.g. an output rate that doesn't divide the input rate in
    /// small factors.
    pub fn for_channels(input_rate: f64, uses: &[(f64, f64)], offsets: &[f64]) -> Option<Self> {
        if uses.is_empty() || input_rate <= 0.0 {
            return None;
        }
        let mut v_min = 0usize;
        for &(output_rate, passband) in uses {
            if output_rate > input_rate || output_rate < 2.0 * passband {
                return None;
            }
            let tw = transition_for(output_rate, passband);
            if tw <= 0.0 {
                return None;
            }
            v_min = v_min.max((BH_TRANSITION * input_rate / tw).ceil() as usize);
        }
        let fits = |n: usize| {
            let p = Self {
                input_rate,
                n,
                v: n / OVERLAP_DIV,
            };
            (smooth(n)
                && n.is_multiple_of(OVERLAP_DIV)
                && uses.iter().all(|&(r, _)| p.whole(r, p.n) && p.whole(r, p.v)))
            .then_some(p)
        };
        let on_bins = |p: &Self| {
            offsets.iter().all(|&f| {
                let b = f / p.bin_hz();
                (b - b.round()).abs() < 1e-6
            })
        };
        let first = ((v_min * OVERLAP_DIV).max(MIN_N)..=MAX_N)
            .step_by(OVERLAP_DIV)
            .find_map(fits)?;
        if on_bins(&first) {
            return Some(first);
        }
        let better = (first.n + OVERLAP_DIV..=(2 * first.n).min(MAX_N))
            .step_by(OVERLAP_DIV)
            .filter_map(fits)
            .find(|p| on_bins(p));
        Some(better.unwrap_or(first))
    }
}

/// Channel-filter transition (Hz) for output rate `r` and passband `pb`: no
/// wider than the passband or [`MAX_TRANSITION_HZ`], and with the stop edge
/// (passband + half the transition) inside the ±r/2 the channel keeps.
fn transition_for(r: f64, pb: f64) -> f64 {
    MAX_TRANSITION_HZ.min(pb).min(2.0 * (r / 2.0 - pb))
}

/// 7-smooth: the radices rustfft has fast butterflies for (7 for rates
/// like 1.4 MS/s).
fn smooth(mut n: usize) -> bool {
    for p in [2, 3, 5, 7] {
        while n.is_multiple_of(p) {
            n /= p;
        }
    }
    n == 1
}

/// The forward transform of a shared block on its own, for a thread that
/// computes it ahead of the sessions ([`FastConvDdc::transform`]).
pub struct BlockTransform {
    n: usize,
    fft: Arc<dyn Fft<f32>>,
    scratch: Vec<Complex<f32>>,
}

impl BlockTransform {
    pub fn new(n: usize) -> Self {
        let fft = FftPlanner::new().plan_fft_forward(n);
        let scratch = vec![Complex::new(0.0, 0.0); fft.get_inplace_scratch_len()];
        Self { n, fft, scratch }
    }

    pub fn transform(&mut self, block: &[IqSample]) -> Vec<Complex<f32>> {
        assert_eq!(block.len(), self.n, "a block is N samples");
        let mut bins = block.to_vec();
        self.fft.process_with_scratch(&mut bins, &mut self.scratch);
        bins
    }
}

struct Channel {
    /// Center bin (negative below the capture center).
    bin: i64,
    /// Residual offset left after snapping to `bin`, mixed at the output
    /// rate.
    nco: Option<Nco>,
    /// The filter response re-centred on the residual offset, so the
    /// passband is ±passband about the requested frequency rather than
    /// about the bin (None on a bin: the shared response).
    resp: Option<Arc<Vec<Complex<f32>>>>,
}

/// Fast-convolution multi-channel downconverter with the same contract as
/// [`ChannelizedDdc`](crate::ChannelizedDdc): every channel filtered to
/// ±`passband_hz` and delivered at `output_rate`.
pub struct FastConvDdc {
    plan: FastConvPlan,
    /// Bins per channel (`L`) and the outputs of each block's `L` that
    /// overlap the previous block (dropped).
    l: usize,
    skip: usize,
    taps: usize,
    /// Channel filter response at the `L` bins about a channel's center,
    /// FFT order (the same for every channel).
    resp: Vec<Complex<f32>>,
    channels: Vec<Channel>,
    fft: Arc<dyn Fft<f32>>,
    ifft: Arc<dyn Fft<f32>>,
    fft_scratch: Vec<Complex<f32>>,
    ifft_scratch: Vec<Complex<f32>>,
    /// The last `V` input samples, then the block being filled.
    buf: Vec<IqSample>,
    /// The current block's spectrum.
    bins: Vec<Complex<f32>>,
    /// One channel's `L` bins, then its inverse transform.
    z: Vec<Complex<f32>>,
    /// Blocks transformed so far.
    blocks: u64,
    /// Fed shared spectra ([`Self::process_bins`]) rather than samples: the
    /// owner of the transform pads the stream's end, so [`Self::flush`]
    /// has nothing to add.
    fed_bins: bool,
}

/// `bin·start mod n`, reduced first so the product can't overflow however long the stream runs.
fn bin_phase(bin: i64, start: i64, n: i64) -> i64 {
    (bin.rem_euclid(n) * start.rem_euclid(n)).rem_euclid(n)
}

impl FastConvDdc {
    /// Errors when no block size serves `output_rate` out of `input_rate`
    /// (the caller falls back to another front end), when a channel lies
    /// outside the capture, or when the filter can't reach the passband.
    pub fn new(
        input_rate: f64,
        output_rate: f64,
        offsets: &[f64],
        passband_hz: f64,
    ) -> Result<Self, String> {
        let fs = input_rate;
        let plan = FastConvPlan::for_channels(fs, &[(output_rate, passband_hz)], offsets)
            .ok_or_else(|| {
                format!("no fast-convolution block size serves {output_rate} S/s out of {fs} S/s")
            })?;
        Self::with_plan(plan, output_rate, offsets, passband_hz)
    }

    /// On a block geometry shared with other consumers of the capture (see
    /// [`FastConvPlan::for_channels`]); feed it with [`Self::process_bins`],
    /// or with [`Self::process`] like any other.
    pub fn with_plan(
        plan: FastConvPlan,
        output_rate: f64,
        offsets: &[f64],
        passband_hz: f64,
    ) -> Result<Self, String> {
        // Each block must bring new input: with the overlap a whole block
        // (or more) the stream never advances (or `n − v` underflows).
        if plan.v >= plan.n {
            return Err(format!("a {}-sample block can't overlap {} samples", plan.n, plan.v));
        }
        if offsets.is_empty() {
            return Err("FastConvDdc needs at least one channel".into());
        }
        let fs = plan.input_rate;
        if let Some(off) = offsets.iter().find(|o| o.abs() + passband_hz > fs / 2.0) {
            return Err(format!(
                "channel offset {off} Hz is outside the {fs} S/s capture"
            ));
        }
        let (n, v) = (plan.n, plan.v);
        if !plan.whole(output_rate, n) || !plan.whole(output_rate, v) {
            return Err(format!(
                "a {n}-sample block with {v} overlap is not whole at {output_rate} S/s"
            ));
        }
        let l = (output_rate * n as f64 / fs).round() as usize;
        let skip = (v as f64 * l as f64 / n as f64).round() as usize;

        // Channel filter: Blackman-Harris windowed sinc, −6 dB at the
        // passband edge, just long enough for the transition (the plan made
        // the overlap long enough for it).
        let want = transition_for(output_rate, passband_hz);
        let taps = ((BH_TRANSITION * fs / want).ceil() as usize | 1).min(v + 1 - (v % 2));
        let tw = BH_TRANSITION * fs / taps as f64;
        if passband_hz + tw / 2.0 > output_rate / 2.0 * (1.0 + 1e-9) || tw > want * 1.01 {
            return Err(format!(
                "{taps} taps leave a {tw:.0} Hz transition, too wide for ±{passband_hz} Hz at {output_rate} S/s"
            ));
        }
        let h = bh_lowpass(passband_hz / fs, taps);
        let mut planner64 = FftPlanner::new();
        let mut response = |shift| response(&h, planner64.plan_fft_forward(n).as_ref(), l, shift);
        let resp = response(0.0);

        let bin_hz = plan.bin_hz();
        // Channels on one raster have only a few different residuals.
        let mut shifted: Vec<(f64, Arc<Vec<Complex<f32>>>)> = Vec::new();
        let channels = offsets
            .iter()
            .map(|&f| {
                let bin = (f / bin_hz).round() as i64;
                let resid = f - bin as f64 * bin_hz;
                let off_bin = resid.abs() > 1e-6;
                Channel {
                    bin,
                    nco: off_bin.then(|| Nco::new(resid, output_rate)),
                    resp: off_bin.then(|| match shifted.iter().find(|(r, _)| (r - resid).abs() < 1e-6) {
                        Some((_, resp)) => resp.clone(),
                        None => {
                            let resp = Arc::new(response(resid / bin_hz));
                            shifted.push((resid, resp.clone()));
                            resp
                        }
                    }),
                }
            })
            .collect();

        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(n);
        let ifft = planner.plan_fft_inverse(l);
        let zero = Complex::new(0.0, 0.0);
        let fft_scratch = vec![zero; fft.get_inplace_scratch_len()];
        let ifft_scratch = vec![zero; ifft.get_inplace_scratch_len()];
        // The stream starts with V samples of zero history.
        let mut buf = Vec::with_capacity(n);
        buf.resize(v, zero);
        Ok(Self {
            plan,
            l,
            skip,
            taps,
            resp,
            channels,
            fft,
            ifft,
            fft_scratch,
            ifft_scratch,
            buf,
            bins: vec![zero; n],
            z: vec![zero; l],
            blocks: 0,
            fed_bins: false,
        })
    }

    /// The block geometry this front end reads.
    pub fn plan(&self) -> &FastConvPlan {
        &self.plan
    }

    /// Forward transform of one `N`-sample block (the input from
    /// `index·H − V`, as [`Self::process_bins`] expects it).
    pub fn transform(&self, block: &[IqSample]) -> Vec<Complex<f32>> {
        assert_eq!(block.len(), self.plan.n, "a block is N samples");
        let mut bins = block.to_vec();
        self.fft.process(&mut bins);
        bins
    }

    /// Downconvert from a block's spectrum, shared with other consumers:
    /// block `index` of the stream (input from `index·H − V`, the stream
    /// starting with `V` zeros of history) and its [`Self::transform`].
    /// Same `out` contract as [`Self::process`]; blocks must come in order.
    pub fn process_bins(&mut self, index: u64, bins: &[Complex<f32>], out: &mut [Vec<IqSample>]) {
        assert_eq!(bins.len(), self.plan.n, "a block's spectrum is N bins");
        self.clear_out(out);
        self.fed_bins = true;
        self.blocks = index;
        self.emit_block(bins, out);
        self.blocks = index + 1;
    }

    /// The channel filter's delay, in input samples.
    pub fn delay(&self) -> usize {
        (self.taps - 1) / 2
    }

    /// Geometry for logs: block size, overlap, bins per channel, filter
    /// taps, and how many channels need a residual mixer.
    pub fn describe(&self) -> String {
        let resid = self.channels.iter().filter(|c| c.nco.is_some()).count();
        format!(
            "N={} V={} L={} taps={}{}",
            self.plan.n,
            self.plan.v,
            self.l,
            self.taps,
            if resid > 0 {
                format!(" residual-nco={resid}")
            } else {
                String::new()
            },
        )
    }

    /// Downconvert a wideband block into all channels (same contract as
    /// [`ChannelizedDdc::process`](crate::ChannelizedDdc::process)): `out`
    /// holds one vec per channel and is cleared first. Output comes a block
    /// hop at a time, so a short input may produce none.
    pub fn process(&mut self, input: &[IqSample], out: &mut [Vec<IqSample>]) {
        self.clear_out(out);
        self.push(input, out);
    }

    /// End of stream: pushes zeros past the last input sample, enough for
    /// the filter's delay and to complete the block being filled, so every
    /// input sample comes out (followed by up to a block of near-silence).
    /// Same `out` contract as [`Self::process`]. Further input after a
    /// flush continues from the padded stream.
    ///
    /// A front end fed shared spectra emits nothing here: whoever cuts the
    /// shared blocks pads the end of the stream for every consumer.
    pub fn flush(&mut self, out: &mut [Vec<IqSample>]) {
        self.clear_out(out);
        if self.fed_bins {
            return;
        }
        let (n, v) = (self.plan.n, self.plan.v);
        // A causal filter's output for input sample t comes out at
        // t + (taps − 1)/2.
        let mut zeros = (self.taps - 1) / 2;
        let held = self.buf.len() - v + zeros;
        if !held.is_multiple_of(self.plan.hop()) {
            zeros += self.plan.hop() - held % self.plan.hop();
        }
        debug_assert!(zeros < 2 * n);
        let pad = vec![Complex::new(0.0, 0.0); zeros];
        self.push(&pad, out);
    }

    fn clear_out(&self, out: &mut [Vec<IqSample>]) {
        assert_eq!(
            out.len(),
            self.channels.len(),
            "out must have one vec per channel"
        );
        for o in out.iter_mut() {
            o.clear();
        }
    }

    /// Feed input, appending every completed block's outputs to `out`.
    fn push(&mut self, mut input: &[IqSample], out: &mut [Vec<IqSample>]) {
        let n = self.plan.n;
        while !input.is_empty() {
            let take = (n - self.buf.len()).min(input.len());
            self.buf.extend_from_slice(&input[..take]);
            input = &input[take..];
            if self.buf.len() == n {
                self.bins.copy_from_slice(&self.buf);
                self.fft
                    .process_with_scratch(&mut self.bins, &mut self.fft_scratch);
                self.buf.copy_within(n - self.plan.v.., 0);
                self.buf.truncate(self.plan.v);
                let bins = std::mem::take(&mut self.bins);
                self.emit_block(&bins, out);
                self.bins = bins;
                self.blocks += 1;
            }
        }
    }

    /// Append block `self.blocks`'s outputs, from its spectrum `bins`, to
    /// every channel.
    fn emit_block(&mut self, bins: &[Complex<f32>], out: &mut [Vec<IqSample>]) {
        let n = self.plan.n as i64;
        let l = self.l;
        let scale = 1.0 / n as f32;
        // The bin shift mixes relative to the block's first sample, at
        // index·H − V in the stream; refer it to the stream start instead.
        let start = self.blocks as i64 * self.plan.hop() as i64 - self.plan.v as i64;
        for (ch, o) in self.channels.iter_mut().zip(out.iter_mut()) {
            for (kk, zk) in self.z.iter_mut().enumerate() {
                let k = if kk < l / 2 {
                    kk as i64
                } else {
                    kk as i64 - l as i64
                };
                let resp = ch.resp.as_deref().unwrap_or(&self.resp);
                *zk = bins[(ch.bin + k).rem_euclid(n) as usize] * resp[kk];
            }
            self.ifft
                .process_with_scratch(&mut self.z, &mut self.ifft_scratch);
            let ph = -std::f64::consts::TAU * bin_phase(ch.bin, start, n) as f64 / n as f64;
            let (s, c) = ph.sin_cos();
            let rot = Complex::new(c as f32, s as f32) * scale;
            let from = o.len();
            o.extend(self.z[self.skip..].iter().map(|&x| x * rot));
            if let Some(nco) = &mut ch.nco {
                nco.mix(&mut o[from..]);
            }
        }
    }
}

/// Blackman-Harris windowed-sinc lowpass with unity DC gain; `cutoff` is the
/// −6 dB point as a fraction of the sample rate.
fn bh_lowpass(cutoff: f64, n: usize) -> Vec<f64> {
    let w = blackman_harris(n);
    let c = (n as f64 - 1.0) / 2.0;
    let mut h: Vec<f64> = (0..n)
        .map(|i| {
            let t = i as f64 - c;
            let s = if t == 0.0 {
                2.0 * cutoff
            } else {
                (std::f64::consts::TAU * cutoff * t).sin() / (std::f64::consts::PI * t)
            };
            s * w[i]
        })
        .collect();
    let sum: f64 = h.iter().sum();
    h.iter_mut().for_each(|x| *x /= sum);
    h
}

/// `taps`' response at the `l` bins about DC of the `n`-point transform `fft`, FFT
/// order, centred `shift` bins off DC (the taps modulated up by `shift`
/// bins, still `taps.len()` long). Causal (the filter's centring delay stays
/// in): overlap-save's valid outputs are those whose whole filter span lies
/// inside the block.
fn response(taps: &[f64], fft: &dyn Fft<f64>, l: usize, shift: f64) -> Vec<Complex<f32>> {
    let n = fft.len();
    let w = std::f64::consts::TAU * shift / n as f64;
    let mut x: Vec<Complex<f64>> =
        taps.iter().enumerate().map(|(t, &h)| Complex::from_polar(h, w * t as f64)).collect();
    x.resize(n, Complex::new(0.0, 0.0));
    fft.process(&mut x);
    (0..l)
        .map(|kk| x[if kk < l / 2 { kk } else { n - l + kk }])
        .map(|v| Complex::new(v.re as f32, v.im as f32))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(fs: f64, f: f64, n: usize) -> Vec<IqSample> {
        (0..n)
            .map(|i| {
                let p = std::f64::consts::TAU * f * i as f64 / fs;
                Complex::new(p.cos() as f32, p.sin() as f32)
            })
            .collect()
    }

    fn run(d: &mut FastConvDdc, x: &[IqSample], chunk: usize) -> Vec<Vec<IqSample>> {
        let mut out = vec![Vec::new(); d.channels.len()];
        let mut got = vec![Vec::new(); d.channels.len()];
        for c in x.chunks(chunk) {
            d.process(c, &mut out);
            for (g, o) in got.iter_mut().zip(&out) {
                g.extend_from_slice(o);
            }
        }
        got
    }

    /// Plans exist, and are whole, for the captures people run: an Airspy
    /// R2 or Mini, and RTL-SDR rates, at both ACARS's and VDL2's channel
    /// rates.
    #[test]
    fn plans_common_capture_rates() {
        for fs in [
            10e6_f64, 6e6, 3e6, 2.56e6, 2.5e6, 2.4e6, 2.048e6, 1.92e6, 1.4e6, 1.2e6,
        ] {
            for (r, pb) in [
                (24_000.0, 5_000.0),
                (50_000.0, 7_500.0),
                (100_000.0, 7_500.0),
            ] {
                if r == 100_000.0 && (fs / r).fract() != 0.0 {
                    continue; // VDL2 runs these rates at 50 kS/s
                }
                let p = FastConvPlan::for_channels(fs, &[(r, pb)], &[])
                    .unwrap_or_else(|| panic!("{fs} -> {r}"));
                assert!(smooth(p.n) && p.n.is_multiple_of(OVERLAP_DIV), "{p:?}");
                assert!(p.whole(r, p.n) && p.whole(r, p.v), "{p:?}");
                assert!(
                    p.v as f64 >= BH_TRANSITION * fs / transition_for(r, pb),
                    "{p:?}"
                );
            }
        }
        assert!(FastConvPlan::for_channels(10e6, &[(24_001.0, 5_000.0)], &[]).is_none());
    }

    /// Offsets on a 12.5 kHz raster land on bins when a block that size
    /// exists, so no channel needs a residual mixer.
    #[test]
    fn prefers_blocks_with_channels_on_bins() {
        let offs = [-387_500.0, -12_500.0, 162_500.0];
        let d = FastConvDdc::new(2.4e6, 24_000.0, &offs, 5_000.0).unwrap();
        assert!(!d.describe().contains("residual"), "{}", d.describe());
    }

    /// A passband tone comes out at unit amplitude at the right residual
    /// frequency, continuous across blocks and input chunks; a channel 5 MHz
    /// away sees nothing.
    #[test]
    fn tone_through_and_stop_band() {
        let fs = 10e6;
        let r = 24_000.0;
        let ch = -3_987_500.0;
        let mut d = FastConvDdc::new(fs, r, &[ch, 1_000_003.0], 5_000.0).unwrap();
        let got = run(&mut d, &tone(fs, ch + 2_000.0, 1_000_000), 7_777);
        let settle = (d.plan.n as f64 * r / fs) as usize * 2;
        let y = &got[0][settle..];
        assert!(y.len() > 1000, "{}", y.len());
        let want = std::f64::consts::TAU * 2_000.0 / r;
        for w in y.windows(2) {
            assert!(
                (w[1].norm() - 1.0).abs() < 1e-3,
                "amplitude {}",
                w[1].norm()
            );
            let dp = (w[1] * w[0].conj()).arg() as f64;
            assert!((dp - want).abs() < 1e-3, "step {dp} vs {want}");
        }
        let p1: f32 = got[1][settle..].iter().map(|v| v.norm_sqr()).sum::<f32>() / y.len() as f32;
        assert!(p1 < 1e-9, "stop band power {p1}");
    }

    /// An ACARS neighbour 20 kHz away (the 25 kHz raster less its passband
    /// edge) is gone.
    #[test]
    fn neighbour_20k_away_is_rejected() {
        for fs in [10e6_f64, 2.4e6] {
            let mut d = FastConvDdc::new(fs, 24_000.0, &[0.0], 5_000.0).unwrap();
            let y = &run(&mut d, &tone(fs, 20_000.0, (fs * 0.2) as usize), 65_536)[0];
            let s = y.len() / 2;
            let p: f32 = y[s..].iter().map(|v| v.norm_sqr()).sum::<f32>() / (y.len() - s) as f32;
            assert!(
                10.0 * p.log10() < -80.0,
                "{fs}: 20 kHz tone leaks {:.1} dB",
                10.0 * p.log10()
            );
        }
    }

    /// The output doesn't depend on how the input is chunked.
    #[test]
    fn chunking_does_not_change_output() {
        let fs = 2.4e6;
        let offs = [-112_500.0, 300_000.0];
        let x: Vec<IqSample> = tone(fs, offs[0] + 1_500.0, 300_000)
            .iter()
            .zip(tone(fs, offs[1] - 4_000.0, 300_000))
            .map(|(a, b)| a + b)
            .collect();
        let a = run(
            &mut FastConvDdc::new(fs, 50_000.0, &offs, 7_500.0).unwrap(),
            &x,
            300_000,
        );
        let b = run(
            &mut FastConvDdc::new(fs, 50_000.0, &offs, 7_500.0).unwrap(),
            &x,
            1_013,
        );
        assert_eq!(a, b);
    }

    fn steady_power(d: &mut FastConvDdc, fs: f64, f: f64) -> f64 {
        let y = &run(d, &tone(fs, f, (fs * 0.3) as usize), 65_536)[0];
        let t = &y[y.len() / 2..];
        t.iter().map(|v| v.norm_sqr() as f64).sum::<f64>() / t.len() as f64
    }

    /// A channel off the bin grid keeps its passband centred on the
    /// requested frequency: −6 dB at both ±passband edges, not shifted by
    /// the residual (the case from review: 1010 Hz at 1.2 MS/s snaps to a
    /// 1050 Hz bin).
    #[test]
    fn off_bin_channel_passband_is_centred() {
        let (fs, ch, pb) = (1.2e6, 1_010.0, 5_000.0);
        let mk = || FastConvDdc::new(fs, 24_000.0, &[ch], pb).unwrap();
        assert!(
            mk().describe().contains("residual-nco=1"),
            "{}",
            mk().describe()
        );
        let p0 = steady_power(&mut mk(), fs, ch);
        let lo = 10.0 * (steady_power(&mut mk(), fs, ch - pb) / p0).log10();
        let hi = 10.0 * (steady_power(&mut mk(), fs, ch + pb) / p0).log10();
        assert!((lo - hi).abs() < 0.05, "edges {lo:.2} / {hi:.2} dB");
        assert!((lo + 6.02).abs() < 0.1, "edge {lo:.2} dB");
    }

    /// `flush` brings out the end of the stream: a tone in the last
    /// millisecond, which `process` alone still holds back, comes out at
    /// full energy.
    #[test]
    fn flush_emits_the_held_tail() {
        let (fs, r) = (2.4e6, 24_000.0);
        let mut d = FastConvDdc::new(fs, r, &[100_000.0], 5_000.0).unwrap();
        let tail = (fs * 0.001) as usize;
        let mut x = vec![Complex::new(0.0, 0.0); 1_000_003];
        x.extend(tone(fs, 101_000.0, tail));
        let mut got = run(&mut d, &x, 65_536).remove(0);
        let energy = |y: &[IqSample]| y.iter().map(|v| v.norm_sqr() as f64).sum::<f64>();
        let want = tail as f64 * r / fs;
        assert!(
            energy(&got) < 0.5 * want,
            "process alone already emitted the tail"
        );
        let mut out = vec![Vec::new()];
        d.flush(&mut out);
        got.extend_from_slice(&out[0]);
        let e = energy(&got);
        assert!(
            (e / want - 1.0).abs() < 0.05,
            "tail energy {e:.2} vs {want:.2}"
        );
        // Every input sample is accounted for in the output count.
        assert!(
            got.len() as f64 >= x.len() as f64 * r / fs,
            "{} outputs",
            got.len()
        );
    }

    /// Cut `x` into the stream's overlap-save blocks (`V` zeros of history
    /// first), as a shared capture does, and pad the end so every sample
    /// comes out: whole blocks past the last sample plus one more.
    fn blocks(p: &FastConvPlan, x: &[IqSample]) -> Vec<Vec<IqSample>> {
        let zero = Complex::new(0.0, 0.0);
        let mut stream = vec![zero; p.v];
        stream.extend_from_slice(x);
        let held = stream.len() - p.v;
        stream.resize(p.v + held.div_ceil(p.hop()) * p.hop() + p.hop(), zero);
        (0..(stream.len() - p.v) / p.hop())
            .map(|i| stream[i * p.hop()..i * p.hop() + p.n].to_vec())
            .collect()
    }

    /// One plan for ACARS's and VDL2's rates on the captures they share a
    /// radio at: whole at both, with an overlap long enough for both filters.
    #[test]
    fn one_plan_serves_acars_and_vdl2_together() {
        for fs in [10e6_f64, 6e6, 3e6, 2.5e6, 2.4e6] {
            let vdl2 = if (fs / 100_000.0).fract() == 0.0 { 100_000.0 } else { 50_000.0 };
            let uses = [(24_000.0, 5_000.0), (vdl2, 7_500.0)];
            let p = FastConvPlan::for_channels(fs, &uses, &[]).unwrap_or_else(|| panic!("{fs}"));
            for (r, pb) in uses {
                assert!(p.whole(r, p.n) && p.whole(r, p.v), "{fs}: {p:?} at {r}");
                assert!(p.v as f64 >= BH_TRANSITION * fs / transition_for(r, pb), "{fs}: {p:?}");
                FastConvDdc::with_plan(p.clone(), r, &[-200_000.0, 125_000.0], pb)
                    .unwrap_or_else(|e| panic!("{fs} at {r}: {e}"));
            }
        }
    }

    /// Fed a shared transform block by block, a front end gives exactly
    /// what it gives fed the samples themselves (then flushed): the same
    /// spectra, the same mixing phase per block.
    #[test]
    fn shared_spectra_match_feeding_the_samples() {
        let fs = 2.4e6;
        let offs = [-387_500.0, 101_300.0];
        let p = FastConvPlan::for_channels(fs, &[(24_000.0, 5_000.0), (50_000.0, 7_500.0)], &offs)
            .unwrap();
        let x: Vec<IqSample> = tone(fs, 101_000.0, 250_000)
            .iter()
            .zip(tone(fs, -388_000.0, 250_000))
            .map(|(a, b)| a + b * 0.5)
            .collect();
        for (r, pb) in [(24_000.0, 5_000.0), (50_000.0, 7_500.0)] {
            let mut own = FastConvDdc::with_plan(p.clone(), r, &offs, pb).unwrap();
            let mut want = run(&mut own, &x, 7_777);
            let mut out = vec![Vec::new(); offs.len()];
            own.flush(&mut out);
            for (w, o) in want.iter_mut().zip(&out) {
                w.extend_from_slice(o);
            }

            let mut fed = FastConvDdc::with_plan(p.clone(), r, &offs, pb).unwrap();
            let mut got = vec![Vec::new(); offs.len()];
            for (i, b) in blocks(&p, &x).iter().enumerate() {
                let bins = fed.transform(b);
                fed.process_bins(i as u64, &bins, &mut out);
                for (g, o) in got.iter_mut().zip(&out) {
                    g.extend_from_slice(o);
                }
            }
            fed.flush(&mut out);
            assert!(out.iter().all(Vec::is_empty), "a shared-spectrum front end flushes nothing");
            for (g, w) in got.iter().zip(&want) {
                // Both cover every input sample; the padding after differs.
                let k = w.len().min(g.len());
                assert!(k as f64 >= x.len() as f64 * r / fs, "{k}");
                assert_eq!(&g[..k], &w[..k], "at {r} S/s");
            }
        }
    }

    /// A plan built by hand whose overlap is the whole block, or more, is
    /// refused: such a front end would never take new input.
    #[test]
    fn a_plan_overlapping_its_whole_block_is_refused() {
        for v in [20_000, 20_001, 40_000] {
            let plan = FastConvPlan { input_rate: 2_400_000.0, n: 20_000, v };
            let r = FastConvDdc::with_plan(plan, 24_000.0, &[0.0], 5_000.0);
            assert!(r.is_err(), "v = {v} accepted");
        }
        // The planner's own choice still builds.
        let plan = FastConvPlan { input_rate: 2_400_000.0, n: 20_000, v: 5_000 };
        assert!(FastConvDdc::with_plan(plan, 24_000.0, &[0.0], 5_000.0).is_ok());
    }

    #[test]
    fn bin_phase_holds_past_the_i64_product() {
        // N=70000, bin 28000 (10 MS/s -> 24 kS/s, a channel at +4 MHz): bin*start passes i64::MAX after ~3.3e14
        // samples, about a year at 10 MS/s.
        let (n, bin) = (70_000i64, 28_000i64);
        for start in [-52_500i64, 0, 1, 329_000_000_000_000, 400_000_000_000_000, i64::MAX / 3] {
            let want = ((bin as i128 * start as i128).rem_euclid(n as i128)) as i64;
            assert_eq!(bin_phase(bin, start, n), want, "start {start}");
        }
        assert_eq!(bin_phase(-3, 5, 7), (-15i64).rem_euclid(7));
    }
}
