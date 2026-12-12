//! Wideband Iridium front end: FFT burst detection across the whole
//! capture (gr-iridium's architecture — facts from iridium-sniffer's
//! ARCHITECTURE.md, GPL, facts only: sliding FFT with per-bin adaptive
//! noise floor, ~40 kHz burst grouping, per-burst downmix to the 250 kHz
//! channel rate) feeding the existing single-channel demodulator.

use crate::demod::IridiumDemod;
use crate::CHANNEL_RATE;
use num_complex::Complex;
use rustfft::Fft;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use xng_dsp::Ddc;

/// Detection threshold in dB over the noise-floor mean. gr-iridium's
/// fft_burst_tagger defaults to 7 dB, but measured on the off-air capture a
/// 7 dB threshold *hurts* xng: the extra weak/noise detections each claim a
/// ±burst_width mask and starve the real bursts, and a no-gate single-shot
/// can't convert them — IDA fell 424→285 from 16→11 dB. xng's per-peak +
/// single-shot pipeline wants ~16 dB; tune with XNG_IRIDIUM_THRESHOLD_DB.
const THRESHOLD_DB: f32 = 16.0;
/// Frames averaged into the noise-floor baseline (gr-iridium history_size). A
/// true windowed mean (vs an EMA) has low frame-to-frame variance, so a 7 dB
/// threshold detects weak bursts without the noise an EMA produced at low
/// thresholds.
const HISTORY: usize = 512;
/// Blackman window equivalent noise bandwidth (gr-iridium fft_burst_tagger).
const ENBW: f32 = 1.72;
/// Burst spectral width for the detection mask (gr-iridium fft_burst_tagger
/// default). Each detected burst masks ±BURST_WIDTH_HZ/2 so neighbouring
/// duplex channels (~41.7 kHz apart) are detected separately, not merged.
const BURST_WIDTH_HZ: f32 = 40_000.0;
/// Frames to average into the noise floor before detecting. Seeding the
/// floor from a single frame (its random per-bin magnitude) leaves many
/// bins initialized near a noise null, so for the EMA's whole settling
/// time those bins read tens of dB "hot" and fire spuriously — fatal at
/// the larger FFTs of higher capture rates. A short warmup mean fixes
/// the floor before any detection. 64 frames ≈ 33 ms, well before the
/// first real burst.
const WARMUP_FRAMES: u64 = 64;
/// Bins either side of DC (bin 0) on which no burst opens.
const DC_NOTCH_BINS: usize = 3;
/// Uplink sideband pairing: partner distance, minimum strength relative to
/// the peak (−6 dB), and how deep the carrier between them must dip.
const SIDEBAND_MIN_HZ: f64 = 23_000.0;
const SIDEBAND_MAX_HZ: f64 = 27_000.0;
const SIDEBAND_MIN_RATIO: f32 = 0.25;
const SIDEBAND_DIP_RATIO: f32 = 0.5;
/// Maximum burst duration in seconds.
const MAX_BURST_S: f64 = 0.092;
/// Time to keep capturing after the burst leaves the detector. gr-iridium uses
/// 16 ms; xng goes to 24 ms because it also keeps the burst's *detection* alive
/// that much longer (the finish test below uses POST_S), bridging the short
/// TDMA gaps so the multi-frame demod catches adjacent frames in one window.
/// Measured: 12→24 ms lifts 300s CRC-OK IDA 463→489 (beyond 24 ms total IDA
/// still rises but CRC-OK plateaus). Tunable via XNG_IRIDIUM_POST_MS.
const POST_S: f64 = 0.024;
/// burstdemod windows: hold after the last active frame, detector frames
/// before the first detection, the frames a window spans at least before the
/// frame itself, and frames past the last detection.
const BD_HOLD_S: f64 = 0.016;
const BD_PRE_FRAMES: u64 = 2;
const BD_SPAN_FRAMES: u64 = 5;
const BD_TAIL_FRAMES: u64 = 8;
/// Long preamble, symbols.
const PRE_LONG_SYMS: usize = 64;
/// Pre-burst samples to include (preamble ramp).
const PRE_S: f64 = 0.004;
/// One-sided channel passband for the per-burst DDC. gr-iridium's input_fir is
/// a *gentle* low_pass_2 (cutoff burst_width/2 ≈ 20 kHz but a 40 kHz transition,
/// so it still passes energy out past 28 kHz); xng's DDC is a sharp Blackman-
/// Harris FIR, so the cutoff that best matches gr's *effective* channel sits
/// wider than gr's nominal 20 kHz. With the 24 ms post-roll + multi-frame decode
/// capturing more of each burst, the optimum moved out to 28 kHz: re-sweeping at
/// the current config, 24→28 kHz lifts 300s CRC-OK IDA 489→495 (60s 286→293),
/// the wider channel passing more weak-burst energy. Tunable via
/// XNG_IRIDIUM_PASSBAND_HZ.
const WIDEBAND_PASSBAND_HZ: f64 = 28_000.0;
/// Seconds within which a burst with the same bits is a duplicate detection.
const DUP_WINDOW_S: f64 = 0.1;
/// Most `process` calls' worth of bursts allowed in flight on the worker
/// pool before `process` waits for them (back-pressure on the reader).
const MAX_INFLIGHT: usize = 256;

/// What the caller tags a `process` call with (sample time, signal level);
/// handed back with each burst that call finished, however late it completes.
pub type Stamp = (f64, f32);

/// Centered ("same") matched-filter convolution: output aligned to input (no
/// net group delay, symmetric taps), zero-padded at the edges.
///
/// Each output adds `x[i + k - half] * taps[k]` for the in-range `k` in
/// increasing order. Away from the edges every tap is in range, so that run
/// is computed without the per-tap bounds test (same terms, same order, so
/// the same result); only the first and last `half` outputs take the
/// checked path.
fn matched_filter(x: &[Complex<f32>], taps: &[f32]) -> Vec<Complex<f32>> {
    let n = taps.len();
    let half = n / 2;
    let checked = |i: usize| {
        let mut acc = Complex::new(0.0f32, 0.0);
        for (k, &tap) in taps.iter().enumerate() {
            let idx = i as isize + k as isize - half as isize;
            if idx >= 0 && (idx as usize) < x.len() {
                acc += x[idx as usize] * tap;
            }
        }
        acc
    };
    let mut out = Vec::with_capacity(x.len());
    // Outputs whose whole window [i - half, i - half + n) lies inside x.
    let lo = half.min(x.len());
    let hi = (x.len() + half).saturating_sub(n).max(lo).min(x.len());
    out.extend((0..lo).map(checked));
    for i in lo..hi {
        let win = &x[i - half..i - half + n];
        let mut acc = Complex::new(0.0f32, 0.0);
        for (s, &tap) in win.iter().zip(taps) {
            acc += *s * tap;
        }
        out.push(acc);
    }
    out.extend((hi..x.len()).map(checked));
    out
}

struct ActiveBurst {
    /// Center bin of the detection.
    bin: usize,
    /// First detection frame index.
    start_frame: u64,
    /// Last frame the burst was seen in.
    last_frame: u64,
}

