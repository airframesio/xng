//! One SDR, several modes: a station file may list more than one
//! `[[session]]` with the same `sdr`. The radio is opened once, at a sample
//! rate and center that hold every session's channels, and each session
//! reads the same samples through its own [`IqSource`] handle. The decoders
//! downstream don't know the capture is shared.
//!
//! [`plan`] works out the shared capture (pure, so it is tested without a
//! radio); [`split`] fans one source out to the sessions.

use std::collections::VecDeque;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use num_complex::Complex;
use xng_sdr::{IqSource, SdrError, SharedBlock, TransformJob};
use xng_types::Mode;

use crate::commands::scan::{self, RateCaps};

/// Part of the capture that keeps channels clear of the anti-alias roll-off
/// at its edges (the same 80% the mode plans use).
const USABLE: f64 = 0.8;

/// RTL-SDRs advertise up to 3.2 MS/s but drop samples above 2.4 MS/s on
/// most hosts and hubs, so a shared capture never asks for more.
pub const RTL_MAX_RATE: f64 = 2_400_000.0;

/// One session of a shared radio, as the station file resolved it.
#[derive(Debug, Clone)]
pub struct Member {
    pub mode: Mode,
    /// Channels the file or the mode plan gave (Hz). Empty with `auto`.
    pub channels: Vec<u64>,
    /// The session listed no channels: pick from the mode's plan, near the
    /// other sessions' channels.
    pub auto: bool,
}

/// The capture every member shares.
#[derive(Debug, Clone, PartialEq)]
pub struct SharedPlan {
    pub sample_rate: f64,
    pub center_hz: u64,
    /// Each member's channels, in member order.
    pub channels: Vec<Vec<u64>>,
}

/// Highest rate the radio offers (capped for RTL-SDRs), or None when it
/// can't be asked.
pub fn max_rate(caps: &RateCaps, rtl: bool) -> Option<f64> {
    let top = match caps {
        RateCaps::Discrete(r) => r.iter().copied().max().map(f64::from),
        RateCaps::Ranges(r) => r.iter().map(|&(_, hi, _)| hi).reduce(f64::max),
        RateCaps::Unknown => None,
    }?;
    Some(if rtl { top.min(RTL_MAX_RATE) } else { top })
}

fn span(chans: &[u64]) -> u64 {
    match (chans.iter().min(), chans.iter().max()) {
        (Some(lo), Some(hi)) => hi - lo,
        _ => 0,
    }
}

/// How far the center may be moved off a channel that sits on DC
/// ([`crate::tuning::centroid_off_dc`]).
const DC_NUDGE: u64 = 25_000;

/// What the station file fixed for the whole radio.
#[derive(Debug, Clone, Copy, Default)]
pub struct Fixed {
    /// `sample-rate`: the capture runs at exactly this rate.
    pub rate: Option<f64>,
    /// `center`: the capture is tuned here.
    pub center: Option<u64>,
}

/// Width the channels take around the center: twice the farthest one.
fn width_around(all: &[u64], center: u64) -> f64 {
    2.0 * all
        .iter()
        .map(|&f| (f as i64 - center as i64).unsigned_abs())
        .max()
        .unwrap_or(0) as f64
}

/// Rate a set of channels needs: their spread inside the usable part of the
/// capture, with room for the widest channel at each edge.
fn rate_needed(width: f64, members: &[Member]) -> f64 {
    let edge = members
        .iter()
        .map(|m| scan::passband(m.mode))
        .fold(0.0, f64::max);
    let ch = members
        .iter()
        .map(|m| scan::channel_rate(m.mode))
        .fold(0.0, f64::max);
    (width / USABLE).max(width + 2.0 * edge).max(ch)
}

/// Whether the radio runs at `rate` (true when it can't be asked).
fn offers(caps: &RateCaps, rate: f64) -> bool {
    match caps {
        RateCaps::Discrete(r) => r.iter().any(|&x| (x as f64 - rate).abs() < 1.0),
        RateCaps::Ranges(ranges) => ranges.iter().any(|&(lo, hi, step)| {
            rate >= lo - 1.0
                && rate <= hi + 1.0
                && (step <= 0.0 || {
                    let k = ((rate - lo) / step).round();
                    (lo + k * step - rate).abs() < 1.0
                })
        }),
        RateCaps::Unknown => true,
    }
}

/// Smallest rate at or above `need` the radio offers, preferring one every
/// member's channel rate divides (no resampling), never above `cap`.
fn pick_rate(caps: &RateCaps, members: &[Member], need: f64, cap: f64) -> Option<f64> {
    let mut rates: Vec<f64> = match caps {
        RateCaps::Discrete(r) => r.iter().map(|&x| x as f64).collect(),
        RateCaps::Ranges(ranges) => {
            let mut out = Vec::new();
            for &(lo, hi, step) in ranges {
                if step > 0.0 {
                    // Only the rates the radio steps through.
                    let mut r = lo;
                    while r <= hi + 1e-6 && out.len() < 100_000 {
                        out.push(r);
                        r += step;
                    }
                } else {
                    // Continuous: steps of 24 kHz cover every DDC mode's
                    // channel rate multiple that matters here; the range
                    // ends and the rate needed itself are kept too.
                    let mut r = (lo / 24_000.0).ceil() * 24_000.0;
                    while r <= hi + 1e-6 && out.len() < 100_000 {
                        out.push(r);
                        r += 24_000.0;
                    }
                    out.push(lo);
                    out.push(hi);
                    if (lo..=hi).contains(&need) {
                        out.push(need);
                    }
                }
            }
            out
        }
        RateCaps::Unknown => {
            // Nothing to ask: the widest plan rate of the members, when it
            // is enough.
            let r = members
                .iter()
                .map(|m| scan::plan(m.mode).0)
                .fold(0.0, f64::max);
            return (r >= need && r <= cap).then_some(r);
        }
    };
    rates.retain(|&r| r >= need - 1e-6 && r <= cap + 1e-6);
    rates.sort_by(|a, b| a.partial_cmp(b).unwrap());
    rates.dedup();
    let clean = |r: f64| {
        members.iter().all(|m| {
            let ch = scan::channel_rate(m.mode);
            ch <= 1.0 || (r / ch).fract().abs() < 1e-9
        })
    };
    // A clean rate up to 25% above the smallest one is worth the extra
    // samples; beyond that the DDC resamples.
    let first = *rates.first()?;
    rates
        .iter()
        .copied()
        .find(|&r| clean(r) && r <= first * 1.25)
        .or(Some(first))
}

