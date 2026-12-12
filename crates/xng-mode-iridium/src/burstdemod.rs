//! Iridium burst demodulator: one channelized burst window (250 kS/s) in,
//! the frames it holds out.
//!
//! Pipeline for one frame: channel low-pass → burst start from smoothed
//! power → frequency from the squared signal → RRC matched filter → FFT
//! sync search against preamble+UW references (with a retry from an earlier
//! start when the sync lands late) → phase from the sync peak → symbols
//! every 10 samples from the sync, through a decision-directed carrier loop →
//! decisions → frame end on signal loss → UW check → differential decode.
//!
//! Symbol timing comes from the sync correlation alone. The bursts are short
//! enough (at most 444 symbols) that Doppler drift of the symbol clock stays
//! around a hundredth of a symbol, so a timing loop has nothing to correct:
//! a Gardner loop here changed no output on 20,000 recorded bursts.
use num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use std::cell::RefCell;
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};
use std::sync::Arc;

/// Lowest absolute frequency of the simplex channels.
pub const SIMPLEX_MIN_HZ: f64 = 1_626_000_000.0;

/// One demodulated frame.
pub struct Frame {
    /// Window sample index of the unique word's first symbol.
    pub uw_pos: f64,
    /// Bits from the access code on, two per symbol, iridium-toolkit pair order.
    pub bits: Vec<u8>,
    /// Frequency offset of the frame from the window's centre, Hz.
    pub cfo_hz: f64,
    /// Window sample index just past the frame's last symbol.
    pub end: usize,
}

type C32 = Complex<f32>;
type C64 = Complex<f64>;

const SAMPLE_RATE: f64 = 250_000.0;
const SYMBOL_RATE: f64 = 25_000.0;
/// Samples per symbol.
const SPS: usize = 10;
const PRE_SHORT: usize = 16;
const PRE_LONG: usize = 64;
const UW_LEN: usize = 12;
/// Unique words, absolute quarter turns.
const UW_DL: [u8; UW_LEN] = [0, 2, 2, 2, 2, 0, 0, 0, 2, 0, 0, 2];
const UW_UL: [u8; UW_LEN] = [2, 2, 0, 0, 0, 2, 0, 0, 2, 0, 2, 2];

/// Channel noise filter: cutoff and transition width, Hz.
const CHAN_CUTOFF_HZ: f64 = 20_000.0;
const CHAN_TRANSITION_HZ: f64 = 40_000.0;
/// Burst start: two-symbol power average, its centre, 100 µs back-off.
const AVG_LEN: usize = 2 * SPS;
const AVG_CENTRE: usize = 9;
const BACKOFF: usize = 25;
const START_THRESHOLD: f32 = 0.45;
const RETRY_THRESHOLD: f32 = 0.28;
/// A start this close to the end leaves no room for a frame.
const MIN_TAIL: usize = 100;
/// Fine frequency: 256 squared samples, 16x zero padding.
const FREQ_LEN: usize = 256;
const FREQ_FFT: usize = FREQ_LEN * 16;
/// Parabolic refinement of the frequency peak. Off: on recorded bursts the
/// peak bin alone decoded more frames (the matched filter and carrier loop
/// absorb the residual), so the refinement only costs time.
const REFINE_FREQ_PEAK: bool = false;
/// Matched filter.
const MF_TAPS: usize = 51;
const ROLLOFF: f64 = 0.4;
/// Sync search: signal span searched (long preamble + UW + 8 symbols),
/// reference length (short preamble + UW), FFT size for the correlation.
const SYNC_LEN: usize = (PRE_LONG + UW_LEN + 8) * SPS;
const REF_LEN: usize = (PRE_SHORT + UW_LEN - 1) * SPS + 1;
const CORR_FFT: usize = 2048;
/// A UW later than this after the start triggers the late-sync retry.
const LATE_UW: usize = (PRE_SHORT + 8) * SPS + BACKOFF;
/// Carrier loop gain.
const PLL_GAIN: f64 = 0.2;
/// UW check limits.
const UW_HARD_MAX: u32 = 2;
const UW_SOFT_MAX: f64 = 3.0;
/// Multi-frame search limits.
const MULTI_MAX_ATTEMPTS: usize = 8;
const MULTI_LOOKAHEAD: usize = 1000; // 4 ms

/// Frame length limits for a band, in symbols from the UW's first symbol.
#[derive(Clone, Copy, Debug)]
struct Band {
    min_syms: usize,
    max_syms: usize,
}

const DUPLEX: Band = Band { min_syms: 131, max_syms: 191 };
const SIMPLEX: Band = Band { min_syms: 80, max_syms: 444 };

/// Longest frame the band at absolute frequency `freq_hz` allows, symbols
/// (None: frequency unknown, the duplex limits).
pub(crate) fn max_frame_symbols(freq_hz: Option<f64>) -> usize {
    band_for(freq_hz).max_syms
}

fn band_for(freq_hz: Option<f64>) -> Band {
    if freq_hz.is_some_and(|f| f >= SIMPLEX_MIN_HZ) {
        SIMPLEX
    } else {
        DUPLEX
    }
}

// ---------------------------------------------------------------- filters