pub struct IridiumWideband {
    input_rate: f64,
    fft: Arc<dyn Fft<f32>>,
    nfft: usize,
    window: Vec<f32>,
    /// Per-bin noise-floor baseline (gr-iridium): a rolling mean over the last
    /// HISTORY frames, kept frame-major like gr's — one contiguous nfft row per
    /// frame (`base_hist`, row `base_row`), `base_sum[k]` the running sum of
    /// bin k's column, `base_n` the rows filled. A bin under an active burst
    /// writes its own current mean instead of its magnitude (per-bin freeze),
    /// so a sustained burst never lifts its own floor while the rest of the
    /// band still tracks slow noise drift.
    base_sum: Vec<f32>,
    base_hist: Vec<f32>,
    base_n: u32,
    base_row: usize,
    /// Ring buffer of raw samples (absolute indexing).
    buf: Vec<Complex<f32>>,
    start_abs: u64,
    /// Next FFT frame index to process.
    next_frame: u64,
    /// Frames folded into the floor so far (for the warmup mean).
    floor_frames: u64,
    active: Vec<ActiveBurst>,
    /// Emit per-burst detection diagnostics (XNG_IRIDIUM_DEBUG set).
    debug: bool,
    /// Detection threshold over the per-bin noise floor (XNG_IRIDIUM_THRESHOLD).
    det_threshold: f32,
    /// Burst-mask half-width in bins (±this is masked around each detected
    /// burst so neighbours stay separate). From XNG_IRIDIUM_BURST_WIDTH_HZ.
    half_width_bins: usize,
    /// Minimum FFT-frame span (`last_frame - start_frame`) for a burst to be
    /// extracted. gr-iridium tags every burst hot in even a single FFT frame; xng
    /// originally required ≥2 (span≥3 frames) to drop single-frame noise blips, but
    /// that also dropped weak bursts whose energy only clears threshold briefly.
    /// XNG_IRIDIUM_MIN_BURST_SPAN.
    min_burst_span: u64,
    /// Recent decoded-bit hashes, to drop duplicate re-detections of one burst
    /// (a strong burst's skirt re-detected off center decodes to the same bits).
    recent_bits: std::collections::VecDeque<(u64, f64)>,
    /// Per-burst extraction settings, shared with the worker jobs.
    cfg: Arc<ExtractCfg>,
    /// Finished jobs come back on this channel as (group, index, bursts).
    tx: mpsc::Sender<(u64, usize, Vec<Found>)>,
    rx: mpsc::Receiver<(u64, usize, Vec<Found>)>,
    /// Groups submitted but not yet released, by submission order.
    pending: BTreeMap<u64, Group>,
    next_group: u64,
    /// Live decoding: lighten the per-burst work while decoding takes most
    /// of the input's own duration (`set_shed_load`).
    shed_load: bool,
    /// Smoothed decode time / input duration.
    load: f64,
    /// Shared overlap-save channelizer state (None: per-burst FIR instead).
    os: Option<OsState>,
    /// Burst demodulation threads.
    workers: Workers,
}

type Job = Box<dyn FnOnce() + Send + 'static>;

/// A fixed set of threads that take burst jobs off one queue and sleep in
/// `recv` when it is empty. Spawning each burst onto the rayon pool woke
/// idle workers that spin before sleeping, which cost more than the work
/// for short bursts. As many threads as the rayon pool (`--decode-threads`).
struct Workers {
    tx: Option<mpsc::Sender<Job>>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Workers {
    fn new(n: usize) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(std::sync::Mutex::new(rx));
        // On a spawn failure, dropping `workers` closes the queue and joins
        // the threads already started.
        let mut workers = Self { tx: Some(tx), threads: Vec::new() };
        for i in 0..n.max(1) {
            let rx = Arc::clone(&rx);
            let t = std::thread::Builder::new()
                .name(format!("iridium-burst-{i}"))
                .spawn(move || loop {
                    // Hold the lock only to take one job.
                    let job = match rx.lock() {
                        Ok(r) => r.recv(),
                        Err(_) => return,
                    };
                    match job {
                        Ok(f) => f(),
                        Err(_) => return,
                    }
                })
                .map_err(|e| format!("iridium: can't start burst worker: {e}"))?;
            workers.threads.push(t);
        }
        Ok(workers)
    }

    fn run(&self, job: Job) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(job);
        }
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        // Closing the queue ends each worker's loop once it is drained.
        self.tx.take();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// One channelizer block: its input samples until a burst first needs it,
/// then its spectrum. Transformed lazily, by whichever burst job asks first,
/// so blocks no burst touches are never transformed and the transforms run
/// on the burst workers rather than the reader thread.
struct Block {
    inner: std::sync::Mutex<(bool, Vec<Complex<f32>>)>,
}

impl Block {
    fn new(x: Vec<Complex<f32>>) -> Self {
        Self { inner: std::sync::Mutex::new((false, x)) }
    }

    /// Run `f` on the block's spectrum, transforming it first if no job has.
    fn with_spectrum<R>(&self, fft: &Arc<dyn Fft<f32>>, f: impl FnOnce(&[Complex<f32>]) -> R) -> R {
        let mut g = self.inner.lock().unwrap();
        if !g.0 {
            with_scratch(fft.get_inplace_scratch_len(), |s| fft.process_with_scratch(&mut g.1, s));
            g.0 = true;
        }
        f(&g.1)
    }

    fn into_buffer(self) -> Vec<Complex<f32>> {
        self.inner.into_inner().unwrap().1
    }
}

/// Overlap-save block FFTs of the whole capture, shared by every burst
/// (ka9q-radio style fast convolution). Block b transforms input
/// [b·L - V, b·L + L); its last L positions are the linear convolution with
/// the channel filter, so a burst reads its M bins from each block and one
/// M-point inverse FFT gives L/D output samples at the channel rate.
struct OsState {
    next_block: u64,
    blocks: VecDeque<(u64, Arc<Block>)>,
    /// Spent block buffers for reuse (a fresh 320 KB allocation per block
    /// costs page faults and zeroing).
    pool: Vec<Vec<Complex<f32>>>,
}

/// The parts of the channelizer the burst jobs need.
struct OsShared {
    /// Block FFT size N = M·D, new samples per block L = N - V, overlap V.
    n: usize,
    l: usize,
    v: usize,
    /// Output bins per block, and the decimation to the channel rate.
    m: usize,
    d: usize,
    /// Detector bins per channelizer bin (N / nfft).
    bin_ratio: i64,
    /// Channel filter response at the M bins about DC, in FFT order.
    h: Vec<Complex<f32>>,
    /// The same followed by the RRC matched filter (taps at the channel rate,
    /// upsampled by d), and that filter's centring delay in input samples:
    /// the matched-filter stream at n is the causal cascade at n + mf_adv.
    h_mf: Option<Vec<Complex<f32>>>,
    mf_adv: i64,
    ifft: Arc<dyn Fft<f32>>,
    /// The N-point forward transform of each block.
    fft: Arc<dyn Fft<f32>>,
}

/// Lighten the per-burst work above this share of real time, and go back to
/// full work below `LOAD_LIGHT_OFF`.
const LOAD_LIGHT_ON: f64 = 0.85;
const LOAD_LIGHT_OFF: f64 = 0.6;

/// A demodulated burst: bit stream plus its frequency offset from the capture
/// center. `bits` is the unfiltered demod; `alt_bits` is the matched-filter
/// alternate (present only when it differs). The frame/CRC layer decodes
/// `bits` first and uses `alt_bits` only if the primary yields no valid frame —
/// so clean strong bursts stay bit-exact while weak bursts get the matched
/// filter's rescue.
pub struct WidebandBurst {
    pub offset_hz: f64,
    pub bits: Vec<u8>,
    pub alt_bits: Option<Vec<u8>>,
    /// Per-bit reliabilities for `bits`, present only on the IRID-5 max-effort
    /// soft-decode path (`XNG_IRIDIUM_MAX_EFFORT`); parallel to `bits`.
    pub soft: Option<Vec<f32>>,
}