/// Work out the shared capture for `members` on a radio whose rates are
/// `caps` (capped at `cap`). `budget` limits channels picked from a plan;
/// `fixed` is the rate and center the station file set, if any.
pub fn plan(
    members: &[Member],
    caps: &RateCaps,
    cap: f64,
    budget: usize,
    fixed: Fixed,
) -> anyhow::Result<SharedPlan> {
    anyhow::ensure!(
        members.len() > 1,
        "a shared capture needs two or more sessions"
    );
    if let Some(m) = members
        .iter()
        .find(|m| matches!(m.mode, Mode::Adsb | Mode::Uat | Mode::DroneRf | Mode::AnalogVideo | Mode::DroneLink))
    {
        anyhow::bail!(
            "{} decodes the whole capture at one frequency, so it can't share a radio with other modes",
            m.mode
        );
    }
    if let Some(rate) = fixed.rate {
        anyhow::ensure!(
            offers(caps, rate),
            "sample-rate {:.3} MS/s is not one this radio offers",
            rate / 1e6
        );
    }
    let rate_cap = fixed.rate.unwrap_or(cap);
    let usable = rate_cap * USABLE;
    // Whether a set of channels stays inside the usable window wherever the
    // center ends up (the DC nudge included).
    let fits = |all: &[u64]| match fixed.center {
        Some(c) => width_around(all, c) <= usable,
        None => (span(all) + 2 * DC_NUDGE) as f64 <= usable,
    };
    let mut chosen: Vec<Vec<u64>> = members
        .iter()
        .map(|m| if m.auto { Vec::new() } else { m.channels.clone() })
        .collect();
    let anchor = |chosen: &[Vec<u64>]| -> Option<u64> {
        let all: Vec<u64> = chosen.iter().flatten().copied().collect();
        fixed.center.or_else(|| {
            (!all.is_empty())
                .then(|| (*all.iter().min().unwrap() + *all.iter().max().unwrap()) / 2)
        })
    };

    // Automatic members, narrowest plan first. Each first gets the one
    // channel nearest what is already chosen, so no member's extra channels
    // can crowd out another member; then each adds more up to `budget`.
    let mut order: Vec<usize> = (0..members.len()).filter(|&i| members[i].auto).collect();
    order.sort_by_key(|&i| span(&scan::plan(members[i].mode).1));
    let near = |mode: Mode, at: Option<u64>| -> Vec<u64> {
        let mut ch = scan::plan(mode).1;
        let at = at.unwrap_or_else(|| {
            // Nothing to be near: the middle of the mode's own best window.
            let own = scan::plan(mode).0.min(rate_cap);
            scan::auto_window(mode, own, budget)
                .map(|(_, c)| (c[0] + c[c.len() - 1]) / 2)
                .unwrap_or_else(|| ch.first().copied().unwrap_or(0))
        });
        ch.sort_by_key(|f| (*f as i64 - at as i64).unsigned_abs());
        ch
    };
    for &i in &order {
        let mode = members[i].mode;
        let others: Vec<u64> = chosen.iter().flatten().copied().collect();
        let first = near(mode, anchor(&chosen)).into_iter().find(|&f| {
            let mut all = others.clone();
            all.push(f);
            fits(&all)
        });
        let Some(f) = first else {
            anyhow::bail!(
                "no {mode} channels fit in one capture with the other modes on this radio ({:.1} MHz usable at {:.2} MS/s); list {mode} channels near them or give {mode} its own radio",
                usable / 1e6,
                rate_cap / 1e6
            );
        };
        chosen[i].push(f);
    }
    for &i in &order {
        let mode = members[i].mode;
        for f in near(mode, anchor(&chosen)) {
            if chosen[i].len() >= budget {
                break;
            }
            if chosen[i].contains(&f) {
                continue;
            }
            let mut all: Vec<u64> = chosen.iter().flatten().copied().collect();
            all.push(f);
            if fits(&all) {
                chosen[i].push(f);
            }
        }
        chosen[i].sort_unstable();
    }

    for (m, c) in members.iter().zip(&chosen) {
        anyhow::ensure!(
            !c.is_empty(),
            "{} has no channels; list them for this session",
            m.mode
        );
    }
    let all: Vec<u64> = chosen.iter().flatten().copied().collect();
    let center_hz = fixed
        .center
        .unwrap_or_else(|| crate::tuning::centroid_off_dc(&all, true));
    let lo = *all.iter().min().unwrap() as f64 / 1e6;
    let hi = *all.iter().max().unwrap() as f64 / 1e6;
    let names = members
        .iter()
        .map(|m| m.mode.to_string())
        .collect::<Vec<_>>()
        .join(" + ");
    let need = rate_needed(width_around(&all, center_hz), members);
    let sample_rate = if let Some(rate) = fixed.rate {
        anyhow::ensure!(
            need <= rate + 1e-6,
            "{names} need {lo:.3} to {hi:.3} MHz in one capture centered {:.3} MHz ({:.2} MS/s); sample-rate is {:.2} MS/s",
            center_hz as f64 / 1e6,
            need / 1e6,
            rate / 1e6
        );
        rate
    } else {
        // Never narrower than any member would capture on its own radio,
        // so each decoder sees the rate it is tuned and tested at.
        let own = members
            .iter()
            .map(|m| scan::plan(m.mode).0)
            .fold(0.0, f64::max)
            .min(cap);
        let need = need.max(own);
        pick_rate(caps, members, need, cap).ok_or_else(|| {
            anyhow::anyhow!(
                "{names} need {lo:.3} to {hi:.3} MHz in one capture ({:.2} MS/s); this radio offers up to {:.2} MS/s",
                need / 1e6,
                cap / 1e6
            )
        })?
    };
    Ok(SharedPlan {
        sample_rate,
        center_hz,
        channels: chosen,
    })
}

/// Overlap-save block geometry `(N, V)` for a shared capture whose
/// multi-channel ACARS, VDL2, Aero, STD-C and airband sessions read one
/// fast-convolution transform, or None when fewer
/// than two would (one gains nothing from sharing). `XNG_SHARED_FFT=0`
/// turns sharing off (each session transforms the capture itself, for A/B
/// runs; airband, which has no transform of its own, goes back to its
/// channelizer), as does `XNG_FASTCONV=0` (no fast convolution at all).
pub fn fastconv_blocks(members: &[Member], plan: &SharedPlan) -> Option<(usize, usize)> {
    if !xng_dsp::fastconv::enabled() || std::env::var("XNG_SHARED_FFT").as_deref() == Ok("0") {
        return None;
    }
    // Airband settles for its own channelizer at a rate no block serves it
    // together with the others, rather than cost them their shared transform.
    blocks_for(members, plan, |_| true).or_else(|| blocks_for(members, plan, |mode| mode != Mode::Airband))
}

/// [`fastconv_blocks`] for the sessions whose mode `takes_part`.
fn blocks_for(members: &[Member], plan: &SharedPlan, takes_part: impl Fn(Mode) -> bool) -> Option<(usize, usize)> {
    let mut uses = Vec::new();
    let mut offsets = Vec::new();
    for (m, chans) in members.iter().zip(&plan.channels) {
        // Only sessions that collapse into a multi-channel decoder read the
        // spectrum; the rest take the blocks' samples as plain IQ.
        if chans.len() < 2 || !takes_part(m.mode) {
            continue;
        }
        let u = match m.mode {
            Mode::AcarsPoa => xng_mode_acars::AcarsMultiChannelDecoder::FASTCONV_USE,
            Mode::Vdl2 => xng_mode_vdl2::Vdl2MultiChannelDecoder::fastconv_use(plan.sample_rate),
            Mode::AeroL => xng_mode_aero::multi::AeroMultiChannelDecoder::FASTCONV_USE,
            Mode::StdC => xng_mode_stdc::multi::StdcMultiChannelDecoder::FASTCONV_USE,
            Mode::Airband => xng_mode_airband::AirbandMultiChannelDecoder::FASTCONV_USE,
            _ => continue,
        };
        uses.push(u);
        // Blocks are picked to put channels on bins. 8.33 kHz airband channels
        // rarely can be, and must not cost the other sessions theirs.
        if m.mode == Mode::Airband {
            continue;
        }
        offsets.extend(chans.iter().map(|&f| f as f64 - plan.center_hz as f64));
    }
    if uses.len() < 2 {
        return None;
    }
    let p = xng_dsp::FastConvPlan::for_channels(plan.sample_rate, &uses, &offsets)?;
    Some((p.n, p.v))
}