/// Windowed-sinc low-pass with a 4-term Blackman-Harris window and unity
/// DC gain. Length 4/(transition/rate) = 25 taps; on recorded bursts 25
/// decoded better than the 27 of the 92 dB attenuation rule.
fn channel_taps() -> Vec<f32> {
    let n = ((4.0 * SAMPLE_RATE / CHAN_TRANSITION_HZ).round() as usize) | 1;
    let fc = CHAN_CUTOFF_HZ / SAMPLE_RATE;
    let mid = (n - 1) as f64 / 2.0;
    let (a0, a1, a2, a3) = (0.35875, 0.48829, 0.14128, 0.01168);
    let mut h: Vec<f64> = (0..n)
        .map(|i| {
            let m = i as f64 - mid;
            let sinc = if m == 0.0 { 2.0 * fc } else { (TAU * fc * m).sin() / (PI * m) };
            let x = TAU * i as f64 / (n - 1) as f64;
            sinc * (a0 - a1 * x.cos() + a2 * (2.0 * x).cos() - a3 * (3.0 * x).cos())
        })
        .collect();
    let sum: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= sum);
    h.into_iter().map(|v| v as f32).collect()
}

/// Raised-cosine pulse (not root), peak 1 at t = 0; `t` in symbols.
fn raised_cosine(t: f64, beta: f64) -> f64 {
    let sinc = |t: f64| if t.abs() < 1e-12 { 1.0 } else { (PI * t).sin() / (PI * t) };
    let d = 1.0 - (2.0 * beta * t).powi(2);
    if d.abs() < 1e-9 {
        FRAC_PI_4 * sinc(1.0 / (2.0 * beta)) // limit at t = ±1/(2β)
    } else {
        sinc(t) * (PI * beta * t).cos() / d
    }
}

/// Centred FIR over `x` (zero outside it), for output indices `range`,
/// appended to `out`: `out[i] = Σ h[j]·x[i + j − n/2]`. Works on split real
/// and imaginary planes one tap at a time, a form the compiler vectorizes.
fn fir_centred(x: &[C32], h: &[f32], range: std::ops::Range<usize>, out: &mut Vec<C32>) {
    thread_local! {
        static PLANES: RefCell<[Vec<f32>; 4]> = const { RefCell::new([Vec::new(), Vec::new(), Vec::new(), Vec::new()]) };
    }
    if range.is_empty() {
        return;
    }
    let half = h.len() / 2;
    let m = range.len();
    PLANES.with(|p| {
        let [xr, xi, yr, yi] = &mut *p.borrow_mut();
        // Input samples range.start − half .. range.end + half, zero-padded.
        let lo = range.start as isize - half as isize;
        let len = m + h.len() - 1;
        xr.clear();
        xr.resize(len, 0.0);
        xi.clear();
        xi.resize(len, 0.0);
        // The part of x the window covers; the rest stays zero.
        let a = lo.max(0) as usize;
        let b = ((lo + len as isize).max(0) as usize).min(x.len());
        if a < b {
            let at = (a as isize - lo) as usize;
            for ((r, i), v) in xr[at..at + (b - a)].iter_mut().zip(&mut xi[at..at + (b - a)]).zip(&x[a..b]) {
                *r = v.re;
                *i = v.im;
            }
        }
        yr.clear();
        yr.resize(m, 0.0);
        yi.clear();
        yi.resize(m, 0.0);
        // Blocks of outputs whose accumulators stay in registers across all
        // the taps; each output still adds its taps in order 0, 1, 2, ...
        const B: usize = 32;
        let full = m / B * B;
        for base in (0..full).step_by(B) {
            let (mut ar, mut ai) = ([0.0f32; B], [0.0f32; B]);
            for (j, &tap) in h.iter().enumerate() {
                let vr: &[f32; B] = xr[base + j..base + j + B].try_into().unwrap();
                let vi: &[f32; B] = xi[base + j..base + j + B].try_into().unwrap();
                for l in 0..B {
                    ar[l] += tap * vr[l];
                    ai[l] += tap * vi[l];
                }
            }
            yr[base..base + B].copy_from_slice(&ar);
            yi[base..base + B].copy_from_slice(&ai);
        }
        for o in full..m {
            let (mut r, mut i) = (0.0f32, 0.0f32);
            for (j, &tap) in h.iter().enumerate() {
                r += tap * xr[o + j];
                i += tap * xi[o + j];
            }
            yr[o] = r;
            yi[o] = i;
        }
        out.extend(yr.iter().zip(yi.iter()).map(|(&r, &i)| C32::new(r, i)));
    });
}

// ------------------------------------------------------------- workspace

/// Filters, FFT plans and buffers, built once per thread and reused.
struct Work {
    chan_taps: Vec<f32>,
    mf_taps: Vec<f32>,
    blackman: Vec<f32>,
    fft_freq: Arc<dyn Fft<f32>>,
    fft_corr: Arc<dyn Fft<f32>>,
    ifft_corr: Arc<dyn Fft<f32>>,
    /// Conjugated spectra of the downlink and uplink sync references.
    ref_spec: [Vec<C32>; 2],
    scratch: Vec<C32>,
    /// Channel-filtered window.
    filt: Vec<C32>,
    smooth: Vec<f32>,
    /// Derotated signal from the current start, and its matched-filter
    /// output (computed lazily, so it may be shorter).
    rot: Vec<C32>,
    mf: Vec<C32>,
    fbuf: Vec<C32>,
    sig_spec: Vec<C32>,
    cbuf: Vec<C32>,
    syms: Vec<Sym>,
}