impl IridiumWideband {
    /// `input_rate` must be an integer multiple of the 250 kHz channel
    /// rate (2.0/2.5/5/10 MHz captures qualify).
    pub fn new(input_rate: f64) -> Result<Self, String> {
        let decim = (input_rate / CHANNEL_RATE).round() as usize;
        if (input_rate - decim as f64 * CHANNEL_RATE).abs() > 1e-6 || decim == 0 {
            return Err(format!(
                "input rate {input_rate} is not an integer multiple of {CHANNEL_RATE}"
            ));
        }
        // FFT sized for ~1 kHz bins (gr-iridium: 2^round(log2(fs/1000))).
        let nfft = (input_rate / 1000.0).round() as usize;
        let nfft = 1usize << (usize::BITS - 1 - nfft.leading_zeros());
        let window: Vec<f32> = (0..nfft)
            .map(|n| {
                // Blackman.
                let x = std::f32::consts::TAU * n as f32 / (nfft - 1) as f32;
                0.42 - 0.5 * x.cos() + 0.08 * (2.0 * x).cos()
            })
            .collect();
        let (tx, rx) = mpsc::channel();
        // The channel DDC as one FIR at the input rate; None (a DDC that has
        // no single-stage form) falls back to running the DDC per burst.
        let xlat = {
            let pb = crate::demod::env_f32("XNG_IRIDIUM_PASSBAND_HZ", WIDEBAND_PASSBAND_HZ as f32) as f64;
            Ddc::new(input_rate, CHANNEL_RATE, 0.0, pb).ok().and_then(|d| d.single_stage_equivalent())
        };
        // Root-raised-cosine matched filter (matched to Iridium's RRC transmit
        // pulse; gr-iridium uses RRC alpha 0.4, 51 taps). The received TX-RRC
        // pulse convolved with this RX-RRC is a full raised cosine — Nyquist,
        // so the symbol centers carry no inter-symbol interference, which the
        // unfiltered signal does suffer. The legacy demod runs it first and
        // retries failed slots unfiltered (see `extract_chan`); on by default,
        // XNG_IRIDIUM_RC_ALPHA=0 disables it.
        let mf_taps = {
            let alpha = crate::demod::env_f32("XNG_IRIDIUM_RC_ALPHA", 0.4) as f64;
            if alpha > 0.0 {
                crate::modulate::rrc_taps(CHANNEL_RATE / crate::demod::SYMBOL_RATE, 51, alpha)
            } else {
                Vec::new()
            }
        };
        let os_shared = xlat.as_ref().and_then(|(h, d)| OsShared::new(h, *d, nfft, &mf_taps));
        let os = os_shared.as_ref().map(|_| OsState {
            next_block: 0,
            blocks: VecDeque::new(),
            pool: Vec::new(),
        });
        Ok(Self {
            input_rate,
            fft: rustfft::FftPlanner::new().plan_fft_forward(nfft),
            nfft,
            window,
            // Filled from the first frame, then a slow symmetric EMA
            // (gr-iridium averages a 512-frame history; an asymmetric
            // min-tracker would sit far below the mean of
            // exponentially-distributed noise bins and fire constantly).
            base_sum: Vec::new(),
            base_hist: Vec::new(),
            base_n: 0,
            base_row: 0,
            buf: Vec::new(),
            start_abs: 0,
            next_frame: 0,
            floor_frames: 0,
            active: Vec::new(),
            debug: std::env::var("XNG_IRIDIUM_DEBUG").is_ok(),
            // Relative-magnitude threshold vs the noise-floor mean:
            // 10^(dB/10)/ENBW (gr-iridium). 7 dB → ≈2.9× the mean bin power.
            det_threshold: {
                let db = crate::demod::env_f32("XNG_IRIDIUM_THRESHOLD_DB", THRESHOLD_DB);
                10f32.powf(db / 10.0) / ENBW
            },
            // burstdemod rejects false detections itself: no minimum span.
            min_burst_span: crate::demod::env_f32("XNG_IRIDIUM_MIN_BURST_SPAN", if burst_demod() { 0.0 } else { 2.0 }) as u64,
            half_width_bins: {
                // ±20 kHz mask around each burst (gr-iridium burst_width 40 kHz).
                // Duplex channels are ~41.7 kHz apart, so neighbours are not
                // masked into one another.
                let bw = crate::demod::env_f32("XNG_IRIDIUM_BURST_WIDTH_HZ", BURST_WIDTH_HZ) as f64;
                let bin_width = input_rate / nfft as f64;
                ((bw / bin_width / 2.0).round() as usize).max(1)
            },
            recent_bits: std::collections::VecDeque::new(),
            tx,
            rx,
            pending: BTreeMap::new(),
            next_group: 0,
            os,
            workers: Workers::new(rayon::current_num_threads())?,
            cfg: Arc::new(ExtractCfg {
            input_rate,
            xlat,
            os: os_shared,
            post_s: crate::demod::env_f32("XNG_IRIDIUM_POST_MS", (POST_S * 1000.0) as f32) as f64 / 1000.0,
            passband_hz: crate::demod::env_f32("XNG_IRIDIUM_PASSBAND_HZ", WIDEBAND_PASSBAND_HZ as f32) as f64,
            mf_taps,
            lightened: AtomicBool::new(false),
            centre_hz: AtomicU64::new(0),
            }),
            shed_load: false,
            load: 0.0,
        })
    }

    /// Live decoding: when decoding takes more than 85% of the input's real
    /// time, drop the residual-CFO search grid (about a third of the work)
    /// until it is back under 60%. A decoder that can't keep up makes the
    /// radio drop whole USB transfers, which loses every burst in them; this
    /// loses only the few frames the grid would have rescued. The runtime turns
    /// it on for demod effort Live (live sessions, and the TUI, which plays
    /// files in real time); `xng decode` uses Max and never sheds, so its
    /// results don't depend on the machine's speed.
    ///
    /// burstdemod has no residual-CFO grid, so with it (the default) there is
    /// nothing to drop and shedding stays off.
    pub fn set_shed_load(&mut self, on: bool) {
        self.shed_load = on && !burst_demod();
        if !on {
            self.cfg.lightened.store(false, Ordering::Relaxed);
        }
    }

    /// True while the per-burst work is lightened to keep up.
    pub fn lightened(&self) -> bool {
        self.cfg.lightened.load(Ordering::Relaxed)
    }

    /// The capture's centre frequency, Hz. burstdemod needs it to tell the
    /// simplex channels (longer frames) from the duplex ones.
    pub fn set_capture_center(&mut self, hz: f64) {
        self.cfg.centre_hz.store(hz.to_bits(), Ordering::Relaxed);
    }

    /// Feed wideband IQ and wait for every burst it finishes; returns the
    /// demodulated bursts (bit streams with their frequency offsets).
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<WidebandBurst> {
        let mut out: Vec<WidebandBurst> = self.process_stamped(input, (0.0, 0.0)).into_iter().map(|(_, b)| b).collect();
        out.extend(self.finish().into_iter().map(|(_, b)| b));
        out
    }

    /// Feed wideband IQ without waiting: bursts it finishes are demodulated
    /// on the burst worker threads, and each call returns those that have completed
    /// since, in submission order, tagged with the `stamp` of the call that
    /// finished them. `finish` returns the rest at end of stream.
    pub fn process_stamped(&mut self, input: &[Complex<f32>], stamp: Stamp) -> Vec<(Stamp, WidebandBurst)> {
        let started = self.shed_load.then(std::time::Instant::now);
        let out = self.process_inner(input, stamp);
        if let Some(t) = started {
            if !input.is_empty() {
                // Reader-thread time per input duration: it includes waiting
                // on the burst workers when too many groups are in flight.
                let ratio = t.elapsed().as_secs_f64() / (input.len() as f64 / self.cfg.input_rate);
                // Time constant under a second at typical 13-26 ms reads.
                self.load += 0.02 * (ratio - self.load);
                if self.load > LOAD_LIGHT_ON {
                    self.cfg.lightened.store(true, Ordering::Relaxed);
                } else if self.load < LOAD_LIGHT_OFF {
                    self.cfg.lightened.store(false, Ordering::Relaxed);
                }
            }
        }
        out
    }