// ---- Fan-out ---------------------------------------------------------------

/// Chunks each reader may fall behind before it starts losing them.
const QUEUE: usize = 32;
/// Most threads transforming one radio's shared blocks.
const TRANSFORM_THREADS: usize = 2;
/// Most shared-block samples a reader's queue may hold: long blocks queue
/// fewer deep, so a stalled reader can't pin hundreds of megabytes.
const QUEUE_SAMPLES: usize = QUEUE << 18;

/// How many chunks, or `n`-sample blocks, a reader's queue holds.
fn queue_depth(blocks: Option<(usize, usize)>) -> usize {
    blocks.map_or(QUEUE, |(n, _)| (QUEUE_SAMPLES / n).clamp(4, QUEUE))
}
/// Samples read from the radio per chunk.
const CHUNK: usize = 65_536;

/// What the fan-out hands each reader: plain chunks, or overlap-save blocks
/// when the sessions share a fast-convolution transform.
///
/// A plain chunk is one read from the radio: the reader thread reads
/// straight into it and takes it back for the next read once every session
/// is done with it, so a steady stream neither copies nor allocates.
#[derive(Clone)]
enum Chunk {
    Iq(Arc<Vec<Complex<f32>>>),
    Block(Arc<SharedBlock>),
}

impl Chunk {
    fn samples(&self) -> &[Complex<f32>] {
        match self {
            Chunk::Iq(c) => c,
            Chunk::Block(b) => b.new_samples(),
        }
    }
}

struct Handle {
    rx: Receiver<Chunk>,
    pending: Option<(Chunk, usize)>,
    rate: f64,
    center: u64,
    blocks: Option<(usize, usize)>,
    /// The reader wants the blocks' transforms ([`IqSource::use_spectrum`]).
    spectrum: bool,
    // The station creates its stop flag after opening the shared capture.
    stop: Arc<OnceLock<Arc<AtomicBool>>>,
    /// Set when the reader stopped on an error (otherwise end of stream).
    failure: Arc<Mutex<Option<String>>>,
}

impl Handle {
    fn ended(&self) -> SdrError {
        match self.failure.lock().unwrap().clone() {
            Some(e) => SdrError::Device(e),
            None => SdrError::EndOfStream,
        }
    }

    /// Make `pending` a chunk with samples left in it, waiting for the next
    /// one if the last is used up.
    fn fill(&mut self) -> Result<(), SdrError> {
        if self.pending.as_ref().is_some_and(|(c, off)| *off >= c.samples().len()) {
            self.pending = None;
        }
        if self.pending.is_none() {
            match self.rx.recv() {
                Ok(c) => self.pending = Some((c, 0)),
                Err(_) => return Err(self.ended()),
            }
        }
        Ok(())
    }
}

impl IqSource for Handle {
    fn sample_rate(&self) -> f64 {
        self.rate
    }
    fn center_freq_hz(&self) -> u64 {
        self.center
    }
    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        self.fill()?;
        let (chunk, off) = self.pending.as_mut().expect("pending chunk");
        let src = chunk.samples();
        let n = (src.len() - *off).min(buf.len());
        buf[..n].copy_from_slice(&src[*off..*off + n]);
        *off += n;
        if *off >= src.len() {
            self.pending = None;
        }
        Ok(n)
    }
    /// The rest of the current chunk, without a copy. It is kept (marked
    /// used) until the next call, which is what lets the caller borrow it.
    fn lends(&self) -> bool {
        true
    }
    fn read_borrowed(&mut self) -> Result<&[Complex<f32>], SdrError> {
        self.fill()?;
        let (chunk, off) = self.pending.as_mut().expect("pending chunk");
        let src = chunk.samples();
        let start = std::mem::replace(off, src.len());
        Ok(&src[start..])
    }
    fn block_plan(&self) -> Option<(usize, usize)> {
        self.blocks
    }
    fn use_spectrum(&mut self) {
        self.spectrum = true;
    }
    fn drain_on_stop(&mut self, stop: Arc<AtomicBool>) -> bool {
        self.blocks.is_some() && Arc::ptr_eq(self.stop.get_or_init(|| stop.clone()), &stop)
    }
    fn read_block(&mut self) -> Result<Arc<SharedBlock>, SdrError> {
        match self.rx.recv() {
            Ok(Chunk::Block(b)) => {
                // Here rather than in the session, whose time between reads
                // is what the load meter takes for work.
                if self.spectrum {
                    b.wait_transform();
                }
                Ok(b)
            }
            Ok(Chunk::Iq(_)) => Err(SdrError::Config("this shared capture hands out plain chunks".into())),
            Err(_) => Err(self.ended()),
        }
    }
}

/// Cuts the radio's stream into overlap-save blocks of `n` samples, each
/// repeating the last `v` of the one before.
struct Blocker {
    n: usize,
    v: usize,
    cur: Vec<Complex<f32>>,
    index: u64,
}

impl Blocker {
    fn new(n: usize, v: usize) -> Self {
        // The stream starts with `v` zeros of history, as a standalone
        // fast-convolution front end's does.
        let mut cur = Vec::with_capacity(n);
        cur.resize(v, Complex::new(0.0, 0.0));
        Self { n, v, cur, index: 0 }
    }

    fn push(&mut self, mut x: &[Complex<f32>], each: &mut impl FnMut(Arc<SharedBlock>)) {
        while !x.is_empty() {
            let take = (self.n - self.cur.len()).min(x.len());
            self.cur.extend_from_slice(&x[..take]);
            x = &x[take..];
            if self.cur.len() == self.n {
                self.emit(self.n - self.v, each);
            }
        }
    }

    fn emit(&mut self, real: usize, each: &mut impl FnMut(Arc<SharedBlock>)) {
        let mut next = Vec::with_capacity(self.n);
        next.extend_from_slice(&self.cur[self.n - self.v..]);
        let samples = std::mem::replace(&mut self.cur, next);
        each(Arc::new(SharedBlock::new(self.index, samples, self.v, real)));
        self.index += 1;
    }

    /// End of stream: zero-pad the block being filled, and one more, so
    /// every sample's output comes out of a channel filter (at most `v`
    /// taps of delay), as a standalone front end's flush does.
    fn finish(&mut self, each: &mut impl FnMut(Arc<SharedBlock>)) {
        let real = self.cur.len() - self.v;
        self.cur.resize(self.n, Complex::new(0.0, 0.0));
        self.emit(real, each);
        self.cur.resize(self.n, Complex::new(0.0, 0.0));
        self.emit(0, each);
    }
}

/// Threads computing shared blocks' transforms ahead of the sessions. Left to
/// the sessions, the largest single piece of the work lands on whichever gets
/// to a block first, on top of its own; two threads taking blocks in turn
/// leave no core with more than half of it.
struct Transforms {
    txs: Vec<SyncSender<TransformJob>>,
    next: usize,
}

impl Transforms {
    /// `threads` of them for `n`-sample blocks (0: no blocks to transform).
    fn start(n: usize, threads: usize) -> Self {
        let txs = (0..if n == 0 { 0 } else { threads })
            .filter_map(|_| {
                let (tx, rx) = sync_channel::<TransformJob>(queue_depth(Some((n, 0))));
                std::thread::Builder::new()
                    .name("xng-transform".into())
                    .spawn(move || {
                        let mut t = xng_dsp::BlockTransform::new(n);
                        while let Ok(job) = rx.recv() {
                            job.run(|x| t.transform(x));
                        }
                    })
                    .ok()
                    .map(|_| tx)
            })
            .collect();
        Self { txs, next: 0 }
    }