impl Work {
    fn new() -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let fft_freq = planner.plan_fft_forward(FREQ_FFT);
        let fft_corr = planner.plan_fft_forward(CORR_FFT);
        let ifft_corr = planner.plan_fft_inverse(CORR_FFT);
        let blackman = (0..FREQ_LEN)
            .map(|i| {
                let x = TAU * i as f64 / (FREQ_LEN - 1) as f64;
                (0.42 - 0.5 * x.cos() + 0.08 * (2.0 * x).cos()) as f32
            })
            .collect();
        let scratch_len = fft_freq
            .get_inplace_scratch_len()
            .max(fft_corr.get_inplace_scratch_len())
            .max(ifft_corr.get_inplace_scratch_len());
        let mut scratch = vec![C32::default(); scratch_len];
        let ref_spec = [&UW_DL, &UW_UL].map(|uw| {
            let mut r = sync_reference(uw);
            r.resize(CORR_FFT, C32::default());
            fft_corr.process_with_scratch(&mut r, &mut scratch);
            r.iter_mut().for_each(|v| *v = v.conj());
            r
        });
        Work {
            chan_taps: channel_taps(),
            mf_taps: crate::modulate::rrc_taps(SPS as f64, MF_TAPS, ROLLOFF),
            blackman,
            fft_freq,
            fft_corr,
            ifft_corr,
            ref_spec,
            scratch,
            filt: Vec::new(),
            smooth: Vec::new(),
            rot: Vec::new(),
            mf: Vec::new(),
            fbuf: vec![C32::default(); FREQ_FFT],
            sig_spec: vec![C32::default(); CORR_FFT],
            cbuf: vec![C32::default(); CORR_FFT],
            syms: Vec::new(),
        }
    }

    /// Make sure the matched-filter output covers `0..end` (relative to the
    /// current start).
    fn extend_mf(&mut self, end: usize) {
        let end = end.min(self.rot.len());
        if end > self.mf.len() {
            let from = self.mf.len();
            fir_centred(&self.rot, &self.mf_taps, from..end, &mut self.mf);
        }
    }
}

thread_local! {
    static WORK: RefCell<Work> = RefCell::new(Work::new());
}

/// Sync reference: short preamble + UW as impulses every symbol (phase 0
/// = 1+j, phase 2 = −1−j), shaped by a centred 51-tap raised cosine.
fn sync_reference(uw: &[u8; UW_LEN]) -> Vec<C32> {
    let uplink = uw == &UW_UL;
    let syms = (0..PRE_SHORT).map(|k| if uplink && k % 2 == 0 { 2 } else { 0 }).chain(uw.iter().copied());
    let mut imp = vec![C32::default(); REF_LEN];
    for (k, s) in syms.enumerate() {
        imp[k * SPS] = if s == 0 { C32::new(1.0, 1.0) } else { C32::new(-1.0, -1.0) };
    }
    let half = MF_TAPS / 2;
    let rc: Vec<f32> = (0..MF_TAPS)
        .map(|i| raised_cosine((i as f64 - half as f64) / SPS as f64, ROLLOFF) as f32)
        .collect();
    let mut out = Vec::with_capacity(REF_LEN);
    fir_centred(&imp, &rc, 0..REF_LEN, &mut out);
    out
}

// ---------------------------------------------------------- acquisition

/// Two-symbol moving average of |x|²: value `i` is the mean of `i..i+20`.
fn smoothed_power(x: &[C32], out: &mut Vec<f32>) {
    out.clear();
    if x.len() < AVG_LEN {
        return;
    }
    // The running sum's steps (new power minus the one leaving) are
    // computed first, vectorized; only the sum itself is a serial chain.
    // Same operations in the same order as stepping one sample at a time.
    let mut acc: f64 = x[..AVG_LEN].iter().map(|s| s.norm_sqr() as f64).sum();
    let n = x.len() - AVG_LEN + 1;
    out.resize(n, 0.0);
    out[0] = (acc / AVG_LEN as f64) as f32;
    let steps = x[AVG_LEN..].iter().zip(&x[..x.len() - AVG_LEN]).map(|(a, b)| a.norm_sqr() as f64 - b.norm_sqr() as f64);
    for (o, d) in out[1..].iter_mut().zip(steps) {
        acc += d;
        *o = (acc / AVG_LEN as f64) as f32;
    }
}

/// Burst start: first crossing of `threshold`·peak, moved to the
/// average's centre and backed off 100 µs.
fn burst_start(smooth: &[f32], threshold: f32) -> Option<usize> {
    let peak = smooth.iter().copied().fold(0.0f32, f32::max);
    if peak <= 0.0 {
        return None;
    }
    let idx = smooth.iter().position(|&v| v >= threshold * peak)?;
    Some(if idx == 0 { 0 } else { (idx + AVG_CENTRE).saturating_sub(BACKOFF) })
}

/// Frequency offset, cycles/sample: the squared preamble/UW is a tone at
/// twice the offset; find it with a Blackman-windowed, zero-padded FFT.
fn fine_frequency(w: &mut Work, seg: &[C32]) -> f64 {
    let n = seg.len().min(FREQ_LEN);
    let buf = &mut w.fbuf;
    buf.fill(C32::default());
    for i in 0..n {
        buf[i] = seg[i] * seg[i] * w.blackman[i];
    }
    w.fft_freq.process_with_scratch(buf, &mut w.scratch);
    let (mut k, mut best) = (0usize, -1.0f32);
    for (i, v) in buf.iter().enumerate() {
        let p = v.norm_sqr();
        if p > best {
            best = p;
            k = i;
        }
    }
    let mut bin = k as f64;
    if REFINE_FREQ_PEAK {
        let y0 = buf[(k + FREQ_FFT - 1) % FREQ_FFT].norm_sqr() as f64;
        let y2 = buf[(k + 1) % FREQ_FFT].norm_sqr() as f64;
        let den = y0 - 2.0 * best as f64 + y2;
        if den != 0.0 {
            bin += 0.5 * (y0 - y2) / den;
        }
    }
    if bin > (FREQ_FFT / 2) as f64 {
        bin -= FREQ_FFT as f64;
    }
    bin / FREQ_FFT as f64 / 2.0
}