    fn process_inner(&mut self, input: &[Complex<f32>], stamp: Stamp) -> Vec<(Stamp, WidebandBurst)> {
        self.buf.extend_from_slice(input);
        self.channelize();
        // Bursts that finish this call, handed to the burst workers below.
        // The detection loop stays sequential (the noise-floor baseline is
        // stateful); per-burst channelizing and demodulation are independent
        // and the heavy part, so they run on the workers.
        let mut to_extract: Vec<ActiveBurst> = Vec::new();
        let frame_len = self.nfft as u64;

        // Each frame's windowed FFT magnitude spectrum, computed up front;
        // the stateful noise-floor + burst detection below then runs over
        // them in frame order.
        let buf_end = self.start_abs + self.buf.len() as u64;
        let frame_rels: Vec<usize> = {
            let mut rels = Vec::new();
            let mut nf = self.next_frame;
            while nf * frame_len + frame_len <= buf_end {
                rels.push((nf * frame_len - self.start_abs) as usize);
                nf += 1;
            }
            rels
        };
        let (fft, samples, window, nfft) = (&self.fft, &self.buf, &self.window, self.nfft);
        // On this thread: a read holds only ~8 frames, and a fork-join per
        // read woke the whole pool ~150 times a second for a few FFTs.
        let mut spec: Vec<Complex<f32>> = vec![Complex::new(0.0, 0.0); nfft];
        let mags: Vec<Vec<f32>> = frame_rels
            .iter()
            .map(|&rel| {
                for ((o, s), &w) in spec.iter_mut().zip(&samples[rel..rel + nfft]).zip(window) {
                    *o = s * w;
                }
                with_scratch(fft.get_inplace_scratch_len(), |sc| fft.process_with_scratch(&mut spec, sc));
                spec.iter().map(|c| c.norm_sqr()).collect()
            })
            .collect();

        let post_default = if burst_demod() { BD_HOLD_S } else { POST_S };
        let post_s = crate::demod::env_f32("XNG_IRIDIUM_POST_MS", (post_default * 1000.0) as f32) as f64 / 1000.0;
        let post_frames = (post_s * self.input_rate / frame_len as f64).ceil() as u64;
        let max_frames = (MAX_BURST_S * self.input_rate / frame_len as f64).ceil() as u64;
        let hw = self.half_width_bins as i64;
        for mag in &mags {
            if self.base_sum.is_empty() {
                self.base_sum = vec![0.0; self.nfft];
                self.base_hist = vec![0.0; self.nfft * HISTORY];
            }
            self.floor_frames += 1;
            // Warm up the rolling-mean baseline before detecting (detecting on a
            // half-filled mean produces band-wide false bursts).
            let detecting = self.floor_frames > WARMUP_FRAMES;

            // Per-peak burst detection over the gr-iridium rolling-mean baseline:
            // relative magnitude = mag / mean; hot when it clears the dB/ENBW
            // threshold. The fixed-width burst mask lets the duplex IDA band's
            // many bursts (~42 kHz apart) each claim their own ±half_width.
            let mut hot = vec![false; self.nfft];
            // One reciprocal per frame: every bin's mean is over the same rows.
            let inv_n = if self.base_n > 0 { 1.0 / self.base_n as f32 } else { 0.0 };
            if detecting && self.base_n > 0 {
                let n = self.nfft;
                let (sum, m) = (&self.base_sum[..n], &mag[..n]);
                let thr = self.det_threshold * inv_n;
                for (k, h) in hot[..n].iter_mut().enumerate() {
                    *h = (sum[k] > 0.0) & (m[k] > sum[k] * thr);
                }
            }

            // Extend active bursts whose center still carries energy.
            let n = self.nfft as i64;
            for a in &mut self.active {
                let c = a.bin as i64;
                // Bins are in FFT order: bin 0 (DC) neighbours bin nfft-1.
                if (-1..=1).any(|d| hot[(c + d).rem_euclid(n) as usize]) {
                    a.last_frame = self.next_frame;
                }
            }

            // Mask the ±half_width region of every active burst (true = bin
            // available), so an in-progress burst spawns no duplicate and its
            // bins are frozen out of the baseline below.
            let mut mask = vec![true; self.nfft];
            for a in &self.active {
                mask_around(&mut mask, a.bin, hw);
            }

            if detecting {
                // Every available hot bin is a candidate peak; claim them
                // strongest first (by relative magnitude over the mean).
                let mut peaks: Vec<(usize, f32)> = Vec::new();
                let (half, hwu) = (self.nfft / 2, hw as usize);
                for (k, &h) in hot.iter().enumerate() {
                    // Few bins are hot: test that first, the rest only for them.
                    if !h {
                        continue;
                    }
                    // Bins are in FFT order (0 = capture centre): skip
                    // burst_width/2 at the band edges, around nfft/2, where
                    // the anti-alias filter rolls off, not around the centre.
                    if k + hwu >= half && k < half + hwu {
                        continue;
                    }
                    // DC notch: no burst opens on the 3 bins either side of
                    // DC (bin 0), where LO leakage and ADC offset sit.
                    if k <= DC_NOTCH_BINS || k + DC_NOTCH_BINS >= self.nfft {
                        continue;
                    }
                    if mask[k] && hot[k] {
                        let mean = self.base_sum[k] * inv_n;
                        peaks.push((k, if mean > 0.0 { mag[k] / mean } else { 0.0 }));
                    }
                }
                peaks.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
                for (peak_bin, _) in peaks {
                    if !mask[peak_bin] {
                        continue;
                    }
                    // Center the burst on the peak bin (gr-iridium uses the
                    // integer peak bin). Unlike an energy centroid over the
                    // contiguous hot run, this stays on the true channel center
                    // even at low thresholds where the hot run widens — the wide
                    // run's centroid drifts off-center and the per-burst DDC then
                    // clips the burst.
                    let center = self.sideband_centre(peak_bin, mag, &hot, &mask, inv_n).unwrap_or(peak_bin);
                    self.active.push(ActiveBurst {
                        bin: center,
                        start_frame: self.next_frame,
                        last_frame: self.next_frame,
                    });
                    mask_around(&mut mask, center, hw);
                }
            }

            // gr-iridium burst squelch: if more than ~80% of the channels are
            // "bursting" at once, the band is noise/overloaded this frame — a
            // flood of bogus detections would mask the real bursts (and explode
            // the active list). Send any already-running real bursts downstream
            // and clear the rest so the next frame starts clean.
            let max_bursts = ((self.input_rate / BURST_WIDTH_HZ as f64) * 0.8) as usize;
            if self.active.len() > max_bursts {
                for a in &self.active {
                    if a.start_frame < self.next_frame
                        && a.last_frame - a.start_frame >= self.min_burst_span
                    {
                        to_extract.push(ActiveBurst {
                            bin: a.bin,
                            start_frame: a.start_frame,
                            last_frame: a.last_frame,
                        });
                    }
                }
                self.active.clear();
            }

            // Update the rolling-mean baseline: one contiguous row per frame.
            // Bins under a burst (per-bin freeze) write their current mean,
            // so a sustained burst never lifts its own floor, while the rest
            // of the band still tracks slow noise drift.
            {
                let n = self.nfft;
                let row = &mut self.base_hist[self.base_row * n..(self.base_row + 1) * n];
                let sum = &mut self.base_sum[..n];
                let (m, keep) = (&mag[..n], &mask[..n]);
                // Zipped, so there are no bounds checks and it vectorizes: a
                // kept bin takes its magnitude, a masked one its current mean.
                let have_mean = self.base_n > 0;
                for (((s, r), &mk), &kp) in sum.iter_mut().zip(row.iter_mut()).zip(m).zip(keep) {
                    let held = if have_mean { *s * inv_n } else { mk };
                    let v = if kp { mk } else { held };
                    *s += v - *r;
                    *r = v;
                }
                self.base_row = (self.base_row + 1) % HISTORY;
                self.base_n = (self.base_n + 1).min(HISTORY as u32);
            }

            // Finish bursts that have gone quiet (or run too long). The mask
            // already prevents split duplicates, so no frequency dedup here.
            let cur = self.next_frame;
            self.active.retain_mut(|a| {
                if cur >= a.last_frame + post_frames
                    || a.last_frame - a.start_frame > max_frames
                {
                    // gr-iridium tags even single-frame bursts; min_burst_span
                    // (default 2) controls how short a burst xng still extracts.
                    if a.last_frame - a.start_frame >= self.min_burst_span {
                        to_extract.push(ActiveBurst {
                            bin: a.bin,
                            start_frame: a.start_frame,
                            last_frame: a.last_frame,
                        });
                    }
                    false
                } else {
                    true
                }
            });

            self.next_frame += 1;
        }

        // Hand the finished bursts to the worker pool, each with its own copy
        // of its samples (done before the buffer is drained below), then take
        // back whatever groups have completed, in submission order.
        self.submit(&to_extract, stamp);
        let out = self.collect(false);

        // Drop samples no longer needed: everything before the earliest
        // active burst (minus pre-roll) or the current frame.
        let earliest = self
            .active
            .iter()
            .map(|a| a.start_frame)
            .min()
            .unwrap_or(self.next_frame)
            * frame_len;
        // Keep everything a burst's window can reach back to.
        let pre = if burst_demod() { BD_PRE_FRAMES * frame_len } else { (PRE_S * self.input_rate) as u64 };
        let mut keep_from = earliest.saturating_sub(pre).max(self.start_abs);
        if let (Some(os), Some(sh)) = (self.os.as_mut(), self.cfg.os.as_ref()) {
            // Blocks ending before any burst can start are no longer needed.
            while os.blocks.front().is_some_and(|(b, _)| (b + 1) * sh.l as u64 <= keep_from) {
                let (_, blk) = os.blocks.pop_front().unwrap();
                // Reuse the buffer unless a burst job still holds it.
                if let Ok(b) = Arc::try_unwrap(blk) {
                    if os.pool.len() < 64 {
                        os.pool.push(b.into_buffer());
                    }
                }
            }
            // The next block reaches V samples back.
            keep_from = keep_from.min((os.next_block * sh.l as u64).saturating_sub(sh.v as u64)).max(self.start_abs);
        }
        // Drain only once the dead prefix is at least half the buffer: each
        // drain moves everything still kept (megabytes while a long burst is
        // active), so draining on every read cost a full copy per call.
        let drop = (keep_from - self.start_abs) as usize;
        if drop > 0 && drop <= self.buf.len() && drop * 2 >= self.buf.len() {
            self.buf.drain(..drop);
            self.start_abs = keep_from;
        }
        out
    }

