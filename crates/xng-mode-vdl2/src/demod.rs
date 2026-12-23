//! VDL2 D8PSK burst demodulator.
//!
//! Input: complex channel IQ at 50 kHz (≈4.76 samples/symbol at
//! 10 500 sym/s — symbol instants are interpolated, so no integer
//! relationship is required between channel rate and symbol rate).
//!
//! Acquisition: differential correlation against the 16-symbol unique
//! word; the correlation phase yields the per-symbol carrier offset
//! rotation. Demod: decision-feedback differential detection — each
//! symbol's phase is taken against a reference that averages the past
//! symbols, each rotated by its decided phase step, rather than against
//! the previous symbol alone — → nearest π/4 multiple → inverse Gray
//! triplet, with decision-directed phase-drift tracking; bits are
//! descrambled on the fly, the 25-bit header gives the
//! transmission length, and the burst completes through deinterleave/RS
//! into an AVLC bit stream. A burst that fails header, RS or FCS under
//! DF-DD is retried with plain differential detection and at slightly
//! shifted symbol timings (`RETIME_SHIFTS`) before it is given up. A pass
//! ends early when the power leaves (`DROPOUT_RATIO`) or the symbols turn out
//! not to be 8PSK (`JUNK_RESIDUAL`).

use crate::avlc;
use crate::header::{self, HEADER_BITS};
use crate::interleave;
use crate::scramble::Scrambler;
use num_complex::Complex;
use std::f32::consts::PI;
use std::sync::atomic::{AtomicUsize, Ordering as AOrd};

/// Failure-funnel counters for off-air studies (see examples/offair.rs).
pub static STAT_FIT_PASS: AtomicUsize = AtomicUsize::new(0);
pub static STAT_HDR_FAIL: AtomicUsize = AtomicUsize::new(0);
pub static STAT_RS_FAIL: AtomicUsize = AtomicUsize::new(0);
pub static STAT_SOFT_OK: AtomicUsize = AtomicUsize::new(0);
pub static STAT_BURST_OK: AtomicUsize = AtomicUsize::new(0);
/// Bursts decoded only on a timing-shifted pass (`RETIME_SHIFTS`).
pub static STAT_RETIME_OK: AtomicUsize = AtomicUsize::new(0);
/// Bursts recovered by paired-symbol differential Chase on RS/FCS failure.
pub static STAT_CHASE_OK: AtomicUsize = AtomicUsize::new(0);
/// RS-corrected bursts that carried no FCS-valid AVLC frame (RS miscorrection).
pub static STAT_FCS_FAIL: AtomicUsize = AtomicUsize::new(0);
/// Collections abandoned mid-burst by the energy-dropout gate (PERF-21):
/// the header passed FEC, but received power fell near the noise floor for
/// several consecutive blocks before the declared length was reached — a
/// false lock whose tail decayed into silence (or a pure noise lock with a
/// large bogus declared length), not a real transmission.
pub static STAT_COLLECT_DROPOUT: AtomicUsize = AtomicUsize::new(0);
/// Collections abandoned because their symbols were not 8PSK
/// (`JUNK_RESIDUAL`): a false lock on noise strong enough to pass the
/// energy-dropout gate, or now and then a real burst too weak to decode.
/// Without the gate these would end in `STAT_RS_FAIL` or `STAT_FCS_FAIL`.
pub static STAT_COLLECT_JUNK: AtomicUsize = AtomicUsize::new(0);
use xng_dsp::rs::ReedSolomon;

pub const SYMBOL_RATE: f64 = 10_500.0;
/// Representative VDL2 carrier (band 136.7–137.0 MHz) for converting a
/// measured CFO in Hz to ppm — exact channel doesn't matter at ppm scale.
const VDL2_BAND_HZ: f64 = 136_975_000.0;

/// Unique word as Δφ multiples of π/4 (Annex 10 §6.4.3.1.1.2).
pub(crate) const UW_DELTAS: [u8; 16] = [0, 3, 2, 4, 0, 1, 6, 4, 1, 7, 2, 5, 6, 5, 7, 3];

/// Gray map (Table 6-1): triplet index (X | Y<<1 | Z<<2, X first/LSB)
/// → Δφ in π/4 units.
pub const GRAY_FWD: [u8; 8] = [0, 7, 3, 4, 1, 6, 2, 5];
/// Δφ index → (X, Y, Z).
pub const GRAY_INV: [(u8, u8, u8); 8] = [
    (0, 0, 0),
    (0, 0, 1),
    (0, 1, 1),
    (0, 1, 0),
    (1, 1, 0),
    (1, 1, 1),
    (1, 0, 1),
    (1, 0, 0),
];

const CORR_THRESHOLD: f32 = 0.6;
/// Maximum weighted residual variance (rad²) of the coherent preamble
/// fit for a candidate to count as a UW (true preambles on the off-air
/// capture fit below ~0.11; random data above ~0.5).
const FIT_COST_MAX: f32 = 0.25;
/// `Collect`'s energy-dropout gate (PERF-21): block size in symbols. Short
/// enough that a false lock whose tail decays into silence (or that locks
/// on a dip between bursts) is caught within a block or two instead of
/// running up to the header-declared length; 32 symbols is ≈3 ms at
/// 100 kS/s, far shorter than any real inter-burst gap this matters for.
const DROPOUT_BLOCK_SYMS: usize = 32;
/// Reject (abandon) a `Collect` once `DROPOUT_BLOCKS` consecutive blocks
/// average below this multiple of the hunt's noise-floor estimate at lock
/// time (`Collecting::lock_noise`, a snapshot of `Vdl2Demod::noise` — the
/// same value the hunt's energy gate uses). Chosen from measured
/// block-power/floor ratios (measured with `examples/vdl2_late.rs`, PERF-21);
/// every genuine decode across two off-air fixtures and a synthetic sweep (30/20 dB
/// in-channel SNR, isolated and busy-channel) had a worst-case block ratio
/// of 29.3 (and otherwise ≥41); `DROPOUT_RATIO = 8.0` leaves a 3.7× margin
/// below that floor while still catching the great majority of tail/noise
/// locks, whose blocks sit within ~1–2× the floor once they're off any real
/// signal.
const DROPOUT_RATIO: f32 = 8.0;
/// Consecutive low blocks required before abandoning (PERF-21): no observed
/// genuine decode ever had even a single block below `DROPOUT_RATIO` (so
/// `DROPOUT_BLOCKS = 1` was also zero-false-positive on every measured
/// corpus), but requiring two independent confirmations costs nothing in
/// practice and guards against a one-off noisy reading mid-burst.
const DROPOUT_BLOCKS: u32 = 2;
/// Abandon a `Collect` whose symbols so far average more than this phase
/// residual (rad), checked every `JUNK_SYMS` symbols. Random phases are
/// uniform within ±π/8 of the nearest step, so noise averages π/16 = 0.196
/// (sd 0.010 over 128 symbols). Of the 79 bursts at least this long that
/// decoded in 5 minutes of off-air channels, the worst averaged 0.123.
/// Without this gate, wideband noise that pulses (so the floor estimate stays
/// low) keeps one false lock after another running to a declared length of up
/// to 16,000 bits, once per pass in `PASSES`, and the decoder falls behind
/// real time.
const JUNK_RESIDUAL: f32 = 0.175;
/// Symbols between `JUNK_RESIDUAL` checks. Shorter bursts are never judged:
/// they are cheap, and good ones reach 0.18.
const JUNK_SYMS: usize = 128;
const ENERGY_FACTOR: f32 = 12.0;
const NOISE_ALPHA: f32 = 1e-4;
/// Carrier-drift loop gain (rad of correction per rad of decision residual).
/// With the averaged DF-DD reference below, a slower loop decodes more: on
/// a 5-minute KHVN off-air capture, 0.02–0.05 all beat 0.1, and 0.2 lost
/// frames.
const PHASE_GAIN: f32 = 0.03;
/// Decision-feedback differential detection (DF-DD) memory. Plain
/// differential detection compares each symbol with the previous one, so
/// both carry noise; DF-DD compares it with `s[k-1] + β·ref[k-1]·e^{jΔφ}`,
/// the past symbols rotated by their decided phase steps and summed, whose
/// noise averages down (effective memory 1/(1-β) ≈ 3 symbols). β → 1
/// approaches coherent detection but follows residual carrier drift worse;
/// on the KHVN capture 0.7–0.8 decoded the most (0.9 less, 0.93 ≈ plain).
const DFDD_BETA: f32 = 0.7;
/// Symbol-timing offsets (in symbols) tried after DF-DD and plain-DD fail
/// at the preamble fit's timing. The 16-symbol UW fit scatters by ~0.03
/// symbol (sd, off-air) around the burst's best sampling instant; retrying
/// the already-buffered burst at ±0.05 and ±0.10 symbols costs demod work
/// only, and RS + AVLC FCS arbitrate every pass.
const RETIME_SHIFTS: [f64; 4] = [0.05, -0.05, 0.1, -0.1];
/// Pass schedule `(timing_shift_symbols, dfdd_beta)`: DF-DD at fit timing,
/// plain-DD fallback at fit timing, then DF-DD at `RETIME_SHIFTS`.
const PASSES: [(f64, f32); 6] = [
    (0.0, DFDD_BETA),
    (0.0, 0.0),
    (RETIME_SHIFTS[0], DFDD_BETA),
    (RETIME_SHIFTS[1], DFDD_BETA),
    (RETIME_SHIFTS[2], DFDD_BETA),
    (RETIME_SHIFTS[3], DFDD_BETA),
];
/// Paired-symbol differential Chase: max doubtful data symbols considered
/// when hard/erasure RS fails (up to 4 single-pair + 6 double-pair hard-RS
/// trials, validated by AVLC FCS).
const CHASE_CANDIDATES: usize = 4;
/// Minimum |phase residual| (rad, half-boundary is π/8 ≈ 0.393) for a data
/// symbol to qualify as a paired-symbol Chase flip candidate.
const CHASE_MIN_RESIDUAL: f32 = 0.20;
/// Channel samples per noise-floor block (0.64 ms at 100 kS/s): short
/// enough that a 5 ms inter-burst gap holds several noise-only blocks.
const FLOOR_BLOCK: usize = 64;
/// Floor subsampling stride: the channel is oversampled ~5× against its
/// noise bandwidth, so every 4th sample keeps the block statistics.
const FLOOR_STEP: usize = 4;
/// Sliding window of block means the reference floor is a percentile of.
const FLOOR_WINDOW_S: f64 = 1.0;
/// Percentile of the window's block means taken as the reference floor: it
/// stays on noise while more than 5% of the window's blocks are idle.
const FLOOR_PERCENTILE: f64 = 0.05;
/// Ceiling on the tracking floor as a multiple of the reference. On
/// stationary noise the tracking floor sits ~1.75× the reference (2–6× on
/// the non-stationary vdl2_105k fixture), so the ceiling only engages when
/// the tracking floor has been dragged toward signal power (occupancy ×
/// burst power, a second stable state of the below-gate EMA).
const FLOOR_CEILING_RATIO: f32 = 8.0;
/// Blocks whose minimum seeds the tracking floor (replacing the 1e-6 start,
/// which left the gate open on noise for seconds after every cold start).
const FLOOR_SEED_BLOCKS: usize = 8;
/// A seed this far above the later reference floor was taken on a
/// transmission, not on noise: the stream opened on a burst. On noise the
/// seed (a minimum of block means) sits at or below the reference (a low
/// percentile of them).
const STARTUP_SIGNAL_RATIO: f32 = 4.0;
/// How long the startup samples are kept for a re-hunt while the seed might
/// still prove to be signal: past the longest burst the header gate accepts
/// (16 000 bits ≈ 0.51 s), the reference floor has seen idle blocks.
const STARTUP_RETAIN_S: f64 = 0.6;
/// Floor histogram: 0.25 dB bins over [-160, +40] dB.
const FLOOR_BINS_PER_DB: f32 = 4.0;
const FLOOR_DB_MIN: f32 = -160.0;
const FLOOR_BINS: usize = 800;