/// Multiply by e^{−j2π·f·n}, phase 0 at the first sample.
fn derotate(seg: &[C32], f: f64, out: &mut Vec<C32>) {
    out.clear();
    out.reserve(seg.len());
    // Eight phasors a sample apart, each stepping eight samples: independent
    // multiplies instead of one dependent chain, written into place.
    const L: usize = 8;
    let step = C64::from_polar(1.0, -TAU * f);
    let step_l = C64::from_polar(1.0, -TAU * f * L as f64);
    let mut ph = [C64::new(1.0, 0.0); L];
    for l in 1..L {
        ph[l] = ph[l - 1] * step;
    }
    out.resize(seg.len(), C32::default());
    let (oc, orest) = out.as_chunks_mut::<L>();
    let (sc, srest) = seg.as_chunks::<L>();
    for (c, (o, s)) in oc.iter_mut().zip(sc).enumerate() {
        for l in 0..L {
            o[l] = s[l] * C32::new(ph[l].re as f32, ph[l].im as f32);
            ph[l] *= step_l;
        }
        if c % 32 == 31 {
            for p in &mut ph {
                *p /= p.norm();
            }
        }
    }
    for ((o, s), p) in orest.iter_mut().zip(srest).zip(&ph) {
        *o = s * C32::new(p.re as f32, p.im as f32);
    }
}

/// Result of the sync search: UW position relative to the start and the
/// correlation peak (its phase sets the carrier phase).
#[derive(Clone, Copy)]
struct Sync {
    uw: usize,
    peak: C32,
}

/// Sync search: FFT cross-correlation of the first 840 matched-filter
/// samples against both references; the larger peak wins (downlink on a tie).
fn sync_search(w: &mut Work, total_len: usize) -> Option<Sync> {
    let n = w.mf.len().min(SYNC_LEN);
    let spec = &mut w.sig_spec;
    spec.fill(C32::default());
    spec[..n].copy_from_slice(&w.mf[..n]);
    w.fft_corr.process_with_scratch(spec, &mut w.scratch);
    // Lags whose last reference sample falls on one of the n samples.
    let lo = -(REF_LEN as i64 - 1);
    let hi = n as i64 - REF_LEN as i64;
    let mut best: Option<(f32, i64, C32)> = None;
    for r in &w.ref_spec {
        for (c, (s, r)) in w.cbuf.iter_mut().zip(spec.iter().zip(r)) {
            *c = s * r;
        }
        w.ifft_corr.process_with_scratch(&mut w.cbuf, &mut w.scratch);
        for lag in lo..=hi {
            let c = w.cbuf[lag.rem_euclid(CORR_FFT as i64) as usize];
            let p = c.norm_sqr();
            if best.is_none_or(|b| p > b.0) {
                best = Some((p, lag, c));
            }
        }
    }
    let (_, lag, peak) = best?;
    let uw = lag + (PRE_SHORT * SPS) as i64;
    if uw < 0 || uw as usize >= total_len {
        return None;
    }
    Some(Sync { uw: uw as usize, peak })
}

/// An acquisition from one start index.
#[derive(Clone, Copy)]
struct Acq {
    start: usize,
    /// Frequency offset, cycles/sample.
    freq: f64,
    sync: Sync,
}

/// Steps 3–5 from `start`: frequency, derotation, matched filter over the
/// sync span, sync search. Leaves `w.rot` and `w.mf` relative to `start`.
fn acquire(w: &mut Work, filt: &[C32], start: usize) -> Option<Acq> {
    let seg = &filt[start..];
    let freq = fine_frequency(w, seg);
    derotate(seg, freq, &mut w.rot);
    w.mf.clear();
    w.extend_mf(SYNC_LEN);
    let sync = sync_search(w, seg.len())?;
    Some(Acq { start, freq, sync })
}

/// Steps 2–6: burst start, acquisition, late-sync retry.
///
/// With `reanchor` (later multi-frame attempts), a UW that is still late
/// gets one more acquisition from just before its short preamble. There the
/// start often lands in the tail of the previous frame, whose data spoils
/// the squared-signal frequency estimate.
fn acquire_with_retry(w: &mut Work, filt: &[C32], reanchor: bool) -> Option<Acq> {
    smoothed_power(filt, &mut w.smooth);
    let start = burst_start(&w.smooth, START_THRESHOLD)?;
    if start + MIN_TAIL > filt.len() {
        return None;
    }
    let first = acquire(w, filt, start)?;
    if first.sync.uw <= LATE_UW {
        return Some(first);
    }
    // The UW is late: a weak uplink preamble may sit before the 0.45 start.
    let acq = match burst_start(&w.smooth, RETRY_THRESHOLD) {
        Some(early) if early + SPS <= start => match acquire(w, filt, early) {
            Some(second) if second.sync.uw <= LATE_UW => return Some(second),
            _ => acquire(w, filt, start)?, // back to the original start
        },
        _ => first,
    };
    if !reanchor {
        return Some(acq);
    }
    let anchor = (acq.start + acq.sync.uw).saturating_sub(PRE_SHORT * SPS + BACKOFF);
    if anchor > acq.start && anchor + MIN_TAIL <= filt.len() {
        match acquire(w, filt, anchor) {
            Some(near) if near.sync.uw <= LATE_UW => return Some(near),
            _ => return acquire(w, filt, acq.start),
        }
    }
    Some(acq)
}