    /// Uplink sideband pair: an uplink preamble (phases 2, 0, 2, 0, …) puts
    /// its energy in two lines ±12.5 kHz from the carrier and little on the
    /// carrier, so the peak bin `p` may be a sideband. Look for a partner
    /// 23–27 kHz away (either side) that is unmasked, hot, and within 6 dB of
    /// `p`; take the strongest. If the three bins around their midpoint dip
    /// below half the weaker line, return the midpoint as the burst centre.
    fn sideband_centre(&self, p: usize, mag: &[f32], hot: &[bool], mask: &[bool], inv_n: f32) -> Option<usize> {
        let n = self.nfft as i64;
        let half = n / 2;
        let bin_hz = self.input_rate / self.nfft as f64;
        let rel = |k: usize| {
            let mean = self.base_sum[k] * inv_n;
            if mean > 0.0 { mag[k] / mean } else { 0.0 }
        };
        // Signed bin (negative frequencies below 0) and back; None across the
        // band edge at ±nfft/2.
        let signed = |k: usize| if (k as i64) < half { k as i64 } else { k as i64 - n };
        let unsigned = |s: i64| (s > -half && s < half).then(|| s.rem_euclid(n) as usize);
        let sp = signed(p);
        let rp = rel(p);
        let (d_lo, d_hi) = ((SIDEBAND_MIN_HZ / bin_hz).ceil() as i64, (SIDEBAND_MAX_HZ / bin_hz).floor() as i64);
        let mut best: Option<(i64, f32)> = None;
        for d in d_lo..=d_hi {
            for sq in [sp - d, sp + d] {
                let Some(q) = unsigned(sq) else { continue };
                let rq = rel(q);
                if mask[q] && hot[q] && rq >= SIDEBAND_MIN_RATIO * rp && best.is_none_or(|b| rq > b.1) {
                    best = Some((sq, rq));
                }
            }
        }
        let (sq, rq) = best?;
        let mid = (sp + sq).div_euclid(2);
        let dip = (mid - 1..=mid + 1).filter_map(unsigned).map(rel).fold(0.0f32, f32::max);
        if dip >= SIDEBAND_DIP_RATIO * rp.min(rq) {
            return None;
        }
        let m = unsigned(mid)?;
        // The DC notch holds for the moved centre too.
        (m > DC_NOTCH_BINS && m + DC_NOTCH_BINS < self.nfft).then_some(m)
    }

    /// Queue every complete block the buffer now holds, for the bursts that
    /// will read them; each is transformed on first use (see `Block`).
    fn channelize(&mut self) {
        let (Some(os), Some(sh)) = (self.os.as_mut(), self.cfg.os.as_ref()) else { return };
        let buf_end = self.start_abs + self.buf.len() as u64;
        let (l, v, n) = (sh.l as u64, sh.v as u64, sh.n);
        let mut todo = Vec::new();
        while (os.next_block + 1) * l <= buf_end {
            todo.push(os.next_block);
            os.next_block += 1;
        }
        if todo.is_empty() {
            return;
        }
        let (buf, start_abs) = (&self.buf, self.start_abs);
        for b in todo {
            let mut x = os.pool.pop().unwrap_or_else(|| vec![Complex::new(0.0f32, 0.0); n]);
            // Samples before the buffer (only block 0's overlap) are zero.
            let start = (b * l) as i64 - v as i64;
            let skip = (start_abs as i64 - start).clamp(0, n as i64) as usize;
            let from = (start + skip as i64 - start_abs as i64) as usize;
            x[..skip].fill(Complex::new(0.0, 0.0));
            x[skip..].copy_from_slice(&buf[from..from + n - skip]);
            os.blocks.push_back((b, Arc::new(Block::new(x))));
        }
    }