/// Dip-robust reference noise floor: a low percentile of block mean powers
/// over the last `FLOOR_WINDOW_S`. Averaging over a block removes the deep
/// single-sample noise dips that make a window minimum useless as a gate
/// reference; the percentile ignores bursts. Block means live in a ring
/// (arrival order) and a log histogram, so a completed block costs one
/// increment and one decrement, and the percentile is read once per chunk.
/// Exactly zero samples (zero-padded file starts) are skipped.
struct NoiseFloor {
    block_sum: f32,
    block_len: usize,
    /// Input position modulo `FLOOR_STEP`, keeping the subsample grid
    /// continuous across chunks.
    phase: usize,
    /// Histogram bin of each completed block, in arrival order.
    ring: Box<[u16]>,
    next: usize,
    filled: usize,
    hist: Box<[u32]>,
    /// Minimum of the first `FLOOR_SEED_BLOCKS` block means.
    seed_min: f32,
    /// Seed for the tracking floor, until taken.
    seed: Option<f32>,
    /// The percentile (linear power), once `FLOOR_SEED_BLOCKS` blocks exist.
    value: Option<f32>,
}

impl NoiseFloor {
    fn new(channel_rate: f64) -> Self {
        let blocks = (FLOOR_WINDOW_S * channel_rate / FLOOR_BLOCK as f64).ceil().max(1.0) as usize;
        Self {
            block_sum: 0.0,
            block_len: 0,
            phase: 0,
            ring: vec![0; blocks].into_boxed_slice(),
            next: 0,
            filled: 0,
            hist: vec![0; FLOOR_BINS].into_boxed_slice(),
            seed_min: f32::MAX,
            seed: None,
            value: None,
        }
    }

    fn push(&mut self, input: &[Complex<f32>]) {
        let start = (FLOOR_STEP - self.phase) % FLOOR_STEP;
        for x in input.iter().skip(start).step_by(FLOOR_STEP) {
            let p = x.norm_sqr();
            if p == 0.0 {
                continue;
            }
            self.block_sum += p;
            self.block_len += 1;
            if self.block_len == FLOOR_BLOCK / FLOOR_STEP {
                self.complete_block();
            }
        }
        self.phase = (self.phase + input.len()) % FLOOR_STEP;
        self.refresh();
    }

    fn complete_block(&mut self) {
        let mean = self.block_sum / (FLOOR_BLOCK / FLOOR_STEP) as f32;
        self.block_sum = 0.0;
        self.block_len = 0;
        if self.filled < FLOOR_SEED_BLOCKS {
            self.seed_min = self.seed_min.min(mean);
            if self.filled + 1 == FLOOR_SEED_BLOCKS {
                self.seed = Some(self.seed_min);
            }
        }
        let bin = ((10.0 * mean.log10() - FLOOR_DB_MIN) * FLOOR_BINS_PER_DB)
            .clamp(0.0, (FLOOR_BINS - 1) as f32) as usize;
        if self.filled == self.ring.len() {
            self.hist[usize::from(self.ring[self.next])] -= 1;
        } else {
            self.filled += 1;
        }
        self.ring[self.next] = bin as u16;
        self.next = (self.next + 1) % self.ring.len();
        self.hist[bin] += 1;
    }

    fn refresh(&mut self) {
        if self.filled < FLOOR_SEED_BLOCKS {
            return;
        }
        let target = ((self.filled - 1) as f64 * FLOOR_PERCENTILE).round() as u32;
        let mut acc = 0u32;
        for (b, &n) in self.hist.iter().enumerate() {
            acc += n;
            if acc > target {
                let db = FLOOR_DB_MIN + (b as f32 + 0.5) / FLOOR_BINS_PER_DB;
                self.value = Some(10f32.powf(db / 10.0));
                return;
            }
        }
    }
}

/// How a collection pass failed. The first pass's outcome decides the
/// statistics and the hunt rewind once every pass has failed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass0Fail {
    None,
    Header,
    Dropout,
    Junk,
    Fcs,
    Rs,
    /// The input ended inside Pass 0 (see [`Vdl2Demod::finish`]).
    Truncated,
}