// -------------------------------------------------------------- tracking

/// One tracked symbol.
#[derive(Clone, Copy)]
struct Sym {
    /// Carrier-corrected value.
    z: C64,
    /// Decision, quarter turns.
    q: u8,
    /// Carrier-loop total after this symbol.
    phase: f64,
    /// Position in the span.
    pos: f64,
}

/// Quadrant of a symbol.
#[inline]
fn quadrant(z: C64) -> u8 {
    match (z.re >= 0.0, z.im >= 0.0) {
        (true, true) => 0,
        (false, true) => 1,
        (false, false) => 2,
        (true, false) => 3,
    }
}

/// Wrap an angle to (−π, π].
#[inline]
fn wrap(a: f64) -> f64 {
    let a = a % TAU;
    if a > PI {
        a - TAU
    } else if a <= -PI {
        a + TAU
    } else {
        a
    }
}

/// Angle of a constellation point (45° + k·90°).
#[inline]
fn point_angle(q: u8) -> f64 {
    FRAC_PI_4 + q as f64 * FRAC_PI_2
}

/// Symbols, the carrier loop, decisions and the frame end, resumable, over a
/// span of matched-filter samples from the UW start.
struct Tracker {
    /// Next symbol's position in the span.
    pos: usize,
    phase: f64,
    max_mag: f64,
    low: usize,
    /// Puts the sync word on its nominal points.
    rot: C64,
    done: bool,
}

impl Tracker {
    fn new(peak: C32) -> Self {
        let rot = C64::from_polar(1.0, -(peak.im as f64).atan2(peak.re as f64));
        Tracker { pos: 0, phase: 0.0, max_mag: 0.0, low: 0, rot, done: false }
    }

    /// Track symbols until `syms` holds `target`, the span runs out, or the
    /// frame ends. `span` holds the samples computed so far; `span_len` is the
    /// span's full length (the stop rule uses it).
    fn run(&mut self, span: &[C32], span_len: usize, target: usize, syms: &mut Vec<Sym>) {
        while !self.done && syms.len() < target {
            // The first UW symbol is read one sample in, and every symbol
            // needs three samples after it inside the span; both measured
            // best on recorded bursts.
            let t = self.pos.max(1);
            if t + 3 >= span_len {
                self.done = true;
                break;
            }
            let y = C64::new(span[t].re as f64, span[t].im as f64);
            // Carrier loop: correct, decide, move by a fraction of the error.
            let z = y * self.rot * C64::from_polar(1.0, -self.phase);
            let q = quadrant(z);
            self.phase += PLL_GAIN * wrap(z.arg() - point_angle(q));
            syms.push(Sym { z, q, phase: self.phase, pos: t as f64 });
            // Frame end: three symbols in a row under 1/8 of the largest so far.
            let mag = y.norm();
            self.max_mag = self.max_mag.max(mag);
            if mag < self.max_mag / 8.0 {
                self.low += 1;
                if self.low == 3 {
                    syms.truncate(syms.len() - 3);
                    self.done = true;
                    break;
                }
            } else {
                self.low = 0;
            }
            self.pos += SPS;
        }
    }
}

/// UW check: hard distance ≤ 2 for either direction, else soft angular
/// distance ≤ 3 quarter turns.
fn uw_ok(syms: &[Sym]) -> bool {
    if syms.len() < UW_LEN {
        return false;
    }
    let hard = |uw: &[u8; UW_LEN]| -> u32 {
        syms.iter()
            .zip(uw)
            .map(|(s, &e)| match s.q.abs_diff(e) {
                3 => 1,
                d => d as u32,
            })
            .sum()
    };
    if hard(&UW_DL) <= UW_HARD_MAX || hard(&UW_UL) <= UW_HARD_MAX {
        return true;
    }
    let soft = |uw: &[u8; UW_LEN]| -> f64 {
        syms.iter().zip(uw).map(|(s, &e)| wrap(s.z.arg() - point_angle(e)).abs() / FRAC_PI_2).sum()
    };
    soft(&UW_DL).min(soft(&UW_UL)) <= UW_SOFT_MAX
}

/// Differential decode: quarter-turn steps through [0, 2, 3, 1], low
/// bit first.
fn diff_decode(syms: &[Sym]) -> Vec<u8> {
    const MAP: [u8; 4] = [0, 2, 3, 1];
    let mut bits = Vec::with_capacity(syms.len() * 2);
    let mut prev = 0u8;
    for s in syms {
        let m = MAP[((s.q + 4 - prev) % 4) as usize];
        bits.push(m & 1);
        bits.push(m >> 1);
        prev = s.q;
    }
    bits
}

// -------------------------------------------------------------- one frame

enum Attempt {
    /// No burst start or no UW at all.
    Nothing,
    /// A UW was found (at this index) but no frame passed.
    Rejected { uw: usize },
    Frame(Frame),
}