    /// Give `block` to the sessions with `send`, which says whether any took
    /// it, and then its transform to a thread. The job exists from before the
    /// block is sent, so that a session waits for it, and is dropped (which
    /// lets them go on) if no session took the block or the thread's queue is
    /// full.
    fn hand_out(&mut self, block: Arc<SharedBlock>, send: impl FnOnce(Arc<SharedBlock>) -> bool) {
        let Some(tx) = self.txs.get(self.next) else {
            send(block);
            return;
        };
        let job = TransformJob::new(block.clone());
        if !send(block) {
            return;
        }
        self.next = (self.next + 1) % self.txs.len();
        let _ = tx.try_send(job);
    }
}

/// Share `source` between `n` readers. A thread reads the radio and hands
/// every reader the same chunks. With `lossless` a slow reader holds the
/// others back (files); otherwise it misses chunks while it catches up, as
/// it would with its own radio overflowing, and the others carry on.
///
/// With `blocks = Some((N, V))` the chunks are overlap-save blocks (see
/// [`SharedBlock`]): readers with a fast-convolution front end share each
/// block's transform, and the rest read its new samples as plain IQ.
pub fn split(
    mut source: Box<dyn IqSource>,
    n: usize,
    lossless: bool,
    label: String,
    blocks: Option<(usize, usize)>,
) -> Vec<Box<dyn IqSource>> {
    let rate = source.sample_rate();
    let center = source.center_freq_hz();
    let stop = Arc::new(OnceLock::new());
    let failure = Arc::new(Mutex::new(None));
    let mut txs: Vec<Option<SyncSender<Chunk>>> = Vec::with_capacity(n);
    let mut out: Vec<Box<dyn IqSource>> = Vec::with_capacity(n);
    for _ in 0..n {
        let (tx, rx) = sync_channel(queue_depth(blocks));
        txs.push(Some(tx));
        out.push(Box::new(Handle {
            rx,
            pending: None,
            rate,
            center,
            blocks,
            spectrum: false,
            stop: stop.clone(),
            failure: failure.clone(),
        }));
    }
    std::thread::Builder::new()
        .name("xng-shared-sdr".into())
        .spawn(move || {
            let mut errors = 0u32;
            let mut dropped = vec![0u64; txs.len()];
            let mut blocker = blocks.map(|(n, v)| Blocker::new(n, v));
            let mut transforms = Transforms::start(
                blocks.map_or(0, |(n, _)| n),
                (xng_dsp::decode_threads() / 2).min(TRANSFORM_THREADS),
            );
            // Plain chunks handed out, oldest first. Every reader takes
            // chunks in order, so the oldest is the first to come free; once
            // no reader holds it any more it is read into again. Past `keep`
            // the oldest are let go (a reader that fell far behind still
            // frees them when done), so a stalled reader can't grow the pool.
            let keep = txs.len() * (QUEUE + 2) + 2;
            let mut sent: VecDeque<Arc<Vec<Complex<f32>>>> = VecDeque::with_capacity(keep + 1);
            let mut spare: Option<Vec<Complex<f32>>> = None;
            let stopping = || stop.get().is_some_and(|flag| flag.load(Ordering::Relaxed));
            // Whether any reader took the chunk.
            let mut send = |chunk: Chunk, txs: &mut Vec<Option<SyncSender<Chunk>>>| -> bool {
                let mut taken = false;
                for (k, slot) in txs.iter_mut().enumerate() {
                    let Some(tx) = slot else { continue };
                    // Once stopping, readers drain to EOF. Wait for queue space
                    // so a full live queue cannot discard the final blocks.
                    let gone = if lossless || stopping() {
                        let sent = tx.send(chunk.clone()).is_ok();
                        taken |= sent;
                        !sent
                    } else {
                        match tx.try_send(chunk.clone()) {
                            Ok(()) => {
                                taken = true;
                                false
                            }
                            Err(TrySendError::Full(_)) => {
                                dropped[k] += 1;
                                if dropped[k].is_power_of_two() {
                                    tracing::warn!(
                                        "{label}: session {} is falling behind the shared radio ({} chunk(s) missed); the host may be short of CPU",
                                        k + 1,
                                        dropped[k]
                                    );
                                }
                                false
                            }
                            Err(TrySendError::Disconnected(_)) => true,
                        }
                    };
                    if gone {
                        *slot = None;
                    }
                }
                taken
            };
            let mut ended = false;
            loop {
                if stopping() {
                    ended = true;
                    break;
                }
                let mut buf = spare.take().unwrap_or_else(|| {
                    match sent.front().is_some_and(|c| Arc::strong_count(c) == 1) {
                        // Only this thread hands out clones, so a count of 1
                        // can't rise again behind our back.
                        true => Arc::try_unwrap(sent.pop_front().expect("front")).unwrap_or_default(),
                        false => Vec::with_capacity(CHUNK),
                    }
                });
                buf.resize(CHUNK, Complex::new(0.0, 0.0));
                let got = match source.read(&mut buf) {
                    Ok(0) => {
                        spare = Some(buf);
                        continue;
                    }
                    Ok(got) => {
                        errors = 0;
                        got
                    }
                    Err(SdrError::EndOfStream) => {
                        ended = true;
                        break;
                    }
                    Err(e) => {
                        errors += 1;
                        if errors >= 10 {
                            *failure.lock().unwrap() =
                                Some(format!("{label}: giving up after {errors} consecutive read errors: {e}"));
                            // The samples already read still go out, then the error.
                            ended = true;
                            break;
                        }
                        tracing::warn!("{label}: read error ({errors}/10): {e}");
                        spare = Some(buf);
                        continue;
                    }
                };
                match &mut blocker {
                    // Blocks hold their own copy (each repeats the overlap).
                    Some(b) => {
                        b.push(&buf[..got], &mut |blk| {
                            transforms.hand_out(blk, |blk| send(Chunk::Block(blk), &mut txs))
                        });
                        spare = Some(buf);
                    }
                    None => {
                        buf.truncate(got);
                        let chunk = Arc::new(buf);
                        send(Chunk::Iq(chunk.clone()), &mut txs);
                        sent.push_back(chunk);
                        while sent.len() > keep {
                            sent.pop_front();
                        }
                    }
                }
                if txs.iter().all(Option::is_none) {
                    break;
                }
            }
            // Flush on EOF, sustained read failure or graceful stop.
            if let (true, Some(b)) = (ended, &mut blocker) {
                b.finish(&mut |blk| {
                    send(Chunk::Block(blk), &mut txs);
                });
            }
        })
        .expect("spawn shared SDR reader");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACARS_EU: [u64; 3] = [131_525_000, 131_725_000, 131_825_000];

    fn m(mode: Mode, channels: &[u64]) -> Member {
        Member {
            mode,
            channels: channels.to_vec(),
            auto: channels.is_empty(),
        }
    }

    #[test]
    fn acars_and_vdl2_share_an_airspy() {
        let caps = RateCaps::Discrete(vec![2_500_000, 10_000_000]);
        let p = plan(
            &[m(Mode::AcarsPoa, &ACARS_EU), m(Mode::Vdl2, &[])],
            &caps,
            10e6,
            16,
            Fixed::default(),
        )
        .unwrap();
        assert_eq!(p.sample_rate, 10e6);
        assert_eq!(p.channels[0], ACARS_EU);
        assert!(!p.channels[1].is_empty());
        let all: Vec<u64> = p.channels.iter().flatten().copied().collect();
        assert!(span(&all) as f64 <= 8e6);
        for f in all {
            assert!((f as f64 - p.center_hz as f64).abs() < p.sample_rate * 0.45);
        }
    }

    #[test]
    fn acars_and_vdl2_do_not_fit_an_rtl() {
        let caps = RateCaps::Ranges(vec![
            (225_001.0, 300_000.0, 0.0),
            (900_001.0, 3_200_000.0, 0.0),
        ]);
        let err = plan(
            &[m(Mode::AcarsPoa, &ACARS_EU), m(Mode::Vdl2, &[])],
            &caps,
            RTL_MAX_RATE,
            16,
            Fixed::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("no vdl2 channels fit") || err.contains("VDL2") || err.contains("fit"),
            "{err}"
        );
    }

    #[test]
    fn ais_and_vdes_share_an_rtl_at_a_low_rate() {
        let caps = RateCaps::Ranges(vec![
            (225_001.0, 300_000.0, 0.0),
            (900_001.0, 3_200_000.0, 0.0),
        ]);
        let p = plan(
            &[m(Mode::Ais, &[]), m(Mode::Vdes, &[])],
            &caps,
            RTL_MAX_RATE,
            16,
            Fixed::default(),
        )
        .unwrap();
        assert!(p.sample_rate <= RTL_MAX_RATE);
        assert!(p.sample_rate >= 900_000.0);
        assert!(!p.channels[0].is_empty() && !p.channels[1].is_empty());
    }

    #[test]
    fn whole_capture_modes_never_share() {
        let caps = RateCaps::Discrete(vec![10_000_000]);
        assert!(plan(&[m(Mode::Adsb, &[]), m(Mode::Uat, &[])], &caps, 10e6, 16, Fixed::default()).is_err());
    }

    #[test]
    fn too_wide_explicit_channels_are_explained() {
        let caps = RateCaps::Discrete(vec![2_500_000, 10_000_000]);
        let err = plan(
            &[
                m(Mode::AcarsPoa, &[129_125_000]),
                m(Mode::Vdl2, &[136_975_000]),
            ],
            &caps,
            6e6,
            16,
            Fixed::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("offers up to 6.00 MS/s"), "{err}");
    }

    #[test]
    fn every_auto_session_gets_a_channel_before_extras() {
        // VDL2's plan alone would fill the window up to 136.975 MHz and
        // leave ACARS nothing; one channel each first keeps both.
        let caps = RateCaps::Ranges(vec![(1_000_000.0, 6_250_000.0, 0.0)]);
        let p = plan(
            &[
                m(Mode::Airband, &[136_600_000]),
                m(Mode::Vdl2, &[]),
                m(Mode::AcarsPoa, &[]),
            ],
            &caps,
            6.25e6,
            16,
            Fixed::default(),
        )
        .unwrap();
        assert!(p.channels[1].contains(&136_650_000), "{p:?}");
        assert!(p.channels[2].contains(&131_850_000), "{p:?}");
        assert!(p.sample_rate <= 6.25e6);
    }

    #[test]
    fn an_explicit_sample_rate_is_used_as_is() {
        let caps = RateCaps::Discrete(vec![2_400_000, 3_200_000]);
        let both = [m(Mode::Ais, &[]), m(Mode::Vdes, &[])];
        let fixed = Fixed {
            rate: Some(3.2e6),
            center: None,
        };
        assert_eq!(plan(&both, &caps, 3.2e6, 16, fixed).unwrap().sample_rate, 3.2e6);
        let narrow = Fixed {
            rate: Some(2.4e6),
            center: None,
        };
        let err = plan(
            &[m(Mode::Ais, &[161_975_000]), m(Mode::Vdes, &[157_200_000])],
            &caps,
            3.2e6,
            16,
            narrow,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("sample-rate is 2.40 MS/s"), "{err}");
        // A rate the radio doesn't offer is refused before anything opens.
        let odd = Fixed {
            rate: Some(2.8e6),
            center: None,
        };
        let err = plan(&both, &caps, 3.2e6, 16, odd).unwrap_err().to_string();
        assert!(err.contains("not one this radio offers"), "{err}");
        // An automatic mode that can't fit names the rate it was fitted to.
        let err = plan(
            &[m(Mode::AcarsPoa, &[129_125_000]), m(Mode::Vdl2, &[])],
            &caps,
            3.2e6,
            16,
            Fixed {
                rate: Some(2.4e6),
                center: None,
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("at 2.40 MS/s"), "{err}");
    }

    #[test]
    fn an_explicit_center_steers_the_channels() {
        let caps = RateCaps::Ranges(vec![(900_001.0, 10_000_000.0, 0.0)]);
        let members = [m(Mode::Vdes, &[157_000_000]), m(Mode::Ais, &[])];
        let at = |center| Fixed { rate: None, center };
        // On its own the planner tunes between the channels...
        let auto = plan(&members, &caps, 10e6, 1, at(None)).unwrap();
        assert_eq!(auto.channels[1], vec![156_825_000]);
        // ...with a center it keeps it and picks AIS nearest to it.
        let p = plan(&members, &caps, 10e6, 1, at(Some(160_000_000))).unwrap();
        assert_eq!(p.center_hz, 160_000_000);
        assert_eq!(p.channels[1], vec![161_975_000]);
        // A center too far from the explicit channels is refused.
        assert!(plan(&members, &caps, 10e6, 1, at(Some(165_000_000))).is_err());
    }

    #[test]
    fn the_dc_nudge_is_counted_in_the_window() {
        // 157.2 to 166.8 MHz is exactly 80% of 12 MS/s, but the channel on
        // the midpoint moves the center 25 kHz, so the low edge would fall
        // outside the usable part.
        let caps = RateCaps::Discrete(vec![12_000_000]);
        let err = plan(
            &[
                m(Mode::Ais, &[162_000_000]),
                m(Mode::Vdes, &[157_200_000, 166_800_000]),
            ],
            &caps,
            12e6,
            16,
            Fixed::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("offers up to 12.00 MS/s"), "{err}");
    }

    #[test]
    fn stepped_ranges_offer_only_their_steps() {
        let caps = RateCaps::Ranges(vec![(2_000_000.0, 10_000_000.0, 2_000_000.0)]);
        let members = [m(Mode::AcarsPoa, &[]), m(Mode::Vdl2, &[])];
        let r = pick_rate(&caps, &members, 5_100_000.0, 10e6).unwrap();
        assert_eq!(r, 6_000_000.0);
        let cont = RateCaps::Ranges(vec![(5_000_000.0, 5_010_000.0, 0.0)]);
        assert_eq!(pick_rate(&cont, &members, 5_001_000.0, 5_005_000.0), Some(5_001_000.0));
    }

    struct Ramp {
        n: usize,
        left: usize,
    }
    impl IqSource for Ramp {
        fn sample_rate(&self) -> f64 {
            1e6
        }
        fn center_freq_hz(&self) -> u64 {
            100_000_000
        }
        fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
            if self.left == 0 {
                return Err(SdrError::EndOfStream);
            }
            let k = buf.len().min(self.left).min(1000);
            for (i, s) in buf[..k].iter_mut().enumerate() {
                *s = Complex::new((self.n + i) as f32, 0.0);
            }
            self.n += k;
            self.left -= k;
            Ok(k)
        }
    }

    #[test]
    fn graceful_stop_drains_a_full_live_queue_and_the_partial_hop() {
        // Hold the first read until the readers register. Stop during that
        // read, with enough samples to fill both queues and a partial hop.
        struct LastRead(Ramp, Receiver<()>, Arc<AtomicBool>);
        impl IqSource for LastRead {
            fn sample_rate(&self) -> f64 {
                self.0.sample_rate()
            }
            fn center_freq_hz(&self) -> u64 {
                self.0.center_freq_hz()
            }
            fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
                self.1.recv().map_err(|_| SdrError::Config("unexpected extra read".into()))?;
                self.2.store(true, Ordering::Relaxed);
                self.0.read(buf)
            }
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = sync_channel(0);
        let total = QUEUE * 24 + 7;
        let src = LastRead(Ramp { n: 0, left: total }, rx, stop.clone());
        let mut handles = split(Box::new(src), 2, false, "test".into(), Some((32, 8)));
        for h in &mut handles {
            assert!(h.drain_on_stop(stop.clone()));
        }
        tx.send(()).unwrap();
        drop(tx);
        // Leave the second queue full until the first gets the partial block.
        let mut readers = handles.iter_mut();
        let first = readers.next().unwrap();
        let second = readers.next().unwrap();
        for index in 0..QUEUE {
            assert_eq!(first.read_block().unwrap().index, index as u64);
        }
        let tail = first.read_block().unwrap();
        assert_eq!(tail.real, 7);
        let mut got = Vec::new();
        for _ in 0..=QUEUE {
            let b = second.read_block().unwrap();
            got.extend(b.new_samples().iter().map(|s| s.re as usize));
        }
        assert_eq!(got, (0..total).collect::<Vec<_>>());
        for h in [first, second] {
            assert_eq!(h.read_block().unwrap().real, 0);
            assert!(matches!(h.read_block(), Err(SdrError::EndOfStream)));
        }
    }

    /// A radio that stops answering mid-block: the samples it delivered
    /// still come out in the last blocks, then readers get its error.
    #[test]
    fn a_radio_that_fails_mid_block_still_delivers_what_it_read() {
        struct Dies(Ramp);
        impl IqSource for Dies {
            fn sample_rate(&self) -> f64 {
                1e6
            }
            fn center_freq_hz(&self) -> u64 {
                100_000_000
            }
            fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
                match self.0.read(buf) {
                    Err(SdrError::EndOfStream) => Err(SdrError::Config("unplugged".into())),
                    r => r,
                }
            }
        }
        let (n, v) = (1_000usize, 250usize);
        // 2 000 samples, hop 750: two whole blocks, then 500 in a partial one.
        let total = 2_000;
        let mut handles =
            split(Box::new(Dies(Ramp { n: 0, left: total })), 1, true, "test".into(), Some((n, v)));
        let mut blk = handles.pop().unwrap();
        let mut got = Vec::new();
        let err = loop {
            match blk.read_block() {
                Ok(b) => got.extend(b.new_samples().iter().map(|c| c.re as usize)),
                Err(e) => break e,
            }
        };
        assert_eq!(got, (0..total).collect::<Vec<_>>(), "every sample read comes out");
        assert!(err.to_string().contains("consecutive read errors"), "{err}");
    }

    #[test]
    fn every_reader_gets_every_sample_in_order() {
        let handles = split(
            Box::new(Ramp { n: 0, left: 10_000 }),
            3,
            true,
            "test".into(),
            None,
        );
        let threads: Vec<_> = handles
            .into_iter()
            .map(|mut h| {
                std::thread::spawn(move || {
                    assert_eq!(h.sample_rate(), 1e6);
                    let mut got = Vec::new();
                    let mut buf = vec![Complex::new(0.0, 0.0); 777];
                    loop {
                        match h.read(&mut buf) {
                            Ok(n) => got.extend(buf[..n].iter().map(|c| c.re as usize)),
                            Err(SdrError::EndOfStream) => break,
                            Err(e) => panic!("{e}"),
                        }
                    }
                    got
                })
            })
            .collect();
        for t in threads {
            assert_eq!(t.join().unwrap(), (0..10_000).collect::<Vec<_>>());
        }
    }

    /// Readers of a capture cut into overlap-save blocks get every block in
    /// order, each repeating the last block's tail, and the stream's end
    /// zero-padded (one part-real block, one all-padding block); a reader of
    /// plain IQ on the same radio gets exactly the radio's samples.
    #[test]
    fn block_readers_share_blocks_and_iq_readers_get_the_stream() {
        let (n, v) = (1_000usize, 250usize);
        let total = 10_000;
        let mut handles = split(Box::new(Ramp { n: 0, left: total }), 2, true, "test".into(), Some((n, v)));
        let mut iq = handles.pop().unwrap();
        let mut blk = handles.pop().unwrap();
        assert_eq!(blk.block_plan(), Some((n, v)));
        let t = std::thread::spawn(move || {
            let mut got = Vec::new();
            let mut buf = vec![Complex::new(0.0f32, 0.0); 333];
            while let Ok(k) = iq.read(&mut buf) {
                got.extend(buf[..k].iter().map(|c| c.re as usize));
            }
            got
        });
        let mut prev: Option<Arc<SharedBlock>> = None;
        let mut reals = Vec::new();
        while let Ok(b) = blk.read_block() {
            assert_eq!(b.index, reals.len() as u64);
            assert_eq!(b.samples.len(), n);
            if let Some(p) = &prev {
                assert_eq!(&b.samples[..v], &p.samples[n - v..]);
            } else {
                assert!(b.samples[..v].iter().all(|c| c.norm() == 0.0));
            }
            // New samples continue the ramp, then zeros past the end.
            let first = reals.len() * (n - v);
            for (j, c) in b.samples[v..].iter().enumerate() {
                let want = if first + j < total { (first + j) as f32 } else { 0.0 };
                assert_eq!(c.re, want, "block {} sample {j}", b.index);
            }
            reals.push(b.real);
            prev = Some(b);
        }
        // 10 000 samples, hop 750: 13 whole blocks, the last 250 samples in
        // a padded block, and one block of padding after.
        let mut want = vec![750; 13];
        want.extend([250, 0]);
        assert_eq!(reals, want);
        assert_eq!(t.join().unwrap(), (0..total).collect::<Vec<_>>());
    }

    /// The transform is shared when both ACARS and VDL2 collapse into
    /// multi-channel decoders on the radio; with one of them it isn't (the
    /// session's own front end does the same work).
    #[test]
    fn acars_and_vdl2_on_one_airspy_get_a_shared_block_geometry() {
        let caps = RateCaps::Discrete(vec![2_500_000, 10_000_000]);
        let members = [m(Mode::AcarsPoa, &ACARS_EU), m(Mode::Vdl2, &[])];
        let p = plan(&members, &caps, 10e6, 16, Fixed::default()).unwrap();
        let (n, v) = fastconv_blocks(&members, &p).expect("shared geometry");
        let fc = xng_dsp::FastConvPlan { input_rate: p.sample_rate, n, v };
        for (r, _) in [
            xng_mode_acars::AcarsMultiChannelDecoder::FASTCONV_USE,
            xng_mode_vdl2::Vdl2MultiChannelDecoder::fastconv_use(p.sample_rate),
        ] {
            let x = n as f64 * r / p.sample_rate;
            assert!((x - x.round()).abs() < 1e-9, "N not whole at {r}");
        }
        let offs = |k: usize| -> Vec<f64> {
            p.channels[k].iter().map(|&f| f as f64 - p.center_hz as f64).collect()
        };
        xng_mode_acars::AcarsMultiChannelDecoder::new_on_plan(fc.clone(), &offs(0)).unwrap();
        xng_mode_vdl2::Vdl2MultiChannelDecoder::new_on_plan(fc, &offs(1)).unwrap();

        // ACARS alone on the radio (the VDL2 session not a reader of it).
        assert_eq!(fastconv_blocks(&members[..1], &p), None);
    }

    /// An airband session reads the ACARS and VDL2 sessions' transform
    /// without making their blocks any longer.
    #[test]
    fn airband_joins_the_acars_and_vdl2_blocks_without_growing_them() {
        let khz = |v: &[u64]| -> Vec<u64> { v.iter().map(|f| f * 1_000).collect() };
        let atc = khz(&[132_100, 133_425, 134_000, 135_325]);
        let members = [
            m(Mode::AcarsPoa, &khz(&[129_350, 130_025, 131_550, 131_725])),
            m(Mode::Vdl2, &khz(&[136_650, 136_975])),
            m(Mode::Airband, &atc),
        ];
        let caps = RateCaps::Discrete(vec![2_500_000, 10_000_000]);
        let p = plan(&members, &caps, 10e6, 16, Fixed::default()).unwrap();
        let (n, v) = fastconv_blocks(&members, &p).expect("shared geometry");
        assert_eq!(Some((n, v)), fastconv_blocks(&members[..2], &p));
        let fc = xng_dsp::FastConvPlan { input_rate: p.sample_rate, n, v };
        let offs: Vec<f64> = p.channels[2].iter().map(|&f| f as f64 - p.center_hz as f64).collect();
        assert_eq!(offs.len(), atc.len());
        let cfgs = vec![Default::default(); offs.len()];
        xng_mode_airband::AirbandMultiChannelDecoder::new_on_plan(fc, &offs, cfgs).unwrap();

        // An 8.33 kHz channel, which no block puts on a bin, doesn't move the
        // others off theirs.
        let mut p833 = p.clone();
        p833.channels[2][0] = 132_108_333;
        assert_eq!(fastconv_blocks(&members, &p833), Some((n, v)));

        // Airband and one other mode are enough to share.
        let tail = |k: usize| SharedPlan { channels: p.channels[k..].to_vec(), ..p.clone() };
        assert!(fastconv_blocks(&members[1..], &tail(1)).is_some());
        assert_eq!(fastconv_blocks(&members[2..], &tail(2)), None);
    }

    /// Every reader gets the same transform of every block, in order,
    /// whichever thread computed it: one of the transform threads, or the
    /// reader itself when there are none (or their queues are full).
    #[test]
    fn transform_threads_give_readers_the_spectrum_they_would_compute() {
        let (n, v) = (1_000, 250);
        let total = 40 * (n - v);
        for threads in [0, 1, 2] {
            let mut t = Transforms::start(n, threads);
            assert_eq!(t.txs.len(), threads);
            let mut blocks = Vec::new();
            let mut b = Blocker::new(n, v);
            let x: Vec<Complex<f32>> = (0..total).map(|i| Complex::new((i % 97) as f32, (i % 13) as f32)).collect();
            b.push(&x, &mut |blk| {
                t.hand_out(blk, |blk| {
                    blocks.push(blk);
                    true
                })
            });
            assert_eq!(blocks.len(), 40);
            let mut own = xng_dsp::BlockTransform::new(n);
            for b in &blocks {
                let want = own.transform(&b.samples);
                let readers: Vec<_> = (0..2).map(|_| b.clone()).collect();
                std::thread::scope(|s| {
                    for r in &readers {
                        s.spawn(|| {
                            let got = r.spectrum_or(|x| xng_dsp::BlockTransform::new(n).transform(x));
                            assert_eq!(got, &want[..], "block {} with {threads} threads", r.index);
                        });
                    }
                });
            }
        }
    }

    /// A transform thread that dies with blocks queued leaves no session
    /// waiting for them: the sessions compute those transforms.
    #[test]
    fn a_dead_transform_thread_leaves_its_blocks_to_the_readers() {
        let (n, v) = (1_000, 250);
        let mut blocks = Vec::new();
        Blocker::new(n, v).push(&vec![Complex::new(1.0, 0.5); 3 * (n - v)], &mut |b| blocks.push(b));
        let (tx, rx) = sync_channel::<TransformJob>(4);
        for b in &blocks {
            tx.send(TransformJob::new(b.clone())).unwrap();
        }
        let readers: Vec<_> = blocks
            .iter()
            .cloned()
            .map(|b| {
                std::thread::spawn(move || {
                    b.spectrum_or(|x| xng_dsp::BlockTransform::new(x.len()).transform(x)).to_vec()
                })
            })
            .collect();
        let died = std::thread::spawn(move || rx.recv().unwrap().run(|_| panic!("transform thread dies"))).join();
        assert!(died.is_err());
        for (r, b) in readers.into_iter().zip(&blocks) {
            assert_eq!(r.join().unwrap(), xng_dsp::BlockTransform::new(n).transform(&b.samples));
        }
    }

    /// A reader of plain samples gets a block while its transform is still
    /// outstanding; one that reads the transform gets it when it is there.
    #[test]
    fn only_spectrum_readers_wait_for_the_transform() {
        let mut block = None;
        Blocker::new(1_000, 250).push(&[Complex::new(1.0, 0.5); 750], &mut |b| block = Some(b));
        let block = block.unwrap();
        let reader = |spectrum: bool| {
            let (tx, rx) = sync_channel(1);
            tx.send(Chunk::Block(block.clone())).unwrap();
            let mut h = Handle {
                rx,
                pending: None,
                rate: 1.0,
                center: 0,
                blocks: Some((1_000, 250)),
                spectrum: false,
                stop: Arc::new(OnceLock::new()),
                failure: Arc::new(Mutex::new(None)),
            };
            if spectrum {
                h.use_spectrum();
            }
            let (done, got) = sync_channel(1);
            std::thread::spawn(move || done.send(h.read_block().unwrap().spectrum.get().is_some()));
            got
        };
        let job = TransformJob::new(block.clone());
        // Would hang if it waited: the job is held right here.
        assert!(!reader(false).recv_timeout(std::time::Duration::from_secs(10)).unwrap());
        let waits = reader(true);
        assert!(waits.recv_timeout(std::time::Duration::from_millis(100)).is_err());
        job.run(|x| x.to_vec());
        assert!(waits.recv_timeout(std::time::Duration::from_secs(10)).unwrap());
    }

    /// Dropping one of two jobs for a block doesn't release those waiting for
    /// the other.
    #[test]
    fn a_block_waits_for_every_job_it_has() {
        let block = Arc::new(SharedBlock::new(0, vec![Complex::new(1.0, 0.5); 8], 2, 6));
        let (dropped, runs) = (TransformJob::new(block.clone()), TransformJob::new(block.clone()));
        let (done, got) = sync_channel(1);
        let waiter = block.clone();
        std::thread::spawn(move || done.send(waiter.spectrum_or(|_| panic!("a job has it")).to_vec()));
        drop(dropped);
        assert!(got.recv_timeout(std::time::Duration::from_millis(100)).is_err());
        runs.run(|x| x.to_vec());
        assert_eq!(got.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), block.samples);
    }

    /// A block every full queue turned away isn't transformed, though its
    /// producer still holds it while handing it out; the next one is.
    #[test]
    fn a_rejected_block_is_not_handed_to_a_transform_thread() {
        let mut blocks = Vec::new();
        Blocker::new(1_000, 250).push(&[Complex::new(1.0, 0.5); 1_500], &mut |b| blocks.push(b));
        let (taken, rejected) = (blocks.pop().unwrap(), blocks.pop().unwrap());
        let mut t = Transforms::start(1_000, 1);
        t.hand_out(rejected.clone(), |_| false);
        t.hand_out(taken.clone(), |_| true);
        // One thread takes jobs in order: the first would be done by now.
        taken.wait_transform();
        assert!(taken.spectrum.get().is_some());
        rejected.wait_transform();
        assert!(rejected.spectrum.get().is_none());
    }

    /// A block only its job still holds (the sessions that took it have gone)
    /// isn't transformed; one a session holds is.
    #[test]
    fn a_block_nobody_holds_any_more_is_not_transformed() {
        let mut blocks = Vec::new();
        Blocker::new(1_000, 250).push(&[Complex::new(1.0, 0.5); 1_500], &mut |b| blocks.push(b));
        let (held, lost) = (blocks.pop().unwrap(), blocks.pop().unwrap());
        TransformJob::new(held.clone()).run(|x| x.to_vec());
        assert!(held.spectrum.get().is_some());
        TransformJob::new(lost).run(|_| panic!("nobody holds this block"));
    }

    #[test]
    fn long_blocks_queue_fewer_deep() {
        assert_eq!(queue_depth(None), QUEUE);
        assert_eq!(queue_depth(Some((80_000, 20_000))), QUEUE);
        for n in [320_000, 448_000, 1 << 20] {
            let d = queue_depth(Some((n, n / 4)));
            assert!(d >= 4 && d * n <= QUEUE_SAMPLES, "{d} blocks of {n}");
        }
    }

    /// The wider the capture, the more a second pass over it costs, so
    /// sharing has to hold at the rates wideband radios run at.
    #[test]
    fn acars_vdl2_and_airband_share_a_64_msps_capture() {
        let khz = |v: &[u64]| -> Vec<u64> { v.iter().map(|f| f * 1_000).collect() };
        let members = [
            m(Mode::AcarsPoa, &khz(&[129_350, 130_025, 131_550, 131_725])),
            m(Mode::Vdl2, &khz(&[136_650, 136_975])),
            m(Mode::Airband, &khz(&[118_300, 124_800, 133_425, 134_000])),
        ];
        for rate in [40_000_000u32, 61_440_000, 64_000_000] {
            let fixed = Fixed { rate: Some(rate.into()), center: Some(127_500_000) };
            let p = plan(&members, &RateCaps::Discrete(vec![rate]), rate.into(), 32, fixed).unwrap();
            let (n, v) = fastconv_blocks(&members, &p).unwrap_or_else(|| panic!("no shared geometry at {rate} S/s"));
            let fc = xng_dsp::FastConvPlan { input_rate: p.sample_rate, n, v };
            let offs = |k: usize| -> Vec<f64> {
                p.channels[k].iter().map(|&f| f as f64 - p.center_hz as f64).collect()
            };
            xng_mode_acars::AcarsMultiChannelDecoder::new_on_plan(fc.clone(), &offs(0)).unwrap();
            xng_mode_vdl2::Vdl2MultiChannelDecoder::new_on_plan(fc.clone(), &offs(1)).unwrap();
            let cfgs = vec![Default::default(); offs(2).len()];
            xng_mode_airband::AirbandMultiChannelDecoder::new_on_plan(fc, &offs(2), cfgs).unwrap();
        }
    }

    /// Aero and STD-C on one L-band radio read one transform too: the block
    /// size serves both channel rates and every carrier, and each mode's
    /// multi-channel decoder builds on it.
    #[test]
    fn aero_and_stdc_on_one_radio_get_a_shared_block_geometry() {
        let mhz = |v: &[f64]| -> Vec<u64> { v.iter().map(|f| (f * 1e6).round() as u64).collect() };
        let aero = mhz(&[1545.020, 1545.075, 1545.110, 1545.320, 1546.0625, 1546.0775]);
        let stdc = mhz(&[1537.700, 1539.525, 1539.545, 1539.685]);
        let members = [m(Mode::AeroL, &aero), m(Mode::StdC, &stdc)];
        let caps = RateCaps::Discrete(vec![2_000_000, 12_000_000]);
        let fixed = Fixed { rate: Some(12e6), center: Some(1_541_889_000) };
        let p = plan(&members, &caps, 12e6, 32, fixed).unwrap();
        let (n, v) = fastconv_blocks(&members, &p).expect("shared geometry");
        let fc = xng_dsp::FastConvPlan { input_rate: p.sample_rate, n, v };
        let offs = |k: usize| -> Vec<f64> {
            p.channels[k].iter().map(|&f| f as f64 - p.center_hz as f64).collect()
        };
        assert_eq!((offs(0).len(), offs(1).len()), (aero.len(), stdc.len()));
        xng_mode_aero::multi::AeroMultiChannelDecoder::new_on_plan(fc.clone(), &offs(0)).unwrap();
        xng_mode_stdc::multi::StdcMultiChannelDecoder::new_on_plan(fc, &offs(1)).unwrap();

        // One of them alone gains nothing from sharing.
        assert_eq!(fastconv_blocks(&members[1..], &p), None);
    }

    /// Lending readers see every sample in order, including one that holds
    /// each borrowed run for a while: the reader thread recycles a chunk
    /// only once no reader holds it, so a slow reader's run is never
    /// overwritten under it. Mixed with a copying reader.
    #[test]
    fn lending_readers_get_every_sample_in_order() {
        // f32 counts exactly to 2^24; stay well below.
        let total = 3_000_000;
        let handles = split(Box::new(Ramp { n: 0, left: total }), 3, true, "test".into(), None);
        let threads: Vec<_> = handles
            .into_iter()
            .enumerate()
            .map(|(k, mut h)| {
                std::thread::spawn(move || {
                    let mut got: Vec<usize> = Vec::with_capacity(total);
                    if k == 2 {
                        let mut buf = vec![Complex::new(0.0, 0.0); 777];
                        loop {
                            match h.read(&mut buf) {
                                Ok(n) => got.extend(buf[..n].iter().map(|c| c.re as usize)),
                                Err(SdrError::EndOfStream) => break,
                                Err(e) => panic!("{e}"),
                            }
                        }
                        return got;
                    }
                    assert!(h.lends());
                    loop {
                        match h.read_borrowed() {
                            Ok(run) => {
                                let first: Vec<usize> = run.iter().map(|c| c.re as usize).collect();
                                if k == 1 {
                                    // Slow reader: let the others run ahead,
                                    // then check the run didn't change.
                                    std::thread::sleep(std::time::Duration::from_micros(200));
                                    assert!(run.iter().map(|c| c.re as usize).eq(first.iter().copied()));
                                }
                                got.extend(first);
                            }
                            Err(SdrError::EndOfStream) => break,
                            Err(e) => panic!("{e}"),
                        }
                    }
                    got
                })
            })
            .collect();
        for t in threads {
            assert!(t.join().unwrap().into_iter().eq(0..total));
        }
    }
}