struct Collecting {
    /// Start of the UW that began this collection (+1 sample is the
    /// re-hunt point when the burst turns out to be a false lock).
    uw_start: f64,
    /// Absolute sample position of the next symbol center.
    next_pos: f64,
    /// Per-symbol carrier rotation estimate (radians); PLL-tracked during
    /// collection.
    theta: f32,
    /// The initial preamble-fit carrier-rotation estimate (rad/symbol),
    /// preserved (unlike `theta`, which drifts) for the burst's freq skew.
    cfo: f32,
    /// DF-DD phase reference: the decided-phase-aligned, β-weighted sum of
    /// the symbols so far (the last UW symbol at the start).
    prev: Complex<f32>,
    /// DF-DD memory for this pass: `DFDD_BETA`, or 0 (plain differential
    /// detection) on the fallback pass over a burst that failed with it.
    beta: f32,
    /// Index into `PASSES` for this attempt.
    pass: usize,
    /// Outcome of Pass 0 so final failure attribution and rewind semantics
    /// reflect Pass 0 rather than whichever shifted pass ran last.
    pass0_fail: Pass0Fail,
    /// Pass 0's collection when it failed RS and `VDL2_DUMP_BITS` is set,
    /// carried through the retries so the RS-failure dump shows that pass.
    rs_dump: Option<Box<RsDump>>,
    /// Descrambled bits collected so far.
    bits: Vec<u8>,
    /// Per-symbol decision confidence: |phase residual| at the π/4 grid
    /// (small = confident). One entry per data symbol.
    conf: Vec<f32>,
    /// Decided D8PSK phase-step indices (0..8) per symbol, kept for paired
    /// Chase recovery on RS/FCS failure.
    idxs: Vec<u8>,
    /// Signed phase residual (rad) per symbol; its sign gives the adjacent
    /// D8PSK step direction for paired Chase flips.
    sres: Vec<f32>,
    scr: Scrambler,
    /// Total bits to collect once the header is decoded.
    needed: Option<usize>,
    /// Energy-dropout gate (PERF-21): running power sum of the current
    /// `DROPOUT_BLOCK_SYMS`-symbol block, and how many symbols it holds.
    dropout_energy: f32,
    dropout_syms: u32,
    /// Consecutive blocks whose mean power fell below the gate.
    dropout_low_run: u32,
    /// The hunt's noise-floor estimate (`Vdl2Demod::noise`) at the moment
    /// this lock was accepted, not re-read live: the floor is also updated
    /// once per `process()` call from the chunk's own samples (including,
    /// once a long collection has run a while, this very burst's own
    /// power), so a live read could end up comparing the burst to itself.
    /// A snapshot at lock time is also truer to "the hunt's noise floor":
    /// what the gate saw when it accepted this candidate, not whatever it
    /// has drifted to since.
    lock_noise: f32,
}

/// The collection that failed RS on Pass 0, kept for the `VDL2_DUMP_BITS`
/// dump while later passes reuse the live buffers.
struct RsDump {
    needed: usize,
    bits: Vec<u8>,
    conf: Vec<f32>,
}

/// Why a `Collect` ended without a decoded burst.
enum CollectFail {
    /// The header-declared length failed its FEC check.
    Header,
    /// The energy-dropout gate fired (PERF-21): see `DROPOUT_RATIO`.
    Dropout,
    /// The symbols are not 8PSK: see `JUNK_RESIDUAL`.
    Junk,
}

enum State {
    Hunt,
    Collect(Box<Collecting>),
}

/// Whether samples hunted against the startup floor seed may need hunting
/// again with a corrected floor.
enum Startup {
    /// The floor seed does not exist yet (the gate is still open).
    Seeding,
    /// Seeded while the hunt stood at absolute position `from`: samples from
    /// there on are kept until the seed proves to be noise (or ages out) or
    /// signal (hunt them again). Earlier samples met the open gate.
    Watching { seed: f32, from: f64 },
    Settled,
}

pub struct Vdl2Demod {
    /// Refined UW position of the last collection that failed RS: a
    /// re-hunt that refines back to the same position is skipped past
    /// instead of retried (the decode is deterministic — retrying the
    /// identical burst livelocks until the noise floor rises).
    last_rs_fail: f64,
    sps: f64,
    /// Channel samples; index 0 is absolute sample `start_abs`.
    buf: Vec<Complex<f32>>,
    start_abs: f64,
    /// Hunt cursor (absolute).
    cursor: f64,
    /// Tracking noise floor: below-gate EMA with a slow up-creep, seeded
    /// from and capped by `floor`.
    noise: f32,
    floor: NoiseFloor,
    startup: Startup,
    /// Samples retained for a startup re-hunt (`STARTUP_RETAIN_S`).
    startup_retain: f64,
    state: State,
    level: f32,
    /// Optional CFO reject: candidates whose preamble-fit carrier offset
    /// exceeds this many ppm (relative to the VDL2 band) are skipped (VDL2-7).
    max_ppm: Option<f64>,
    /// Conjugated expected UW phasor per Δφ (index 0 unused).
    uw_ref_conj: [Complex<f32>; 16],
    /// Cumulative UW phase ramp for the preamble fit.
    uw_ramp: [f32; 16],
    /// Recycled per-burst buffers (bits, conf, idxs, sres) so steady-state
    /// bursts do not reallocate.
    spare: (Vec<u8>, Vec<f32>, Vec<u8>, Vec<f32>),
    /// `VDL2_DEBUG` set (read once at construction).
    debug: bool,
    /// `VDL2_DUMP_BITS` directory (read once at construction).
    dump_dir: Option<String>,
    /// Retry failed bursts at shifted symbol timings (`RETIME_SHIFTS`).
    retime: bool,
    /// Try paired-symbol differential Chase flips on RS/FCS failure.
    paired_chase: bool,
}

/// A demodulated, descrambled, RS-corrected burst: the AVLC bit stream.
pub struct Burst {
    pub bits: Vec<u8>,
    /// FCS-valid AVLC frames scanned from `bits` (never empty).
    pub frames: Vec<avlc::AvlcFrame>,
    pub rs_corrected: usize,
    /// Carrier frequency offset (Hz) measured from the preamble fit (VDL2-7).
    pub freq_skew_hz: f32,
    /// EVM-derived per-burst SNR (dB) from the symbol decision residuals (VDL2-8).
    pub snr_db: f32,
    /// Transmission length from the burst header, bits.
    pub tl_bits: usize,
    /// Header bits corrected by the header FEC (0 or 1).
    pub hdr_bits_fixed: u8,
    /// Channel noise-floor estimate at the burst (dBFS).
    pub noise_dbfs: f32,
}