/// Demodulate the first frame in `filt` (channel-filtered); indices in the
/// result are relative to `filt`.
fn attempt(w: &mut Work, filt: &[C32], band: Band, reanchor: bool) -> Attempt {
    let Some(acq) = acquire_with_retry(w, filt, reanchor) else {
        return Attempt::Nothing;
    };
    let uw = acq.sync.uw;
    let uw_abs = acq.start + uw;
    // Span: at most the band's maximum, at least its minimum.
    let avail = w.rot.len() - uw;
    if avail < band.min_syms * SPS {
        return Attempt::Rejected { uw: uw_abs };
    }
    let span_len = avail.min(band.max_syms * SPS);
    // Track the UW first and check it before filtering the rest of the span:
    // most windows are false detections and stop here. The result is the same
    // as tracking the whole span, since the check sees only the first 12.
    let mut tr = Tracker::new(acq.sync.peak);
    let mut syms = std::mem::take(&mut w.syms);
    syms.clear();
    w.extend_mf(uw + (UW_LEN + 1) * SPS);
    tr.run(&w.mf[uw..], span_len, UW_LEN, &mut syms);
    let result = if !uw_ok(&syms) {
        Attempt::Rejected { uw: uw_abs }
    } else {
        w.extend_mf(uw + span_len);
        tr.run(&w.mf[uw..], span_len, band.max_syms, &mut syms);
        // The span check above counted samples; the frame may have ended
        // well inside them.
        if syms.len() < band.min_syms {
            w.syms = syms;
            return Attempt::Rejected { uw: uw_abs };
        }
        let last = syms[syms.len() - 1];
        let resid_hz = last.phase / TAU * SYMBOL_RATE / syms.len() as f64;
        Attempt::Frame(Frame {
            uw_pos: uw_abs as f64,
            bits: diff_decode(&syms),
            cfo_hz: acq.freq * SAMPLE_RATE + resid_hz,
            end: uw_abs + last.pos as usize + 1,
        })
    };
    w.syms = syms;
    result
}

/// Demodulate a burst window. `freq_hz` is the window centre's absolute
/// frequency, which picks the band's frame-length limits (None: unknown, the
/// duplex limits); `multi` looks for further frames after the first.
pub fn demod_burst(x: &[Complex<f32>], freq_hz: Option<f64>, multi: bool) -> Vec<Frame> {
    WORK.with(|w| demod_window(&mut w.borrow_mut(), x, freq_hz, multi))
}

fn demod_window(w: &mut Work, x: &[C32], freq_hz: Option<f64>, multi: bool) -> Vec<Frame> {
    let band = band_for(freq_hz);
    let mut frames = Vec::new();
    // Channel noise filter over the whole window, once.
    let mut filt = std::mem::take(&mut w.filt);
    filt.clear();
    fir_centred(x, &w.chan_taps, 0..x.len(), &mut filt);

    let peak_sample = if multi { x.iter().map(|s| s.norm_sqr()).fold(0.0f32, f32::max) } else { 0.0 };
    let min_left = (PRE_SHORT + band.min_syms) * SPS;
    let lookahead = MULTI_LOOKAHEAD + (PRE_LONG + band.max_syms + 32) * SPS;
    let mut pos = 0usize;
    for n_attempt in 0..MULTI_MAX_ATTEMPTS {
        let end = if n_attempt == 0 {
            x.len()
        } else {
            // Later attempts: stop when too little is left or it's quiet.
            if !multi || x.len().saturating_sub(pos) < min_left {
                break;
            }
            let end = (pos + lookahead).min(x.len());
            if symbol_peak_power(&x[pos..end]) < peak_sample / 64.0 {
                break;
            }
            end
        };
        let next = match attempt(w, &filt[pos..end], band, n_attempt > 0) {
            Attempt::Nothing => break,
            Attempt::Frame(mut f) => {
                f.uw_pos += pos as f64;
                f.end += pos;
                let next = f.end.saturating_sub(PRE_SHORT * SPS);
                frames.push(f);
                next
            }
            Attempt::Rejected { uw } => pos + (uw + band.min_syms * SPS).saturating_sub(PRE_SHORT * SPS),
        };
        if next <= pos {
            break;
        }
        pos = next;
    }
    w.filt = filt;
    frames
}