    /// Queue one group of finished bursts (everything one `process` call
    /// finished) on the burst workers. Each job holds its share of the
    /// channelizer blocks (or a copy of its samples), so the detector keeps
    /// running while bursts demodulate.
    fn submit(&mut self, bursts: &[ActiveBurst], stamp: Stamp) {
        let frame_len = self.nfft as u64;
        let pre = (PRE_S * self.input_rate) as u64;
        let post = (self.cfg.post_s * self.input_rate) as u64;
        let mut jobs = Vec::new();
        for b in bursts {
            // Bin → signed frequency offset.
            let bin = b.bin;
            let f_off = if bin <= self.nfft / 2 {
                bin as f64 * self.input_rate / self.nfft as f64
            } else {
                (bin as f64 - self.nfft as f64) * self.input_rate / self.nfft as f64
            };
            let buf_end = self.start_abs + self.buf.len() as u64;
            let (s0, s1) = if burst_demod() {
                // Sized to the frame: from 2 detector frames before the first
                // detection to the longer of a full frame (5 frames + the
                // long preamble + the band's longest frame) and 8 frames past
                // the last detection.
                let start = b.start_frame.saturating_sub(BD_PRE_FRAMES) * frame_len;
                let syms = (PRE_LONG_SYMS + crate::burstdemod::max_frame_symbols(self.cfg.freq_hz(f_off))) as f64;
                let frame_end = start + BD_SPAN_FRAMES * frame_len + (syms * self.input_rate / crate::demod::SYMBOL_RATE) as u64;
                let seen_end = (b.last_frame + BD_TAIL_FRAMES) * frame_len;
                (start.max(self.start_abs), frame_end.max(seen_end).min(buf_end))
            } else {
                (
                    (b.start_frame * frame_len).saturating_sub(pre).max(self.start_abs),
                    ((b.last_frame + 1) * frame_len + post).min(buf_end),
                )
            };
            if s1 <= s0 {
                continue;
            }
            if self.debug {
                eprintln!(
                    "burst: bin {bin}, offset {f_off:+.0} Hz, frames {}..{} (t={:.4}s, {} frames)",
                    b.start_frame,
                    b.last_frame,
                    (b.start_frame * frame_len) as f64 / self.input_rate,
                    b.last_frame - b.start_frame + 1,
                );
            }
            // Channelizer: the burst reads the shared block spectra.
            if let (Some(os), Some(sh)) = (self.os.as_ref(), self.cfg.os.as_ref()) {
                let (d, l) = (sh.d as u64, sh.l as u64);
                let n0 = s0 + d - 1;
                // The matched-filter stream reads up to mf_adv samples later
                // (legacy demod only: burstdemod filters the plain channel).
                let adv = if sh.h_mf.is_some() && !burst_demod() { sh.mf_adv as u64 } else { 0 };
                let cover = (os.next_block * l).saturating_sub(adv);
                let covered = if n0 >= cover { 0 } else { (cover - n0).div_ceil(d) as usize };
                let count = (((s1 - s0) / d) as usize).min(covered);
                // The blocks must reach the end of the last detector frame
                // with burst energy; past it the window is only a frame-length
                // allowance, which they may cut short. Otherwise the raw
                // samples below cover it.
                let seen = (((b.last_frame + 1) * frame_len).min(s1).saturating_sub(s0) / d) as usize;
                let front = os.blocks.front().map(|(b, _)| *b).unwrap_or(u64::MAX);
                if count > 0 && count >= seen && n0 / l >= front {
                    let b0 = n0 / l;
                    let b1 = (n0 + d * (count as u64 - 1) + adv) / l;
                    let blocks: Vec<Arc<Block>> =
                        (b0..=b1).map(|b| Arc::clone(&os.blocks[(b - front) as usize].1)).collect();
                    let signed = if bin <= self.nfft / 2 { bin as i64 } else { bin as i64 - self.nfft as i64 };
                    jobs.push((JobInput::Blocks { blocks, b0, s0, count, c: signed * sh.bin_ratio }, f_off, s0));
                    continue;
                }
            }
            let rel0 = (s0 - self.start_abs) as usize;
            let rel1 = (s1 - self.start_abs) as usize;
            jobs.push((JobInput::Samples(self.buf[rel0..rel1].to_vec()), f_off, s0));
        }
        if jobs.is_empty() {
            return;
        }
        let g = self.next_group;
        self.next_group += 1;
        let starts = jobs.iter().map(|j| j.2 as f64 / self.cfg.input_rate).collect();
        self.pending.insert(g, Group { stamp, parts: (0..jobs.len()).map(|_| None).collect(), starts, remaining: jobs.len() });
        for (i, (input, f_off, _)) in jobs.into_iter().enumerate() {
            let cfg = Arc::clone(&self.cfg);
            let tx = self.tx.clone();
            self.workers.run(Box::new(move || {
                // Always answer, even if the burst panics (the panic hook still
                // reports it): `collect` waits for every part of a group.
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| extract(&cfg, input, f_off)))
                    .unwrap_or_default();
                let _ = tx.send((g, i, r));
            }));
        }
    }

    /// Take finished jobs off the channel and release every completed group
    /// at the head of the queue, in submission order, through the duplicate
    /// filter. Blocks while more than MAX_INFLIGHT groups are outstanding
    /// (back-pressure on the reader), or until none are when `all` is set.
    fn collect(&mut self, all: bool) -> Vec<(Stamp, WidebandBurst)> {
        let mut out = Vec::new();
        loop {
            while let Ok((g, i, r)) = self.rx.try_recv() {
                Self::store(&mut self.pending, g, i, r);
            }
            while let Some(e) = self.pending.first_entry() {
                if e.get().remaining > 0 {
                    break;
                }
                let group = e.remove();
                for (part, t0) in group.parts.into_iter().zip(group.starts) {
                    for (uw, b) in part.into_iter().flatten() {
                        // Each frame's own time: window start + its unique word.
                        if self.fresh(&b, t0 + uw / CHANNEL_RATE) {
                            out.push((group.stamp, b));
                        }
                    }
                }
            }
            let wait = if all { !self.pending.is_empty() } else { self.pending.len() > MAX_INFLIGHT };
            if !wait {
                return out;
            }
            match self.rx.recv() {
                Ok((g, i, r)) => Self::store(&mut self.pending, g, i, r),
                Err(_) => return out,
            }
        }
    }

    fn store(pending: &mut BTreeMap<u64, Group>, g: u64, i: usize, r: Vec<Found>) {
        if let Some(group) = pending.get_mut(&g) {
            group.parts[i] = Some(r);
            group.remaining -= 1;
        }
    }

    /// Drop duplicate decodes. A strong burst's spectral skirt can light
    /// bins past its ±half_width mask and be re-detected off center; the
    /// wide per-burst DDC then re-recovers the same burst from a nearby bin,
    /// so two detections at ~the same frequency yield identical bit streams.
    /// Key on the bits AND a coarse frequency bucket: a genuinely distinct
    /// channel (or a zero-order-hold image hundreds of kHz away) lands in a
    /// different bucket and is kept, while a same-frequency re-recovery is
    /// dropped.
    fn fresh(&mut self, b: &WidebandBurst, t: f64) -> bool {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&b.bits, &mut h);
        let bucket = (b.offset_hz / 60_000.0).round() as i64;
        let key = std::hash::Hasher::finish(&h) ^ (bucket as u64).wrapping_mul(0x9e3779b97f4a7c15);
        // Same bits from overlapping detector windows are one frame, but only
        // close together: Iridium repeats frames bit for bit (SBD retries,
        // repeated broadcasts), and each repeat is a transmission of its own.
        if self.recent_bits.iter().any(|&(k, t0)| k == key && t - t0 < DUP_WINDOW_S) {
            return false;
        }
        self.recent_bits.push_back((key, t));
        if self.recent_bits.len() > 256 {
            self.recent_bits.pop_front();
        }
        true
    }

    /// End of stream: wait for every outstanding burst and return the rest.
    pub fn finish(&mut self) -> Vec<(Stamp, WidebandBurst)> {
        self.collect(true)
    }
}

/// Settings a burst job needs, shared read-only with the worker pool.
struct ExtractCfg {
    input_rate: f64,
    post_s: f64,
    passband_hz: f64,
    /// Raised-cosine matched-filter taps applied per burst (empty = disabled).
    mf_taps: Vec<f32>,
    /// The channel DDC's FIR cascade as one filter at the input rate, and its
    /// total decimation (see `Ddc::single_stage_equivalent`); `None` falls
    /// back to running the DDC itself.
    xlat: Option<(Vec<f32>, usize)>,
    /// Overlap-save channelizer (built from `xlat`'s filter); None = per-burst FIR.
    os: Option<OsShared>,
    /// Live load shedding: the legacy demod drops its residual-CFO grid
    /// while set (`set_shed_load`).
    lightened: AtomicBool,
    /// The capture's centre frequency (Hz, f64 bits; 0 = unknown), which
    /// tells burstdemod which band, and so which frame lengths, a burst is in.
    centre_hz: AtomicU64,
}

impl ExtractCfg {
    /// Absolute frequency of a burst at `f_off` from the capture centre.
    fn freq_hz(&self, f_off: f64) -> Option<f64> {
        let c = f64::from_bits(self.centre_hz.load(Ordering::Relaxed));
        (c > 0.0).then_some(c + f_off)
    }
}

/// One `process` call's finished bursts, released together once all are done.
struct Group {
    stamp: Stamp,
    parts: Vec<Option<Vec<Found>>>,
    /// Each part's window start, seconds of stream time (duplicate filter).
    starts: Vec<f64>,
    remaining: usize,
}

/// A demodulated frame and where its unique word starts, in channel samples
/// from the start of its burst window.
type Found = (f64, WidebandBurst);

/// Clear `mask` over `c` ± `hw` bins. Bins are in FFT order, so the range
/// wraps across DC (bin 0 neighbours bin nfft-1).
fn mask_around(mask: &mut [bool], c: usize, hw: i64) {
    let n = mask.len() as i64;
    for k in c as i64 - hw..=c as i64 + hw {
        mask[k.rem_euclid(n) as usize] = false;
    }
}