impl Vdl2Demod {
    pub fn new(channel_rate: f64) -> Self {
        let mut uw_ref_conj = [Complex::new(0.0f32, 0.0); 16];
        let mut uw_ramp = [0.0f32; 16];
        for k in 1..16 {
            uw_ref_conj[k] = Complex::from_polar(1.0, UW_DELTAS[k] as f32 * PI / 4.0).conj();
            uw_ramp[k] = uw_ramp[k - 1] + UW_DELTAS[k] as f32 * PI / 4.0;
        }
        Self {
            uw_ref_conj,
            uw_ramp,
            spare: (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
            debug: std::env::var("VDL2_DEBUG").is_ok(),
            dump_dir: std::env::var("VDL2_DUMP_BITS").ok(),
            retime: true,
            paired_chase: true,
            sps: channel_rate / SYMBOL_RATE,
            buf: Vec::new(),
            start_abs: 0.0,
            cursor: 0.0,
            noise: 1e-6,
            floor: NoiseFloor::new(channel_rate),
            startup: Startup::Seeding,
            startup_retain: STARTUP_RETAIN_S * channel_rate,
            state: State::Hunt,
            last_rs_fail: f64::NEG_INFINITY,
            level: 0.0,
            max_ppm: None,
        }
    }

    /// Set the CFO reject threshold (ppm relative to the VDL2 band); `None`
    /// disables it (the default — every CFO-fit candidate is accepted).
    pub fn set_max_ppm(&mut self, ppm: Option<f64>) {
        self.max_ppm = ppm;
    }

    /// Enable or disable timing-shifted retries (`RETIME_SHIFTS`, on by default).
    pub fn set_retime(&mut self, on: bool) {
        self.retime = on;
    }

    /// Enable or disable paired-symbol differential Chase recovery on RS/FCS
    /// failure (on by default).
    pub fn set_paired_chase(&mut self, on: bool) {
        self.paired_chase = on;
    }

    /// Linear interpolation at an absolute sample position.
    fn sample(&self, abs_pos: f64) -> Option<Complex<f32>> {
        let rel = abs_pos - self.start_abs;
        if rel < 0.0 {
            return None;
        }
        let i = rel.floor() as usize;
        if i + 1 >= self.buf.len() {
            return None;
        }
        let frac = (rel - i as f64) as f32;
        Some(self.buf[i] * (1.0 - frac) + self.buf[i + 1] * frac)
    }

    /// Correlate the UW assuming the first UW symbol center is at `pos`.
    /// Returns (metric 0..1, carrier rotation per symbol). The metric is
    /// zeroed when the per-symbol energies are wildly uneven — a high
    /// normalized correlation from a couple of strong points (burst edge
    /// against silence) is a false lock, not a preamble.
    fn uw_correlate(&self, pos: f64) -> Option<(f32, f32)> {
        let mut corr = Complex::new(0.0f32, 0.0);
        let mut norm = 0.0f32;
        let mut min_d = f32::MAX;
        let mut prev = self.sample(pos)?;
        for (j, &expected_conj) in self.uw_ref_conj.iter().enumerate().skip(1) {
            let s = self.sample(pos + j as f64 * self.sps)?;
            let d = s * prev.conj();
            prev = s;
            corr += d * expected_conj;
            let dn = d.norm();
            norm += dn;
            min_d = min_d.min(dn);
        }
        if norm < 1e-9 {
            return None;
        }
        // Weak per-symbol energy consistency gate: a lock straddling the
        // burst edge has near-zero products against silence (kill it), but
        // at 4.76 samples/symbol real preambles legitimately dip on phase
        // transitions — the original 0.25·mean gate rejected most off-air
        // bursts on the sigidwiki capture (2 vs 11 frames decoded), and
        // even 0.05 costs real bursts; 0.01 keeps the edge protection
        // without the sensitivity loss.
        let mean_d = norm / (UW_DELTAS.len() - 1) as f32;
        if min_d < 0.01 * mean_d {
            return Some((0.0, 0.0));
        }
        Some((corr.norm() / norm, corr.arg()))
    }

    /// Coherent preamble fit (dumpvdl2's approach, in least-squares
    /// form): over a fine timing grid around `pos`, compare the
    /// unwrapped per-symbol phase trajectory of the 16 UW symbols
    /// against the known cumulative UW phase ramp, and fit
    /// residual ≈ a + b·k weighted by sample energy. The minimum-cost
    /// grid point jointly yields timing, carrier phase (a, absorbed by
    /// the differential decisions) and per-symbol CFO (b) — far less
    /// noisy than the argument of the differential correlation, which
    /// only uses 15 transitions non-coherently.
    /// Returns (uw_pos, theta) or None when the buffer cannot cover the
    /// search window yet.
    fn preamble_fit(&self, pos: f64) -> Option<(f64, f32, f32)> {
        let pr = &self.uw_ramp;
        let mut best: Option<(f32, f64, f32)> = None; // (cost, pos, theta)
        // Search ±0.7 symbol (at least ±3 samples): the differential
        // trigger localizes the UW no better than a fraction of a symbol,
        // and its peak width in samples scales with the channel rate.
        let half = (0.63 * self.sps).max(3.0);
        let mut t = -half;
        while t <= half {
            let cand = pos + t;
            t += 0.25;
            if cand < self.start_abs {
                continue;
            }
            let mut r = [0.0f32; 16];
            let mut w = [0.0f32; 16];
            for k in 0..16 {
                let s = self.sample(cand + k as f64 * self.sps)?;
                r[k] = s.arg() - pr[k];
                w[k] = s.norm_sqr();
            }
            // Sequential unwrap of the residual trajectory.
            for k in 1..16 {
                let mut d = r[k] - r[k - 1];
                while d > PI {
                    r[k] -= 2.0 * PI;
                    d = r[k] - r[k - 1];
                }
                while d < -PI {
                    r[k] += 2.0 * PI;
                    d = r[k] - r[k - 1];
                }
            }
            // Weighted least squares r_k ≈ a + b·k.
            let sw: f32 = w.iter().sum();
            if sw < 1e-12 {
                continue;
            }
            let kbar = w.iter().enumerate().map(|(k, &wk)| wk * k as f32).sum::<f32>() / sw;
            let rbar = w.iter().zip(&r).map(|(&wk, &rk)| wk * rk).sum::<f32>() / sw;
            let mut num = 0.0f32;
            let mut den = 0.0f32;
            for k in 0..16 {
                let dk = k as f32 - kbar;
                num += w[k] * dk * (r[k] - rbar);
                den += w[k] * dk * dk;
            }
            if den < 1e-12 {
                continue;
            }
            let b = num / den;
            let a = rbar - b * kbar;
            let mut cost = 0.0f32;
            for k in 0..16 {
                let e = r[k] - a - b * k as f32;
                cost += w[k] * e * e;
            }
            cost /= sw;
            if best.map(|(c, _, _)| cost < c).unwrap_or(true) {
                best = Some((cost, cand, b));
            }
        }
        best.map(|(c, p, th)| (p, th, c))
    }

    /// Hunt for a UW; returns the refined first-UW-symbol position.
    fn hunt(&mut self) -> Option<(f64, f32)> {
        // Span covers the preamble-fit search window (pos+3 + 15 symbols).
        let span = 19.0 * self.sps;
        let end_abs = self.start_abs + self.buf.len() as f64 - span - 4.0;
        while self.cursor < end_abs {
            let pos = self.cursor;
            self.cursor += 1.0;
            let rel = (pos - self.start_abs) as usize;
            let p = self.buf[rel].norm_sqr();
            // Gated noise estimator: never learn the floor from burst
            // power (a strong burst otherwise inflates the floor for
            // ~0.1 s and shadows rapid back-to-back transmissions —
            // measured: 17 → 20+ frames on the off-air capture).
            if p < self.noise * ENERGY_FACTOR {
                self.noise += NOISE_ALPHA * (p - self.noise);
                continue;
            }
            // Tiny up-creep so the floor can re-converge if it ever
            // starts far too low.
            self.noise *= 1.0 + NOISE_ALPHA * 0.1;
            if let Some((metric, _)) = self.uw_correlate(pos) {
                if metric > CORR_THRESHOLD {
                    // Coherent refinement: joint timing/CFO fit over the
                    // whole preamble (the differential metric's peak is
                    // broad and its CFO estimate noisy — both degrade
                    // every later symbol decision). The fit residual
                    // arbitrates true UWs; with collection-time buffer
                    // retention, an accepted false candidate costs only
                    // wasted work, never a lost burst.
                    if let Some((p, th, cost)) = self.preamble_fit(pos) {
                        if cost < FIT_COST_MAX {
                            // CFO reject (VDL2-7): `th` is the per-symbol
                            // carrier rotation (rad/symbol); convert to a ppm
                            // offset against the ~137 MHz band and skip bursts
                            // beyond the limit, continuing the hunt.
                            if let Some(max) = self.max_ppm {
                                let cfo_hz = th as f64 * SYMBOL_RATE / std::f64::consts::TAU;
                                let ppm = cfo_hz.abs() / VDL2_BAND_HZ * 1e6;
                                if ppm > max {
                                    continue;
                                }
                            }
                            STAT_FIT_PASS.fetch_add(1, AOrd::Relaxed);
                            return Some((p, th));
                        }
                    }
                }
            }
        }
        None
    }

    /// Advance a collection; returns Some(result) when the burst ends.
    /// `Ok(bits)` = complete, `Err(CollectFail)` = abandoned (header FEC
    /// failure, the PERF-21 energy-dropout gate, or the `JUNK_RESIDUAL` gate).
    fn collect(&self, c: &mut Collecting) -> Option<Result<(), CollectFail>> {
        loop {
            if c.needed.is_none() && c.bits.len() >= HEADER_BITS {
                let hdr: [u8; HEADER_BITS] = c.bits[..HEADER_BITS].try_into().unwrap();
                // Real VDL2 bursts top out near a couple of thousand
                // bits; a huge length is a false lock whose bogus header
                // passed FEC — collecting seconds of "burst" for it
                // starves hunting and pollutes the failure statistics.
                match header::decode(&hdr)
                    .filter(|&tl| tl <= 16_000)
                    .and_then(|tl| interleave::layout(tl as usize))
                {
                    Some(lay) => {
                        let n = HEADER_BITS + lay.total_tx_bits;
                        c.needed = Some(n);
                        // Whole symbols: up to 2 bits past `n`.
                        c.bits.reserve((n + 2).saturating_sub(c.bits.len()));
                        let syms_extra = (n / 3 + 1).saturating_sub(c.conf.len());
                        c.conf.reserve(syms_extra);
                        c.idxs.reserve(syms_extra);
                        c.sres.reserve(syms_extra);
                    }
                    None => return Some(Err(CollectFail::Header)),
                }
            }
            if let Some(n) = c.needed {
                if c.bits.len() >= n {
                    return Some(Ok(()));
                }
            }
            let Some(s) = self.sample(c.next_pos) else {
                return None; // wait for more samples
            };
            // Energy-dropout gate (PERF-21), post-header only: a false lock
            // whose tail decays into silence (or a pure noise lock that
            // happened to pass the header FEC with a large bogus declared
            // length) shows received power near the hunt's own noise-floor
            // estimate within a block or two; a real transmission holds
            // signal power for its whole length. This costs one
            // multiply-accumulate per symbol and nothing extra on the
            // common, fast-resolving path.
            if c.needed.is_some() {
                c.dropout_energy += s.norm_sqr();
                c.dropout_syms += 1;
                if c.dropout_syms as usize == DROPOUT_BLOCK_SYMS {
                    let mean = c.dropout_energy / DROPOUT_BLOCK_SYMS as f32;
                    c.dropout_low_run =
                        if mean < DROPOUT_RATIO * c.lock_noise { c.dropout_low_run + 1 } else { 0 };
                    c.dropout_energy = 0.0;
                    c.dropout_syms = 0;
                    if c.dropout_low_run >= DROPOUT_BLOCKS {
                        return Some(Err(CollectFail::Dropout));
                    }
                }
            }
            // `prev` is the DF-DD reference, not the bare previous symbol.
            let d = s * c.prev.conj();
            c.next_pos += self.sps;
            let ph = d.arg() - c.theta;
            let idx_f = (ph / (PI / 4.0)).round();
            let idx = (idx_f as i32).rem_euclid(8) as usize;
            let residual = ph - idx_f * (PI / 4.0);
            // Rotate the reference by this symbol's decided step (and the
            // carrier rotation) so it lines up with `s`, then fold `s` in.
            let step = Complex::from_polar(1.0, idx_f * (PI / 4.0) + c.theta);
            c.prev = s + c.beta * c.prev * step;
            c.theta += PHASE_GAIN * residual;
            c.conf.push(residual.abs());
            c.idxs.push(idx as u8);
            c.sres.push(residual);
            let (x, y, z) = GRAY_INV[idx];
            for b in [x, y, z] {
                c.bits.push(b ^ c.scr.next_bit());
            }
            // A burst this symbol completes goes to RS: stopping saves nothing.
            let n = c.conf.len();
            if n.is_multiple_of(JUNK_SYMS)
                && c.needed.is_some_and(|need| c.bits.len() < need)
                && c.conf.iter().sum::<f32>() > JUNK_RESIDUAL * n as f32
            {
                return Some(Err(CollectFail::Junk));
            }
        }
    }

    /// Snap the hunt cursor to an integer sample position so preamble fits do
    /// not depend on the fractional end position of earlier bursts.
    #[inline]
    fn set_cursor(&mut self, pos: f64) {
        self.cursor = pos.ceil();
    }

    /// A collection from the UW at `uw_pos` with preamble-fit carrier
    /// rotation `theta`, using `PASSES[pass]`. `lock_noise` is the noise
    /// floor when the burst was locked: a retry keeps Pass 0's.
    fn start_collect(
        &mut self,
        uw_pos: f64,
        theta: f32,
        pass: usize,
        pass0_fail: Pass0Fail,
        lock_noise: f32,
    ) -> Option<Box<Collecting>> {
        let (shift, beta) = PASSES[pass];
        let last_uw = uw_pos + (15.0 + shift) * self.sps;
        let prev = self.sample(last_uw)?;
        Some(Box::new(Collecting {
            uw_start: uw_pos,
            next_pos: last_uw + self.sps,
            theta,
            cfo: theta, // preamble-fit CFO, kept undrifted
            prev,
            beta,
            pass,
            pass0_fail,
            rs_dump: None,
            bits: std::mem::take(&mut self.spare.0),
            conf: std::mem::take(&mut self.spare.1),
            idxs: std::mem::take(&mut self.spare.2),
            sres: std::mem::take(&mut self.spare.3),
            scr: Scrambler::new(),
            needed: None,
            dropout_energy: 0.0,
            dropout_syms: 0,
            dropout_low_run: 0,
            lock_noise,
        }))
    }

    /// Advance a failed burst to the next pass in `PASSES` (plain-DD fallback,
    /// then timing-shifted DF-DD passes when `self.retime` is enabled).
    /// Once every pass has failed, or the next pass's start lies outside the
    /// buffer, the burst is given up through [`Self::finalize_failure`].
    fn next_pass(&mut self, mut c: Collecting, cur_fail: Pass0Fail) {
        let max_pass = if self.retime { PASSES.len() - 1 } else { 1 };
        let pass0_fail = if c.pass == 0 { cur_fail } else { c.pass0_fail };
        let next = c.pass + 1;
        let (uw, cfo, lock_noise) = (c.uw_start, c.cfo, c.lock_noise);
        if c.pass >= max_pass || self.sample(uw + (15.0 + PASSES[next].0) * self.sps).is_none() {
            self.finalize_failure(c, cur_fail);
            return;
        }
        // Recycling clears Pass 0's buffers: keep them for the dump.
        let rs_dump = if c.pass == 0 {
            match (cur_fail, c.needed, &self.dump_dir) {
                (Pass0Fail::Rs, Some(needed), Some(_)) => {
                    Some(Box::new(RsDump { needed, bits: c.bits.clone(), conf: c.conf.clone() }))
                }
                _ => None,
            }
        } else {
            c.rs_dump.take()
        };
        self.recycle(c);
        if self.debug {
            eprintln!("RETRY pass={next} uw={uw}");
        }
        // The sample was checked above, so this cannot come back empty.
        if let Some(mut col) = self.start_collect(uw, cfo, next, pass0_fail, lock_noise) {
            col.rs_dump = rs_dump;
            self.state = State::Collect(col);
        } else {
            self.state = State::Hunt;
        }
    }

    /// Record final failure statistics and rewind/cursor state using Pass 0's
    /// outcome (so a shifted pass's header/dropout/junk failure cannot mask a
    /// Pass 0 RS/FCS rewind, nor arm `last_rs_fail` on a Pass 0 false lock).
    fn finalize_failure(&mut self, c: Collecting, cur_fail: Pass0Fail) {
        let fail = if c.pass == 0 { cur_fail } else { c.pass0_fail };
        match fail {
            Pass0Fail::Header => {
                // Bad header: resume hunting just past this UW.
                STAT_HDR_FAIL.fetch_add(1, AOrd::Relaxed);
            }
            Pass0Fail::Dropout => {
                if self.debug {
                    eprintln!("DROPOUT uw={}", c.uw_start);
                }
                STAT_COLLECT_DROPOUT.fetch_add(1, AOrd::Relaxed);
                // Same rewind as an RS/FCS failure: the header passed FEC on
                // this lock, so it is deterministic and would immediately
                // re-dropout if re-hunted from the same position.
                self.last_rs_fail = c.uw_start;
                self.set_cursor(c.uw_start + 1.0);
            }
            Pass0Fail::Junk => {
                if self.debug {
                    eprintln!("JUNK uw={}", c.uw_start);
                }
                STAT_COLLECT_JUNK.fetch_add(1, AOrd::Relaxed);
                // Rewind as for a dropout: a real burst may start inside.
                self.last_rs_fail = c.uw_start;
                self.set_cursor(c.uw_start + 1.0);
            }
            Pass0Fail::Fcs => {
                if self.debug {
                    eprintln!("FCSFAIL uw={}", c.uw_start);
                }
                // RS passed but no frame has a valid FCS. RS alone can
                // miscorrect a false lock (e.g. on a burst's decaying tail);
                // skipping its header-declared length would swallow the real
                // bursts inside it, so rewind like an RS failure.
                STAT_FCS_FAIL.fetch_add(1, AOrd::Relaxed);
                self.last_rs_fail = c.uw_start;
                self.set_cursor(c.uw_start + 1.0);
            }
            Pass0Fail::Truncated => {
                // No outcome to count. Skip this UW if it is found again; the
                // hunt goes on from where it stood.
                self.last_rs_fail = c.uw_start;
            }
            Pass0Fail::Rs | Pass0Fail::None => {
                if self.debug {
                    eprintln!("RSFAIL uw={}", c.uw_start);
                }
                if let Some(dir) = &self.dump_dir {
                    // The pass that failed RS: Pass 0, kept aside if
                    // later passes ran.
                    let failed = match c.rs_dump.as_deref() {
                        Some(d) => Some((d.needed, &d.bits, &d.conf)),
                        None if c.pass == 0 => c.needed.map(|n| (n, &c.bits, &c.conf)),
                        None => None,
                    };
                    if let Some((n, bits, conf)) = failed {
                        dump_rs_fail(dir, c.uw_start, n, bits, conf);
                    }
                }
                STAT_RS_FAIL.fetch_add(1, AOrd::Relaxed);
                self.last_rs_fail = c.uw_start;
                // A false UW lock (e.g. on a burst edge) can pass the header
                // FEC with a bogus length and swallow the real burst; resume
                // right after the false UW start so the true preamble (which
                // may begin within those 16 symbols) is retried.
                self.set_cursor(c.uw_start + 1.0);
            }
        }
        self.recycle(c);
        self.state = State::Hunt;
    }

    /// Keep a finished collection's buffers (emptied) for the next one.
    fn recycle(&mut self, c: Collecting) {
        let Collecting { mut bits, mut conf, mut idxs, mut sres, .. } = c;
        bits.clear();
        conf.clear();
        idxs.clear();
        sres.clear();
        self.spare = (bits, conf, idxs, sres);
    }

    /// End of input: a pass still waiting for samples (its header declared
    /// more than the input holds) counts as failed, and the burst's remaining
    /// passes run over the samples held: a later pass may read a header that
    /// fits. Once a burst is decoded or given up, the samples behind it are
    /// hunted, so a complete burst there is not lost. Call once, after the
    /// last `process`; a live stream never ends this way.
    pub fn finish(&mut self, rs: &ReedSolomon) -> Vec<Burst> {
        let mut out = Vec::new();
        loop {
            out.extend(self.run(rs));
            let State::Collect(c) = std::mem::replace(&mut self.state, State::Hunt) else {
                break;
            };
            // Each round ends a pass, and a burst has at most `PASSES.len()`,
            // so the loop ends.
            self.next_pass(*c, Pass0Fail::Truncated);
        }
        out
    }

    pub fn process(&mut self, input: &[Complex<f32>], rs: &ReedSolomon) -> Vec<Burst> {
        self.buf.extend_from_slice(input);
        for x in input {
            self.level += NOISE_ALPHA * (x.norm_sqr() - self.level);
        }
        self.floor.push(input);
        if let Some(seed) = self.floor.seed.take() {
            self.noise = self.noise.max(seed);
            self.startup = Startup::Watching { seed, from: self.active() };
        }
        let settled = match self.startup {
            Startup::Watching { seed, from } => self.watch_startup(seed, from),
            Startup::Seeding | Startup::Settled => false,
        };
        if let Some(f) = self.floor.value {
            self.noise = self.noise.min(f * FLOOR_CEILING_RATIO);
        }
        let out = self.run(rs);

        // Drop consumed samples (keep a tail behind the active position).
        // While collecting, retain everything back to the UW that started
        // the collection: if the header was a false decode with a bogus
        // length, the RS failure rewinds the hunt to uw_start + 1, and
        // any real burst inside the consumed span must still be in the
        // buffer. Worst case (max TL ≈ 6240 symbols) this holds ~150 KB
        // of samples at the 50 kHz channel rate.
        let active = match self.startup {
            Startup::Watching { from, .. } => self.active().min(from),
            Startup::Seeding | Startup::Settled => self.active(),
        };
        let keep_from = (active - self.start_abs - 4.0 * self.sps).max(0.0) as usize;
        if keep_from > 0 && keep_from <= self.buf.len() {
            self.buf.drain(..keep_from);
            self.start_abs += keep_from as f64;
        }
        if settled {
            // Release the startup retention's capacity once.
            self.buf.shrink_to_fit();
        }
        out
    }

    /// Hunt and collect over the samples held until more are needed.
    fn run(&mut self, rs: &ReedSolomon) -> Vec<Burst> {
        let mut out = Vec::new();

        loop {
            match std::mem::replace(&mut self.state, State::Hunt) {
                State::Hunt => match self.hunt() {
                    Some((uw_pos, _)) if (uw_pos - self.last_rs_fail).abs() < 1.5 => {
                        // Deterministic re-detection of a burst that
                        // already failed RS: skip past its UW entirely.
                        self.set_cursor(uw_pos + 17.0 * self.sps);
                    }
                    Some((uw_pos, theta)) => {
                        if let Some(col) = self.start_collect(uw_pos, theta, 0, Pass0Fail::None, self.noise) {
                            self.state = State::Collect(col);
                        } else {
                            // The UW fit just read these samples, so this
                            // should not happen; step past the UW rather
                            // than re-finding it forever.
                            self.set_cursor(uw_pos + 1.0);
                        }
                    }
                    None => break, // need more samples
                },
                State::Collect(mut c) => match self.collect(&mut c) {
                    None => {
                        self.state = State::Collect(c);
                        break; // need more samples
                    }
                    Some(Err(CollectFail::Header)) => {
                        self.next_pass(*c, Pass0Fail::Header);
                    }
                    Some(Err(CollectFail::Dropout)) => {
                        // A first-pass dropout means the energy left: no
                        // other demodulation of it will do better. On a later
                        // pass it is that pass's failure only.
                        if c.pass == 0 {
                            self.finalize_failure(*c, Pass0Fail::Dropout);
                        } else {
                            self.next_pass(*c, Pass0Fail::Dropout);
                        }
                    }
                    Some(Err(CollectFail::Junk)) => {
                        // A weak burst can look like this on one pass and
                        // decode on a later one.
                        self.next_pass(*c, Pass0Fail::Junk);
                    }
                    Some(Ok(())) => {
                        let n = c.needed.unwrap();
                        let hdr: [u8; HEADER_BITS] = c.bits[..HEADER_BITS].try_into().unwrap();
                        let (tl, hdr_bits_fixed) = header::decode_with_fixed(&hdr).unwrap();
                        let tl_bits = tl as usize;
                        let decoded = interleave::deinterleave_soft(
                            &c.bits[HEADER_BITS..n],
                            &c.conf,
                            HEADER_BITS,
                            tl_bits,
                            rs,
                        )
                        .map(|(avlc_bits, fixed, soft)| {
                            let frames = avlc::scan(&avlc_bits);
                            (avlc_bits, fixed, soft, frames)
                        });
                        let (hit, fcs_fail) = match decoded {
                            Some((avlc_bits, fixed, soft, frames)) if !frames.is_empty() => {
                                (Some((avlc_bits, fixed, soft, false, frames)), false)
                            }
                            other => {
                                let chase = if self.paired_chase {
                                    paired_chase_recover(&c.idxs, &c.sres, n, tl_bits, rs)
                                        .map(|(b, fx, fr)| (b, fx, true, true, fr))
                                } else {
                                    None
                                };
                                (chase, other.is_some())
                            }
                        };
                        match hit {
                            Some((avlc_bits, fixed, soft, chased, frames)) => {
                                if self.debug {
                                    eprintln!(
                                        "RSOK   tl_bits={tl_bits} syms={} soft={soft} chased={chased} pass={}",
                                        n / 3,
                                        c.pass
                                    );
                                }
                                STAT_BURST_OK.fetch_add(1, AOrd::Relaxed);
                                if c.pass >= 2 {
                                    STAT_RETIME_OK.fetch_add(1, AOrd::Relaxed);
                                }
                                if chased {
                                    STAT_CHASE_OK.fetch_add(1, AOrd::Relaxed);
                                } else if soft {
                                    STAT_SOFT_OK.fetch_add(1, AOrd::Relaxed);
                                }
                                let freq_skew_hz =
                                    (c.cfo as f64 * SYMBOL_RATE / std::f64::consts::TAU) as f32;
                                out.push(Burst {
                                    bits: avlc_bits,
                                    frames,
                                    rs_corrected: fixed,
                                    freq_skew_hz,
                                    snr_db: evm_snr_db(&c.conf),
                                    tl_bits,
                                    hdr_bits_fixed,
                                    noise_dbfs: 10.0 * self.noise.max(1e-12).log10(),
                                });
                                // A burst got through: nothing at the start
                                // to re-hunt, and re-hunting would repeat it.
                                if matches!(self.startup, Startup::Watching { .. }) {
                                    self.startup = Startup::Settled;
                                }
                                // An erasure- or Chase-assisted pass may be a
                                // miscorrection (the AVLC FCS arbitrates);
                                // never let it swallow a later burst —
                                // rewind like an RS failure instead of
                                // skipping ahead.
                                if soft {
                                    self.last_rs_fail = c.uw_start;
                                    self.set_cursor(c.uw_start + 1.0);
                                } else {
                                    self.set_cursor(c.next_pos); // skip past the burst
                                }
                                self.recycle(*c);
                                self.state = State::Hunt;
                            }
                            None => {
                                let fail = if fcs_fail { Pass0Fail::Fcs } else { Pass0Fail::Rs };
                                self.next_pass(*c, fail);
                            }
                        }
                    }
                },
            }
        }
        out
    }

    /// Earliest absolute sample the demod still needs: the hunt cursor, or
    /// the UW of the burst being collected.
    fn active(&self) -> f64 {
        match &self.state {
            State::Collect(c) => c.uw_start.min(c.next_pos),
            State::Hunt => self.cursor,
        }
    }

    /// While the post-seed samples are retained: if the reference floor has
    /// fallen far below the seed, the stream opened on a transmission whose
    /// preamble the seeded gate may have hidden. Hunt again from where the
    /// seed took effect, against the reference floor. Returns true when
    /// retention ended.
    fn watch_startup(&mut self, seed: f32, from: f64) -> bool {
        if let Some(f) = self.floor.value.filter(|&f| seed > f * STARTUP_SIGNAL_RATIO) {
            // A collection in progress is redone from its UW: either it
            // began on the open gate before the seed, or it is re-found.
            let from = from.min(self.active());
            if let State::Collect(c) = std::mem::replace(&mut self.state, State::Hunt) {
                self.recycle(*c);
            }
            self.noise = f;
            self.cursor = from;
            self.last_rs_fail = f64::NEG_INFINITY;
            self.startup = Startup::Settled;
            return true;
        }
        if self.buf.len() as f64 > self.startup_retain {
            self.startup = Startup::Settled;
            return true;
        }
        false
    }

    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }
}