/// Peak of the one-symbol moving average of |x|².
fn symbol_peak_power(x: &[C32]) -> f32 {
    if x.len() < SPS {
        return 0.0;
    }
    let mut acc: f32 = x[..SPS].iter().map(|s| s.norm_sqr()).sum();
    let mut best = acc;
    for i in SPS..x.len() {
        acc += x[i].norm_sqr() - x[i - SPS].norm_sqr();
        best = best.max(acc);
    }
    best / SPS as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{symbol_reverse, ACCESS_DL, ACCESS_UL};
    use crate::modulate::bits_to_symbols;

    const CENTRE: f64 = 1_622_000_000.0;

    /// Small deterministic generator (xorshift64*), uniform and Gaussian.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
        }
        fn gauss(&mut self) -> f64 {
            let (u, v) = (self.next().max(1e-300), self.next());
            (-2.0 * u.ln()).sqrt() * (TAU * v).cos()
        }
        fn bits(&mut self, n: usize) -> Vec<u8> {
            (0..n).map(|_| (self.next() < 0.5) as u8).collect()
        }
    }

    /// Continuous-time root-raised-cosine pulse, `t` in symbols.
    fn rrc(t: f64, b: f64) -> f64 {
        if t.abs() < 1e-9 {
            return 1.0 - b + 4.0 * b / PI;
        }
        if (t.abs() - 1.0 / (4.0 * b)).abs() < 1e-9 {
            return (b / 2f64.sqrt()) * ((1.0 + 2.0 / PI) * (PI / (4.0 * b)).sin() + (1.0 - 2.0 / PI) * (PI / (4.0 * b)).cos());
        }
        ((PI * t * (1.0 - b)).sin() + 4.0 * b * t * (PI * t * (1.0 + b)).cos()) / (PI * t * (1.0 - (4.0 * b * t).powi(2)))
    }

    struct Burst {
        uplink: bool,
        long_preamble: bool,
        /// Frame bits from the access code on.
        bits: Vec<u8>,
        /// Fractional delay of the symbol clock, samples.
        delay: f64,
        freq_hz: f64,
        /// Samples before the burst begins.
        lead: usize,
    }

    /// Frame bits: access code + `payload_syms` random symbols.
    fn frame_bits(uplink: bool, payload_syms: usize, rng: &mut Rng) -> Vec<u8> {
        let mut b = if uplink { ACCESS_UL.to_vec() } else { ACCESS_DL.to_vec() };
        b.extend(rng.bits(payload_syms * 2));
        b
    }

    /// Add the burst into `x` (amplitude 1e-3, about a real capture's level).
    fn add_burst(x: &mut [C32], b: &Burst) {
        let npre = if b.long_preamble { PRE_LONG } else { PRE_SHORT };
        let mut syms: Vec<u8> = (0..npre).map(|k| if b.uplink && k % 2 == 0 { 2 } else { 0 }).collect();
        syms.extend(bits_to_symbols(&symbol_reverse(&b.bits)));
        let amp = 1e-3;
        for (n, out) in x.iter_mut().enumerate() {
            let tn = (n as f64 - b.lead as f64 - b.delay) / SPS as f64;
            let k0 = (tn - 8.0).ceil().max(0.0) as usize;
            let k1 = ((tn + 8.0).floor() as i64).min(syms.len() as i64 - 1);
            let mut acc = C64::default();
            for k in k0 as i64..=k1 {
                let s = C64::from_polar(1.0, point_angle(syms[k as usize]));
                acc += s * rrc(tn - k as f64, ROLLOFF);
            }
            let ph = TAU * b.freq_hz * n as f64 / SAMPLE_RATE;
            let v = acc * C64::from_polar(amp / 3.0, ph);
            *out += C32::new(v.re as f32, v.im as f32);
        }
    }

    fn add_noise(x: &mut [C32], sigma: f64, rng: &mut Rng) {
        for v in x.iter_mut() {
            *v += C32::new((sigma * rng.gauss()) as f32, (sigma * rng.gauss()) as f32);
        }
    }

    fn burst(uplink: bool, bits: Vec<u8>) -> Burst {
        Burst { uplink, long_preamble: false, bits, delay: 0.0, freq_hz: 0.0, lead: 400 }
    }

    /// Window long enough for the frame plus a quiet tail.
    fn window_for(b: &Burst) -> Vec<C32> {
        let npre = if b.long_preamble { PRE_LONG } else { PRE_SHORT };
        vec![C32::default(); b.lead + (npre + b.bits.len() / 2 + 40) * SPS]
    }

    fn run(b: &Burst, sigma: f64, seed: u64) -> Vec<Frame> {
        let mut x = window_for(b);
        add_burst(&mut x, b);
        add_noise(&mut x, sigma, &mut Rng(seed));
        demod_burst(&x, Some(CENTRE), false)
    }

    /// Bit errors over the transmitted frame; missing bits count as errors.
    /// Extra symbols after the frame (the end rule running into noise) don't.
    fn bit_errors(want: &[u8], got: &[u8]) -> usize {
        want.iter().zip(got).filter(|(a, b)| a != b).count() + want.len().saturating_sub(got.len())
    }

    #[test]
    fn clean_downlink_and_uplink() {
        let mut rng = Rng(1);
        for uplink in [false, true] {
            let b = burst(uplink, frame_bits(uplink, 150, &mut rng));
            let f = run(&b, 0.0, 2);
            assert_eq!(f.len(), 1, "uplink={uplink}");
            assert_eq!(f[0].bits, b.bits, "uplink={uplink}");
            let access: &[u8] = if uplink { ACCESS_UL } else { ACCESS_DL };
            assert_eq!(&f[0].bits[..24], access);
            assert!(f[0].cfo_hz.abs() < 50.0, "cfo {}", f[0].cfo_hz);
        }
    }

    #[test]
    fn long_preamble() {
        let mut rng = Rng(3);
        let mut b = burst(false, frame_bits(false, 150, &mut rng));
        b.long_preamble = true;
        let f = run(&b, 0.0, 4);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].bits, b.bits);
    }

    #[test]
    fn frequency_offsets() {
        let mut rng = Rng(5);
        for hz in [-5000.0, -2000.0, 2000.0, 5000.0] {
            for uplink in [false, true] {
                let mut b = burst(uplink, frame_bits(uplink, 150, &mut rng));
                b.freq_hz = hz;
                let f = run(&b, 0.0, 6);
                assert_eq!(f.len(), 1, "{hz} Hz uplink={uplink}");
                assert_eq!(f[0].bits, b.bits, "{hz} Hz uplink={uplink}");
                assert!((f[0].cfo_hz - hz).abs() < 30.0, "{hz} Hz: cfo {}", f[0].cfo_hz);
            }
        }
    }

    #[test]
    fn fractional_timing() {
        let mut rng = Rng(7);
        for delay in [0.3, 0.7] {
            for uplink in [false, true] {
                let mut b = burst(uplink, frame_bits(uplink, 150, &mut rng));
                b.delay = delay;
                let f = run(&b, 0.0, 8);
                assert_eq!(f.len(), 1, "delay {delay}");
                assert_eq!(f[0].bits, b.bits, "delay {delay} uplink={uplink}");
            }
        }
    }

    /// Bit errors against Es/N0. Printed (run with --nocapture); asserts only
    /// that some SNR is error-free and that errors fall as SNR rises.
    #[test]
    fn noise_sweep() {
        let mut rng = Rng(9);
        // Measure signal power per sample of a clean burst to set Es/N0.
        let b0 = burst(false, frame_bits(false, 150, &mut rng));
        let mut x0 = window_for(&b0);
        add_burst(&mut x0, &b0);
        let span = &x0[b0.lead..b0.lead + (PRE_SHORT + 162) * SPS];
        let p_sig = span.iter().map(|v| v.norm_sqr() as f64).sum::<f64>() / span.len() as f64;
        let mut curve = Vec::new();
        for esn0 in (4..=20).step_by(2) {
            // Es/N0 = P·SPS / N0, complex noise variance N0 = 2σ².
            let n0 = p_sig * SPS as f64 / 10f64.powf(esn0 as f64 / 10.0);
            let sigma = (n0 / 2.0).sqrt();
            let (mut errs, mut total, mut missed, mut long) = (0usize, 0usize, 0usize, 0usize);
            for trial in 0..20 {
                let mut b = burst(trial % 2 == 1, frame_bits(trial % 2 == 1, 150, &mut rng));
                b.delay = rng.next();
                b.freq_hz = (rng.next() - 0.5) * 4000.0;
                let f = run(&b, sigma, 100 + trial as u64);
                total += b.bits.len();
                match f.first() {
                    Some(fr) => {
                        long += (fr.bits.len() > b.bits.len()) as usize;
                        errs += bit_errors(&b.bits, &fr.bits);
                    }
                    None => {
                        missed += 1;
                        errs += b.bits.len() / 2;
                    }
                }
            }
            let ber = errs as f64 / total as f64;
            println!("Es/N0 {esn0:2} dB: BER {ber:.2e} ({errs} of {total} bits, {missed} frames missed, {long} ran past the end)");
            curve.push(ber);
        }
        assert!(curve.iter().any(|&b| b == 0.0), "no error-free SNR: {curve:?}");
        assert!(curve.first() > curve.last());
        assert!(curve.windows(3).all(|w| w[2] <= w[0]), "errors don't fall with SNR: {curve:?}");
    }

    #[test]
    fn noise_only_window() {
        for seed in 0..20 {
            let mut x = vec![C32::default(); 3554];
            add_noise(&mut x, 3e-4, &mut Rng(1000 + seed));
            assert!(demod_burst(&x, Some(CENTRE), false).is_empty(), "seed {seed}");
            assert!(demod_burst(&x, Some(CENTRE), true).is_empty(), "seed {seed} multi");
        }
    }

    #[test]
    fn truncated_window() {
        // Cut 20 symbols into the payload: below the duplex minimum.
        let mut rng = Rng(11);
        let b = burst(false, frame_bits(false, 150, &mut rng));
        let mut x = window_for(&b);
        add_burst(&mut x, &b);
        x.truncate(b.lead + (PRE_SHORT + UW_LEN + 20) * SPS);
        add_noise(&mut x, 1e-5, &mut Rng(12));
        assert!(demod_burst(&x, Some(CENTRE), false).is_empty());
        assert!(demod_burst(&x, Some(CENTRE), true).is_empty());
    }

    #[test]
    fn short_burst() {
        // 20 payload symbols, then silence: below the duplex minimum whether
        // the window ends with the burst or runs on past it.
        let mut rng = Rng(15);
        let b = burst(false, frame_bits(false, 20, &mut rng));
        for pad in [0, 200] {
            let mut x = window_for(&b);
            x.resize(x.len() + pad * SPS, C32::default());
            add_burst(&mut x, &b);
            add_noise(&mut x, 1e-5, &mut Rng(16));
            assert!(demod_burst(&x, Some(CENTRE), false).is_empty(), "pad {pad}");
            assert!(demod_burst(&x, Some(CENTRE), true).is_empty(), "pad {pad} multi");
        }
    }

    #[test]
    fn multi_back_to_back() {
        let mut rng = Rng(13);
        let a = burst(false, frame_bits(false, 150, &mut rng));
        let mut b = burst(false, frame_bits(false, 170, &mut rng));
        // The second burst starts 5 symbols after the first ends.
        b.lead = a.lead + (PRE_SHORT + 162 + 5) * SPS;
        b.freq_hz = 300.0;
        let mut x = window_for(&b);
        add_burst(&mut x, &a);
        add_burst(&mut x, &b);
        add_noise(&mut x, 2e-5, &mut Rng(14));
        let one = demod_burst(&x, Some(CENTRE), false);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].bits, a.bits);
        let f = demod_burst(&x, Some(CENTRE), true);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].bits, a.bits);
        assert_eq!(f[1].bits, b.bits);
        assert!(f[1].uw_pos > f[0].end as f64);
    }

    #[test]
    fn simplex_band_lengths() {
        // A 300-symbol frame on a simplex channel decodes in full; the same
        // frame on duplex is cut at 191 symbols.
        let mut rng = Rng(15);
        let mut b = burst(false, frame_bits(false, 288, &mut rng));
        b.long_preamble = true;
        let mut x = window_for(&b);
        add_burst(&mut x, &b);
        let s = demod_burst(&x, Some(SIMPLEX_MIN_HZ + 500_000.0), false);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].bits, b.bits);
        let d = demod_burst(&x, Some(CENTRE), false);
        assert_eq!(d[0].bits.len(), 2 * DUPLEX.max_syms);
        assert_eq!(d[0].bits[..], b.bits[..2 * DUPLEX.max_syms]);
    }
}