/// Run `f` with this thread's reusable FFT scratch of at least `len`
/// (rustfft's `process` allocates and zeroes a new one on every call).
fn with_scratch<R>(len: usize, f: impl FnOnce(&mut [Complex<f32>]) -> R) -> R {
    thread_local! {
        static SCRATCH: std::cell::RefCell<Vec<Complex<f32>>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    SCRATCH.with(|s| {
        let mut s = s.borrow_mut();
        if s.len() < len {
            s.resize(len, Complex::new(0.0, 0.0));
        }
        f(&mut s[..len])
    })
}

impl OsShared {
    /// Channelizer for the DDC cascade `h` (taps at the input rate) with total
    /// decimation `d`, for a detector FFT of `nfft` bins. None when the
    /// geometry doesn't fit (the per-burst FIR is used instead).
    fn new(h: &[f32], d: usize, nfft: usize, mf: &[f32]) -> Option<Self> {
        let m = 1024usize;
        let n = m * d;
        // The cascade with the matched filter: h * (mf upsampled by d).
        let h_mf: Vec<f32> = if mf.is_empty() {
            Vec::new()
        } else {
            let mut c = vec![0.0f64; h.len() + (mf.len() - 1) * d];
            for (i, &a) in h.iter().enumerate() {
                for (k, &b) in mf.iter().enumerate() {
                    c[i + k * d] += a as f64 * b as f64;
                }
            }
            c.into_iter().map(|x| x as f32).collect()
        };
        // Overlap at least the longest filter, a multiple of d so every block
        // starts on the output grid, and ≥ N/16 so blocks stay cheap.
        let longest = h.len().max(h_mf.len());
        let v = (n / 16).max(longest - 1).div_ceil(d) * d;
        if v >= n || n % nfft != 0 {
            return None;
        }
        let tau = std::f64::consts::TAU;
        let resp = |taps: &[f32]| -> Vec<Complex<f32>> {
            (0..m)
                .map(|kk| {
                    let k = if kk < m / 2 { kk as f64 } else { kk as f64 - m as f64 };
                    let (mut re, mut im) = (0.0f64, 0.0f64);
                    for (t, &c) in taps.iter().enumerate() {
                        let (s, co) = (-tau * k * t as f64 / n as f64).sin_cos();
                        re += c as f64 * co;
                        im += c as f64 * s;
                    }
                    Complex::new(re as f32, im as f32)
                })
                .collect()
        };
        Some(Self {
            n,
            l: n - v,
            v,
            m,
            d,
            bin_ratio: (n / nfft) as i64,
            h: resp(h),
            h_mf: (!h_mf.is_empty()).then(|| resp(&h_mf)),
            mf_adv: (mf.len().saturating_sub(1) / 2 * d) as i64,
            ifft: rustfft::FftPlanner::new().plan_fft_inverse(m),
            fft: rustfft::FftPlanner::new().plan_fft_forward(n),
        })
    }

    /// The channel-rate samples y[j] at input positions s0 + d - 1 + d·j,
    /// j < count (the same instants and filter as the per-burst FIR), mixed
    /// down by `c` channelizer bins. `blocks[i]` is block `b0 + i`.
    fn extract(&self, blocks: &[Arc<Block>], b0: u64, s0: u64, count: usize, c: i64, mf: bool) -> Vec<Complex<f32>> {
        let (n, l, v, m, d) = (self.n as i64, self.l as i64, self.v as i64, self.m, self.d as i64);
        let (resp, adv) = match (&self.h_mf, mf) {
            (Some(h), true) => (h, self.mf_adv),
            _ => (&self.h, 0),
        };
        let tau_rad = std::f64::consts::TAU;
        let n0 = s0 as i64 + d - 1;
        let tau = n0.rem_euclid(d);
        // Filter response with the sub-decimation time advance tau (a phase ramp).
        let ht: Vec<Complex<f32>> = (0..m)
            .map(|kk| {
                let k = if kk < m / 2 { kk as i64 } else { kk as i64 - m as i64 };
                let (s, co) = (tau_rad * ((k * (tau + adv)).rem_euclid(n)) as f64 / n as f64).sin_cos();
                resp[kk] * Complex::new(co as f32, s as f32)
            })
            .collect();
        let scale = 1.0 / n as f32;
        let mut out = vec![Complex::new(0.0f32, 0.0); count];
        let mut z = vec![Complex::new(0.0f32, 0.0); m];
        for (i, blk) in blocks.iter().enumerate() {
            let b = b0 as i64 + i as i64;
            // Outputs whose positions fall in this block's valid span
            // [bL, bL+L), shifted back by the filter's centring advance.
            let lo = ((b * l - adv - n0).max(0) as u64).div_ceil(d as u64).min(count as u64) as usize;
            let hi = (((b + 1) * l - adv - n0).max(0) as u64).div_ceil(d as u64).min(count as u64) as usize;
            if lo >= hi {
                continue;
            }
            blk.with_spectrum(&self.fft, |spec| {
                for (kk, zk) in z.iter_mut().enumerate() {
                    let k = if kk < m / 2 { kk as i64 } else { kk as i64 - m as i64 };
                    *zk = spec[(c + k).rem_euclid(n) as usize] * ht[kk];
                }
            });
            with_scratch(self.ifft.get_inplace_scratch_len(), |s| self.ifft.process_with_scratch(&mut z, s));
            // The block's mix is referenced to its own start; turn it to the
            // burst's (as the per-burst FIR mixes from s0).
            let start = b * l - v;
            let (s, co) = (-tau_rad * ((c * (start - s0 as i64)).rem_euclid(n)) as f64 / n as f64).sin_cos();
            let corr = Complex::new(co as f32, s as f32) * scale;
            for (jp, o) in out.iter_mut().enumerate().take(hi).skip(lo) {
                let pos = n0 + d * jp as i64 - start - tau;
                *o = z[(pos / d) as usize] * corr;
            }
        }
        out
    }
}

/// Frequency-translating decimating FIR (GNU Radio's freq_xlating_fir): the
/// same output as mixing `x` down by `f_off` and running the DDC's cascade,
/// computed only at the output instants. With n = (j + 1)·decim - 1,
///   y[j] = Σ_k h[k] x[n-k] e^{-iω(n-k)} = e^{-iωn} Σ_k (h[k] e^{iωk}) x[n-k],
/// so the mix moves into the taps (rotated once per burst) and one phase
/// correction per output; no pass over the burst at the input rate.
fn xlat_decimate(x: &[Complex<f32>], taps: &[f32], decim: usize, f_off: f64, fs: f64) -> Vec<Complex<f32>> {
    const W: usize = 8;
    let p = taps.len();
    let w = std::f64::consts::TAU * f_off / fs;
    // Rotated taps, reversed so tap i pairs with x[n - p + 1 + i], split
    // re/im and padded to a multiple of W (leading zeros).
    let padded = p.div_ceil(W) * W;
    let pad = padded - p;
    let mut hr = vec![0.0f32; padded];
    let mut hi = vec![0.0f32; padded];
    for k in 0..p {
        let (s, c) = (w * k as f64).sin_cos();
        let i = pad + (p - 1 - k);
        hr[i] = (taps[k] as f64 * c) as f32;
        hi[i] = (taps[k] as f64 * s) as f32;
    }
    let count = x.len() / decim;
    let mut out = Vec::with_capacity(count);
    // Output phase e^{-iωn} by recurrence (one complex multiply per output),
    // re-derived exactly every RESYNC outputs to bound the drift.
    const RESYNC: usize = 1024;
    let cis = |a: f64| {
        let (s, c) = (-a).rem_euclid(std::f64::consts::TAU).sin_cos();
        Complex::new(c, s)
    };
    let step = cis(w * decim as f64);
    let mut rot = Complex::new(1.0f64, 0.0);
    for j in 0..count {
        let n = (j + 1) * decim - 1;
        if j % RESYNC == 0 {
            rot = cis(w * n as f64);
        }
        let (mut ar, mut ai) = ([0.0f32; W], [0.0f32; W]);
        if n + 1 >= padded {
            let win = &x[n + 1 - padded..=n];
            for ((xs, rs), is) in win.chunks_exact(W).zip(hr.chunks_exact(W)).zip(hi.chunks_exact(W)) {
                for l in 0..W {
                    ar[l] += xs[l].re * rs[l] - xs[l].im * is[l];
                    ai[l] += xs[l].re * is[l] + xs[l].im * rs[l];
                }
            }
        } else {
            // Start of the burst: samples before x[0] are zero (as the
            // cascade's zeroed history).
            for i in 0..padded {
                let m = n as isize + 1 - padded as isize + i as isize;
                if m >= 0 {
                    let s = x[m as usize];
                    ar[i % W] += s.re * hr[i] - s.im * hi[i];
                    ai[i % W] += s.re * hi[i] + s.im * hr[i];
                }
            }
        }
        let acc = Complex::new(ar.iter().sum::<f32>(), ai.iter().sum::<f32>());
        out.push(acc * Complex::new(rot.re as f32, rot.im as f32));
        rot *= step;
    }
    out
}

/// A burst job's input: its samples at the capture rate, or its share of the
/// channelizer's block spectra.
enum JobInput {
    Samples(Vec<Complex<f32>>),
    Blocks { blocks: Vec<Arc<Block>>, b0: u64, s0: u64, count: usize, c: i64 },
}

/// The burst demodulator (burstdemod.rs) on the unfiltered channel, by
/// default; XNG_IRIDIUM_DEMOD=legacy runs the previous one (matched-filter
/// pass, unfiltered retry) for comparison.
pub(crate) fn burst_demod() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("XNG_IRIDIUM_DEMOD").is_ok_and(|v| v == "legacy"))
}

/// Every frame the burst demodulator finds in one window.
fn burst_extract(cfg: &ExtractCfg, chan: &[Complex<f32>], f_off: f64) -> Vec<Found> {
    crate::burstdemod::demod_burst(chan, cfg.freq_hz(f_off), true)
        .into_iter()
        .map(|f| (f.uw_pos, WidebandBurst { offset_hz: f_off + f.cfo_hz, bits: f.bits, alt_bits: None, soft: None }))
        .collect()
}