/// Write the `VDL2_DUMP_BITS` files of a burst that failed RS: its data bits
/// (after the header) and per-symbol decision confidences.
fn dump_rs_fail(dir: &str, uw_start: f64, n: usize, bits: &[u8], conf: &[f32]) {
    use std::sync::atomic::AtomicU32;
    static N: AtomicU32 = AtomicU32::new(0);
    // The header's transmission length (`n` also counts the RS check bits).
    let tl_bits = bits[..HEADER_BITS].try_into().ok().and_then(header::decode).unwrap_or(0);
    let k = N.fetch_add(1, AOrd::Relaxed);
    let _ = std::fs::write(
        format!("{dir}/rx_tl{tl_bits}_{k}_at{}.bits", uw_start as u64),
        &bits[HEADER_BITS..n.min(bits.len())],
    );
    let conf_txt: String = conf.iter().map(|v| format!("{v:.3}\n")).collect();
    let _ = std::fs::write(format!("{dir}/rx_tl{tl_bits}_{k}_at{}.conf", uw_start as u64), conf_txt);
}

/// EVM-derived SNR (dB) from the per-symbol phase-decision residuals (radians)
/// accumulated during a burst: `snr ≈ 1 / EVM²`, with `EVM² = mean(residual²)`
/// (small-angle PSK). A pure quality metric — higher means cleaner symbols.
fn evm_snr_db(residuals: &[f32]) -> f32 {
    if residuals.is_empty() {
        return 0.0;
    }
    let evm2 = residuals.iter().map(|r| r * r).sum::<f32>() / residuals.len() as f32;
    -10.0 * evm2.max(1e-9).log10()
}

/// Paired-symbol differential Chase recovery for RS/FCS-failed bursts.
///
/// Under DF-DD, a single symbol crossing a ±π/8 decision boundary corrupts
/// two consecutive differential decisions in opposite directions: symbol `k`
/// steps by `dir = sign(residual[k])` with large `|residual[k]|`, and symbol
/// `k+1` steps by `-dir` with a small residual. Flipping `(k, k+1)` together
/// heals up to two corrupted RS octets in one trial. Only hard RS + AVLC FCS
/// are accepted (no soft erasures).
fn paired_chase_recover(
    idxs: &[u8],
    sres: &[f32],
    n: usize,
    tl_bits: usize,
    rs: &ReedSolomon,
) -> Option<(Vec<u8>, usize, Vec<avlc::AvlcFrame>)> {
    let nsym = n.div_ceil(3).min(idxs.len()).min(sres.len());
    if nsym <= 8 {
        return None;
    }
    // The `CHASE_CANDIDATES` least certain data symbols above the residual
    // floor, worst first. Symbol 8 carries bits 24-26: the header's last bit
    // and the first two payload bits.
    let mut cands: Vec<(usize, f32)> = sres[..nsym]
        .iter()
        .enumerate()
        .skip(8)
        .map(|(k, r)| (k, r.abs()))
        .filter(|&(_, ar)| ar >= CHASE_MIN_RESIDUAL)
        .collect();
    cands.sort_by(|a, b| b.1.total_cmp(&a.1));
    cands.truncate(CHASE_CANDIDATES);
    if cands.is_empty() {
        return None;
    }

    let mut alt = idxs[..nsym].to_vec();
    let mut bits = Vec::with_capacity(nsym * 3);
    let mut try_alt = |alt: &[u8]| -> Option<(Vec<u8>, usize, Vec<avlc::AvlcFrame>)> {
        bits.clear();
        let mut scr = Scrambler::new();
        for &ix in alt {
            let (x, y, z) = GRAY_INV[ix as usize];
            for b in [x, y, z] {
                bits.push(b ^ scr.next_bit());
            }
        }
        let (avlc_bits, fixed) = interleave::deinterleave(&bits[HEADER_BITS..n], tl_bits, rs)?;
        let frames = avlc::scan(&avlc_bits);
        if frames.is_empty() {
            None
        } else {
            Some((avlc_bits, fixed, frames))
        }
    };

    let flip_pair = |buf: &mut [u8], k: usize, dir: i32| {
        buf[k] = (i32::from(buf[k]) + dir).rem_euclid(8) as u8;
        if k + 1 < buf.len() {
            buf[k + 1] = (i32::from(buf[k + 1]) - dir).rem_euclid(8) as u8;
        }
    };

    // Single-pair flips (up to 4 trials).
    for &(k, _) in &cands {
        let dir = if sres[k] >= 0.0 { 1 } else { -1 };
        flip_pair(&mut alt, k, dir);
        let hit = try_alt(&alt);
        flip_pair(&mut alt, k, -dir);
        if hit.is_some() {
            return hit;
        }
    }

    // Double-pair flips (up to 6 trials).
    for (i, &(ki, _)) in cands.iter().enumerate() {
        let di = if sres[ki] >= 0.0 { 1 } else { -1 };
        flip_pair(&mut alt, ki, di);
        for &(kj, _) in &cands[i + 1..] {
            let dj = if sres[kj] >= 0.0 { 1 } else { -1 };
            flip_pair(&mut alt, kj, dj);
            let hit = try_alt(&alt);
            flip_pair(&mut alt, kj, -dj);
            if hit.is_some() {
                return hit;
            }
        }
        flip_pair(&mut alt, ki, -di);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::avlc::{encode_address, AddressType};
    use crate::modulate::burst_iq_shaped;

    const RATE: f64 = 50_000.0;

    fn frames(tag: u8) -> Vec<Vec<u8>> {
        let mut f = Vec::new();
        f.extend(encode_address(AddressType::GroundIcao, 0x10A234, false, false));
        f.extend(encode_address(AddressType::Aircraft, 0x800F5C, true, true));
        f.push(0x01);
        f.extend((0..120usize).map(|i| (i * 37 + tag as usize) as u8));
        vec![f]
    }

    fn rng(mut seed: u64) -> impl FnMut() -> f32 {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed as f32 / u64::MAX as f32) * 2.0 - 1.0
        }
    }

    /// Low-level noise over `iq`, so the noise floor is not zero.
    fn add_noise(iq: &mut [Complex<f32>], seed: u64) {
        let mut r = rng(seed);
        for s in iq {
            *s += Complex::new(r() * 0.005, r() * 0.005);
        }
    }

    /// A burst whose middle 30% is replaced by random phases at full power:
    /// its header decodes and no pass gets through RS.
    fn wrecked_burst(tag: u8) -> Vec<Complex<f32>> {
        let mut b = burst_iq_shaped(&frames(tag), RATE, 0.0, 0.5);
        let (lo, hi) = (b.len() * 4 / 10, b.len() * 7 / 10);
        let mut r = rng(0x5eed);
        for s in &mut b[lo..hi] {
            *s = Complex::from_polar(0.5, r() * PI);
        }
        b
    }

    /// A demod holding `iq` with the noise floor `process` would seed from
    /// it, for driving the hunt and collection by hand.
    fn holding(iq: &[Complex<f32>]) -> Vdl2Demod {
        let mut d = Vdl2Demod::new(RATE);
        d.floor.push(iq);
        if let Some(seed) = d.floor.seed.take() {
            d.noise = d.noise.max(seed);
        }
        d.buf = iq.to_vec();
        d
    }

    #[test]
    fn rs_fail_dump_holds_the_pass_that_failed_rs() {
        let mut iq = vec![Complex::new(0.0f32, 0.0); 5_000];
        iq.extend(wrecked_burst(11));
        iq.extend(vec![Complex::new(0.0f32, 0.0); 5_000]);
        add_noise(&mut iq, 1);
        let rs = interleave::vdl2_rs();

        // Pass 0 by hand: what the dump must hold.
        let mut d = holding(&iq);
        let (uw, theta) = d.hunt().expect("UW");
        let mut c = d.start_collect(uw, theta, 0, Pass0Fail::None, d.noise).unwrap();
        assert!(matches!(d.collect(&mut c), Some(Ok(()))));
        let n = c.needed.unwrap();
        let hdr: [u8; HEADER_BITS] = c.bits[..HEADER_BITS].try_into().unwrap();
        let tl = header::decode(&hdr).unwrap() as usize;
        assert!(n > HEADER_BITS + tl, "n also counts the RS check bits");
        assert!(
            interleave::deinterleave_soft(&c.bits[HEADER_BITS..n], &c.conf, HEADER_BITS, tl, &rs).is_none(),
            "pass 0 must fail RS for this test"
        );
        let want = c.bits[HEADER_BITS..n].to_vec();

        let dir = std::env::temp_dir().join(format!("vdl2-rsdump-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut d = Vdl2Demod::new(RATE);
        d.dump_dir = Some(dir.to_str().unwrap().to_string());
        assert!(d.process(&iq, &rs).is_empty());
        let dumps: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "bits"))
            .collect();
        let got = dumps.iter().map(|p| std::fs::read(p).unwrap()).collect::<Vec<_>>();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(dumps.len(), 1, "one RS-failure dump: {dumps:?}");
        let name = dumps[0].file_name().unwrap().to_str().unwrap().to_string();
        assert!(name.starts_with(&format!("rx_tl{tl}_")), "{name}");
        assert!(got[0] == want, "the dump must hold pass 0's bits, not a later pass's");
    }

    #[test]
    fn a_retry_keeps_the_lock_time_noise_floor() {
        let mut iq = vec![Complex::new(0.0f32, 0.0); 5_000];
        iq.extend(wrecked_burst(11));
        iq.extend(vec![Complex::new(0.0f32, 0.0); 5_000]);
        add_noise(&mut iq, 3);
        let mut d = holding(&iq);
        let (uw, theta) = d.hunt().expect("UW");
        let c = d.start_collect(uw, theta, 0, Pass0Fail::None, d.noise).unwrap();
        let lock = c.lock_noise;
        // The floor rises while Pass 0 runs (e.g. the startup seed).
        d.noise = lock * 1000.0;
        d.next_pass(*c, Pass0Fail::Rs);
        match &d.state {
            State::Collect(r) => assert_eq!((r.pass, r.lock_noise), (1, lock)),
            State::Hunt => panic!("expected a retry"),
        }
    }

    #[test]
    fn finish_runs_the_remaining_passes_over_a_burst_the_input_ended_inside() {
        // A clean burst, but the pass under way read a header longer than
        // the input: a later pass reads the right one and decodes it.
        let a_frames = frames(31);
        let mut iq = vec![Complex::new(0.0f32, 0.0); 5_000];
        iq.extend(burst_iq_shaped(&a_frames, RATE, 0.0, 0.5));
        iq.extend(vec![Complex::new(0.0f32, 0.0); 200]);
        add_noise(&mut iq, 4);
        let rs = interleave::vdl2_rs();
        let mut d = holding(&iq);
        let (uw, theta) = d.hunt().expect("UW");
        let mut c = d.start_collect(uw, theta, 1, Pass0Fail::Header, d.noise).unwrap();
        c.needed = Some(HEADER_BITS + 3 * iq.len());
        d.state = State::Collect(c);
        // Past the UW, so a re-hunt cannot find the burst again: only its
        // remaining passes can decode it.
        d.cursor = uw + 17.0 * d.sps;

        assert!(d.process(&[], &rs).is_empty());
        let got = d.finish(&rs);
        assert!(got.iter().any(|b| b.bits == avlc::build(&a_frames)), "a later pass decodes it");
    }

    #[test]
    fn finish_hunts_past_a_retry_the_input_ended_inside() {
        // Burst A fails; B follows it closely; the input ends soon after B.
        let mut iq = vec![Complex::new(0.0f32, 0.0); 5_000];
        iq.extend(wrecked_burst(11));
        iq.extend(vec![Complex::new(0.0f32, 0.0); 40]);
        let b_frames = frames(23);
        iq.extend(burst_iq_shaped(&b_frames, RATE, 0.0, 0.5));
        iq.extend(vec![Complex::new(0.0f32, 0.0); 100]);
        add_noise(&mut iq, 2);
        let rs = interleave::vdl2_rs();

        // A retry of A that took a header length running past the input
        // (power stays up through B, so the dropout gate does not end it).
        let mut d = holding(&iq);
        let (uw, theta) = d.hunt().expect("UW of A");
        let mut c = d.start_collect(uw, theta, 2, Pass0Fail::Rs, d.noise).unwrap();
        c.needed = Some(HEADER_BITS + 3 * iq.len());
        d.state = State::Collect(c);

        assert!(d.process(&[], &rs).is_empty(), "the retry waits for samples");
        assert!(matches!(d.state, State::Collect(_)));
        let got = d.finish(&rs);
        let truth = avlc::build(&b_frames);
        assert!(got.iter().any(|b| b.bits == truth), "B decoded at end of input");
        assert!(matches!(d.state, State::Hunt));
        assert!(d.finish(&rs).is_empty(), "nothing left on a second finish");
    }

    /// The start of a real 1,000-octet burst (preamble and header intact),
    /// then `noise` symbols of full-power random phases: no 8PSK to demodulate,
    /// under a header that asks for thousands of symbols.
    fn false_lock(noise: usize) -> Vec<Complex<f32>> {
        let mut f = frames(7);
        f[0].extend((0..1_000usize).map(|i| (i * 29) as u8));
        let mut b = burst_iq_shaped(&f, RATE, 0.0, 0.5);
        let from = (45.0 * RATE / SYMBOL_RATE) as usize;
        b.truncate(from + (noise as f64 * RATE / SYMBOL_RATE) as usize);
        let mut r = rng(0x7a57);
        for s in &mut b[from..] {
            *s = Complex::from_polar(0.5, r() * PI);
        }
        b
    }

    #[test]
    fn a_false_lock_on_strong_noise_is_dropped_early() {
        let mut iq = vec![Complex::new(0.0f32, 0.0); 5_000];
        iq.extend(false_lock(400));
        add_noise(&mut iq, 6);
        let mut d = holding(&iq);
        let (uw, theta) = d.hunt().expect("UW");
        let mut c = d.start_collect(uw, theta, 0, Pass0Fail::None, d.noise).unwrap();
        assert!(matches!(d.collect(&mut c), Some(Err(CollectFail::Junk))));
        assert_eq!(c.conf.len() % JUNK_SYMS, 0);
        assert!(c.conf.len() <= 2 * JUNK_SYMS, "{} symbols", c.conf.len());
        assert!(c.needed.unwrap() > 10 * 3 * c.conf.len(), "the header asked for far more");
    }

    #[test]
    fn a_burst_inside_a_junk_locks_declared_length_decodes() {
        let b_frames = frames(23);
        let mut iq = vec![Complex::new(0.0f32, 0.0); 5_000];
        iq.extend(false_lock(400));
        iq.extend(vec![Complex::new(0.0f32, 0.0); 200]);
        iq.extend(burst_iq_shaped(&b_frames, RATE, 0.0, 0.5));
        iq.extend(vec![Complex::new(0.0f32, 0.0); 2_000]);
        add_noise(&mut iq, 8);
        let rs = interleave::vdl2_rs();
        let junk = STAT_COLLECT_JUNK.load(AOrd::Relaxed);
        let mut d = holding(&iq);
        // `process` alone: a lock still waiting for its declared length would
        // hold the burst back until `finish`.
        let got = d.process(&[], &rs);
        assert!(got.iter().any(|b| b.bits == avlc::build(&b_frames)), "the burst behind it decodes");
        assert!(STAT_COLLECT_JUNK.load(AOrd::Relaxed) > junk);
    }

    #[test]
    fn a_complete_burst_is_never_junk() {
        // The same lock, declared to end exactly on a `JUNK_SYMS` check.
        let mut iq = vec![Complex::new(0.0f32, 0.0); 5_000];
        iq.extend(false_lock(400));
        add_noise(&mut iq, 6);
        let mut d = holding(&iq);
        let (uw, theta) = d.hunt().expect("UW");
        let mut c = d.start_collect(uw, theta, 0, Pass0Fail::None, d.noise).unwrap();
        c.needed = Some(3 * JUNK_SYMS);
        assert!(matches!(d.collect(&mut c), Some(Ok(()))));
        assert_eq!(c.conf.len(), JUNK_SYMS);
    }
}