/// Downmix one finished burst to the channel rate and demodulate.
fn extract(cfg: &ExtractCfg, input: JobInput, f_off: f64) -> Vec<Found> {
    let samples = match input {
        JobInput::Samples(s) => s,
        JobInput::Blocks { blocks, b0, s0, count, c } => {
            let os = cfg.os.as_ref().expect("block job without channelizer");
            if burst_demod() {
                return burst_extract(cfg, &os.extract(&blocks, b0, s0, count, c, false), f_off);
            }
            let plain = || os.extract(&blocks, b0, s0, count, c, false);
            if os.h_mf.is_none() {
                return extract_chan(None, plain, f_off, coarse(cfg));
            }
            let mf = os.extract(&blocks, b0, s0, count, c, true);
            return extract_chan(Some(mf), plain, f_off, coarse(cfg));
        }
    };
    let samples = &samples[..];
    // Mix to baseband and decimate with a proper windowed-sinc DDC.
    // A boxcar-of-decim averager is a poor anti-alias filter: its sinc
    // sidelobes fold ~8 dB of wideband noise into the 250 kHz channel
    // (measured peak/mean 8.5 dB vs 16.6 dB through a real anti-alias
    // FIR on the same burst) — enough to push a marginal burst below
    // the demod's acquisition gate. The DDC's two-stage Blackman-Harris
    // FIR rejects the out-of-channel noise the same way the
    // single-channel decoder does.
    let chan = match &cfg.xlat {
        Some((taps, decim)) => xlat_decimate(samples, taps, *decim, f_off, cfg.input_rate),
        None => {
            let Ok(mut ddc) = Ddc::new(cfg.input_rate, CHANNEL_RATE, f_off, cfg.passband_hz) else {
                return Vec::new();
            };
            let mut chan: Vec<Complex<f32>> = Vec::new();
            ddc.process(samples, &mut chan);
            chan
        }
    };
    if burst_demod() {
        return burst_extract(cfg, &chan, f_off);
    }
    let mf = (!cfg.mf_taps.is_empty()).then(|| matched_filter(&chan, &cfg.mf_taps));
    extract_chan(mf, move || chan, f_off, coarse(cfg))
}

/// Live load shedding is on: the legacy demod skips its residual-CFO grid.
fn coarse(cfg: &ExtractCfg) -> bool {
    cfg.lightened.load(Ordering::Relaxed)
}

/// Demodulate one burst: its matched-filter samples (None: no matched filter),
/// and its unfiltered samples on demand. Both filters, one frame per slot.
fn extract_chan(
    mf_chan: Option<Vec<Complex<f32>>>,
    plain: impl FnOnce() -> Vec<Complex<f32>>,
    f_off: f64,
    coarse: bool,
) -> Vec<Found> {
    // Two candidate demods, one per filter: the RRC matched filter rescues
    // weak bursts, the unfiltered path keeps clean strong ones the matched
    // filter would corrupt, and only the frame decode (BCH/CRC) can tell
    // which is right. The matched filter recovers most frames, so it runs
    // first over the whole burst; the unfiltered demod then retries only
    // the slots whose matched-filter frame failed validation (a narrow
    // search around each), or the whole burst if the matched filter found
    // no valid frame. One frame per slot is emitted, in time order.
    let Some(mf_chan) = mf_chan else {
        return demod_channel(plain(), f_off, None, coarse);
    };
    let mf = demod_channel(mf_chan, f_off, None, coarse);
    let mf_valid: Vec<bool> = mf.iter().map(|(_, b)| crate::bits_valid(&b.bits)).collect();
    let failed: Vec<f64> = mf.iter().zip(&mf_valid).filter(|(_, &v)| !v).map(|((p, _), _)| *p).collect();
    if !mf.is_empty() && failed.is_empty() {
        return mf;
    }
    // No valid matched-filter frame at all: its slots may be false locks,
    // so scan the whole burst unfiltered rather than only those slots.
    let chan = plain();
    let plain = if failed.len() == mf.len() {
        demod_channel(chan, f_off, None, coarse)
    } else {
        demod_channel(chan, f_off, Some(&failed), coarse)
    };
    // Same frame from both filters: unique words within a few symbols.
    let same_slot = |a: f64, b: f64| (a - b).abs() < 4.0 * CHANNEL_RATE / crate::demod::SYMBOL_RATE;
    let mut keep: Vec<(f64, bool, WidebandBurst)> = Vec::new();
    for ((pos, b), ok) in mf.into_iter().zip(mf_valid) {
        keep.push((pos, ok, b));
    }
    for (pos, b) in plain {
        let ok = crate::bits_valid(&b.bits);
        match keep.iter().position(|(p, ..)| same_slot(*p, pos)) {
            // The matched filter's frame for this slot failed; take this one if it decodes.
            Some(i) if !keep[i].1 && ok => keep[i] = (pos, true, b),
            Some(_) => {}
            // A slot only the unfiltered demod found.
            None => keep.push((pos, ok, b)),
        }
    }
    keep.sort_by(|a, b| a.0.total_cmp(&b.0));
    keep.into_iter().map(|(p, _, b)| (p, b)).collect()
}

/// Seed the per-burst noise floor and run the single-channel demodulator on
/// one (optionally matched-filtered) channel segment; returns every frame it
/// recovers with its unique word's position, offset back to the capture
/// center. `targets`: only the slots near these unique-word positions.
fn demod_channel(mut chan: Vec<Complex<f32>>, f_off: f64, targets: Option<&[f64]>, coarse: bool) -> Vec<Found> {
    // Robust noise-floor estimate (20th percentile of channel power): the
    // segment is pre-roll + burst + post, so a low order statistic lands in
    // the noise regardless of burst length. Seeds the demod, whose own EMA
    // floor would not converge within this short isolated segment.
    let noise_floor = if chan.is_empty() {
        1.0
    } else {
        let mut powers: Vec<f32> = chan.iter().map(|s| s.norm_sqr()).collect();
        let k = powers.len() / 5;
        powers.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
        powers[k]
    };
    // Quiet tail so the demod's burst-end detection and lookahead complete.
    chan.extend(std::iter::repeat(Complex::new(0.0f32, 0.0)).take((CHANNEL_RATE * 0.15) as usize));
    let mut demod = IridiumDemod::new(CHANNEL_RATE);
    demod.seed_noise(noise_floor);
    if coarse {
        demod.set_coarse_cfo();
    }
    // gr-iridium-style: decode every frame in the already-detected burst
    // window (handle_multiple_frames_per_burst), no gate. `burst_start` is
    // the pre-roll length in channel samples. XNG_IRIDIUM_STREAMING=1 falls
    // back to the gated streaming demod.
    let bursts = if let Some(ts) = targets {
        demod.acquire_at(&chan, PRE_S * CHANNEL_RATE, ts)
    } else if std::env::var("XNG_IRIDIUM_STREAMING").is_ok() {
        demod.process(&chan)
    } else {
        demod.acquire_multi(&chan, PRE_S * CHANNEL_RATE)
    };
    bursts
        .into_iter()
        .map(|b| {
            (b.uw_pos, WidebandBurst { offset_hz: f_off + b.cfo_hz, bits: b.bits, alt_bits: None, soft: b.soft })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The direct form `matched_filter` replaced: every tap bounds-checked.
    fn naive(x: &[Complex<f32>], taps: &[f32]) -> Vec<Complex<f32>> {
        let half = (taps.len() / 2) as isize;
        (0..x.len() as isize)
            .map(|i| {
                let mut acc = Complex::new(0.0f32, 0.0);
                for (k, &tap) in taps.iter().enumerate() {
                    let idx = i + k as isize - half;
                    if idx >= 0 && (idx as usize) < x.len() {
                        acc += x[idx as usize] * tap;
                    }
                }
                acc
            })
            .collect()
    }

    #[test]
    fn matched_filter_matches_naive() {
        let taps = crate::modulate::rrc_taps(10.0, 51, 0.4);
        for len in [0usize, 1, 7, 25, 50, 51, 52, 77, 300] {
            let x: Vec<Complex<f32>> =
                (0..len).map(|i| Complex::new((i as f32 * 0.37).sin(), (i as f32 * 0.11).cos())).collect();
            let a: Vec<(u32, u32)> = matched_filter(&x, &taps).iter().map(|c| (c.re.to_bits(), c.im.to_bits())).collect();
            let b: Vec<(u32, u32)> = naive(&x, &taps).iter().map(|c| (c.re.to_bits(), c.im.to_bits())).collect();
            assert_eq!(a, b, "len {len}");
        }
    }
}
