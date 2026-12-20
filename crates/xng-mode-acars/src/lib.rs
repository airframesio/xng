//! Native ACARS (VHF "plain old ACARS", ARINC 618) decode core.
//!
//! Pipeline per channel: wideband IQ → [`xng_dsp::Ddc`] → 24 kHz channel IQ →
//! [`demod::MskDemod`] (AM envelope → 1800 Hz discriminator → differential
//! bit decisions) → [`frame::Deframer`] (sync hunt, parity, CRC) →
//! [`frame::AcarsFrame`] → [`xng_types::Message`].
//!
//! See PROVENANCE.md for the clean-room sourcing of every protocol fact.

pub mod demod;
pub mod fec;
pub mod frame;
pub mod modulate;
mod squelch;
pub mod sublabel;

use chrono::Utc;
use num_complex::Complex;
use xng_dsp::{ChannelizedDdc, Ddc, FastConvDdc, FastConvPlan, Oversample, SharedDdc};
use xng_types::{
    AcarsCore, DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality,
};

/// Internal demod sample rate: 10 samples per bit at 2400 bd.
pub const CHANNEL_RATE: f64 = 24_000.0;
/// One-sided channel passband (MSK audio sidebands on AM).
pub const CHANNEL_PASSBAND_HZ: f64 = 5_000.0;

/// Decodes one ACARS channel out of a wideband capture.
pub struct AcarsChannelDecoder {
    ddc: Option<Ddc>,
    /// The demod + deframe back end, shared verbatim with the multi-channel
    /// decoder so the squelch interlock cannot drift between the two paths.
    back: ChannelBack,
    channel_buf: Vec<Complex<f32>>,
}

impl AcarsChannelDecoder {
    /// `input_rate` is any capture rate ≥ the 24 kHz channel rate; a
    /// non-integer multiple (e.g. an Airspy's 2.5 MS/s) is resampled by the DDC
    /// (an integer multiple like 2.4 MS/s skips the resampler).
    /// `freq_offset_hz` is the channel center relative to the capture center.
    pub fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        let ddc = if (input_rate - CHANNEL_RATE).abs() < 1e-6 && freq_offset_hz.abs() < 1e-6 {
            None
        } else {
            Some(Ddc::new(input_rate, CHANNEL_RATE, freq_offset_hz, CHANNEL_PASSBAND_HZ)?)
        };
        Ok(Self { ddc, back: ChannelBack::new(), channel_buf: Vec::new() })
    }

    /// Feed wideband IQ; returns any completed frames.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<frame::AcarsFrame> {
        let channel: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                self.channel_buf.clear();
                ddc.process(input, &mut self.channel_buf);
                &self.channel_buf
            }
            None => input,
        };
        self.back.process(channel)
    }

    /// End of stream: report the failures the deframer still holds back
    /// (oldest first, each after its timing retry).
    pub fn finish(&mut self) -> Vec<frame::AcarsFrame> {
        self.back.finish()
    }

    /// Hold the presence gate open, disabling the squelch for this channel.
    ///
    /// The gate is a CPU optimisation, not a decode decision, so it must be
    /// possible to take it out of the path and compare — see
    /// `examples/sensitivity.rs`, which runs both arms.
    pub fn hold_squelch_open(&mut self, hold: bool) {
        self.back.hold = hold;
        self.back.demod.hold_squelch_open(hold);
    }

    /// Enable or disable burst-buffered fixed-clock timing retry on CRC
    /// failures (default: enabled).
    pub fn set_timing_retry(&mut self, enable: bool) {
        self.back.timing_retry = enable;
    }

    /// Smoothed channel envelope level in dBFS (rough RSSI for metadata).
    pub fn level_dbfs(&self) -> f32 {
        self.back.demod.level_dbfs()
    }

    /// Channel noise-floor estimate in dBFS (envelope power over silence).
    pub fn noise_dbfs(&self) -> f32 {
        self.back.demod.noise_dbfs()
    }
}

/// Channel-rate samples processed between deframer-interlock checks.
///
/// The interlock can only be evaluated where the deframer has actually seen
/// the bits, i.e. between demod calls, so this bounds how late it can react.
/// It has to stay below the squelch's hangover or the gate could shut
/// mid-block before the interlock gets a say.
///
/// Fixing it here rather than inheriting whatever the caller passes is what
/// makes that guarantee hold at any sample rate. The decode loop reads 65 536
/// wideband samples at a time, which is 655 channel samples at 2.4 MS/s — but
/// 65 536 of them when the input is already at the 24 kHz channel rate, i.e.
/// 2.73 s, twenty-seven times the hangover. At that size the interlock was
/// inert.
const INTERLOCK_BLOCK: usize = 1_024;

/// Sub-bit phases (in samples, at 10 samples/bit) tried on CRC-failed bursts
/// with a fixed clock (even phases first for quick 0.2-bit coverage, then odd).
const RETRY_PHASES: [f64; 10] = [0.0, 2.0, 4.0, 6.0, 8.0, 1.0, 3.0, 5.0, 7.0, 9.0];

/// Pre-key lead-in included before `sync_pos` when slicing the filtered ring
/// buffer for fixed-clock retry (100 ms at 24 kHz).
const RETRY_LEAD_IN: u64 = 2_400;

/// Shortest buffered window worth retrying (about 50 bits at 24 kHz): less
/// than that cannot hold a block header, let alone a whole block.
const RETRY_MIN_SAMPLES: usize = 500;

/// How far (in samples) a retry decode's sync may sit from the failed
/// block's sync and still be the same transmission: a few bits either way
/// covers the two timing paths' disagreement, and a neighbouring block in
/// the window starts much further off.
const RETRY_SYNC_SLACK: u64 = 4 * 10;

/// Two decodes of one block carry the same message.
fn same_frame(a: &frame::AcarsFrame, b: &frame::AcarsFrame) -> bool {
    a.mode == b.mode
        && a.tail == b.tail
        && a.ack == b.ack
        && a.label == b.label
        && a.block_id == b.block_id
        && a.msg_num == b.msg_num
        && a.flight == b.flight
        && a.text == b.text
        && a.more_to_come == b.more_to_come
}

/// Join a second batch of per-channel results onto the first, each channel's
/// frames in arrival order, channels ascending and without empty entries:
/// the order [`AcarsMultiChannelDecoder::process`] gives and its callers
/// read in one pass.
fn merge_by_channel<T>(mut out: Vec<(usize, Vec<T>)>, more: Vec<(usize, Vec<T>)>) -> Vec<(usize, Vec<T>)> {
    for (i, frames) in more.into_iter().filter(|(_, f)| !f.is_empty()) {
        match out.iter_mut().find(|(j, _)| *j == i) {
            Some((_, v)) => v.extend(frames),
            None => out.push((i, frames)),
        }
    }
    out.sort_by_key(|(i, _)| *i);
    out
}

/// Whether a failed window with no frame of its own goes before the failures
/// the deframer released on the same bit: it does when it started earlier
/// than the first of them (or there are none).
fn lone_window_first(window: (u64, u64), first_orphan: Option<(u64, u64)>) -> bool {
    first_orphan.is_none_or(|o| window.0 < o.0)
}

/// A live CRC-valid frame is the block the retry already reported only if it
/// is the same message and synced where the retry recovered it; a repeat of
/// the message from a block synced elsewhere is a transmission of its own.
fn is_retry_copy(retry: &(frame::AcarsFrame, u64), live: &frame::AcarsFrame, live_sync: u64) -> bool {
    same_frame(&retry.0, live) && live_sync.abs_diff(retry.1) <= RETRY_SYNC_SLACK
}

/// Per-channel demod + deframe back end (the part downstream of the DDC),
/// shared by both the single-channel and multi-channel decoders.
struct ChannelBack {
    demod: demod::MskDemod,
    deframer: frame::Deframer,
    bit_buf: Vec<u8>,
    /// Tone reliability of each bit in `bit_buf`.
    soft_buf: Vec<f32>,
    /// Filtered-stream sample index of each bit in `bit_buf`.
    pos_buf: Vec<u64>,
    /// Reusable scratch buffers for fixed-clock timing retry on failed bursts.
    retry_iq: Vec<Complex<f32>>,
    retry_bits: Vec<u8>,
    retry_soft: Vec<f32>,
    /// Filtered-stream end position of the most recent CRC-OK frame, preventing
    /// retries from reaching back into an already-decoded burst.
    last_ok_end: u64,
    /// The last frame the timing retry recovered, with the sync it was
    /// recovered at: the main path may still finish that same block (a
    /// shelved collector, say) and must not report it twice.
    last_retry: Option<(frame::AcarsFrame, u64)>,
    /// Enable burst-buffered fixed-clock timing retry on failed bursts.
    timing_retry: bool,
    /// Squelch disabled for this channel (see
    /// [`AcarsMultiChannelDecoder::hold_squelch_open`]); keeps the per-chunk
    /// deframer interlock from clearing the hold underneath it.
    hold: bool,
}

impl ChannelBack {
    fn new() -> Self {
        Self {
            demod: demod::MskDemod::new(),
            deframer: frame::Deframer::new(),
            bit_buf: Vec::new(),
            soft_buf: Vec::new(),
            pos_buf: Vec::new(),
            retry_iq: Vec::new(),
            retry_bits: Vec::new(),
            retry_soft: Vec::new(),
            last_ok_end: 0,
            last_retry: None,
            timing_retry: true,
            hold: false,
        }
    }

    /// Re-demodulate `[start, end)` from the filtered-sample ring buffer with a
    /// fixed 10-sample/bit clock across [`RETRY_PHASES`] (bypassing the noisy
    /// FM-discriminator timing loop). A frame is accepted only once two phases
    /// decode it identically: each phase re-runs the deframer's parity repair,
    /// so ten independent tries at a garbled block would otherwise multiply
    /// its chance of a CRC-passing miscorrection (about 3x in collision and
    /// low-SNR tests). Agreement brings that back to the single-pass rate at
    /// low SNR and to under twice it in collisions.
    ///
    /// Only decodes whose sync lies within [`RETRY_SYNC_SLACK`] of the failed
    /// block's own count: the window also holds the lead-in and the rest of
    /// the demodulated chunk, where another transmission may sit.
    /// [`Self::retry_fixed_clock`], recording the repair: the next retry
    /// window starts after the recovered block, and a CRC-valid copy of it
    /// that the live path completes later is suppressed (see `last_retry`).
    fn retry_window(&mut self, sync_pos: u64, end_pos: u64) -> Option<frame::AcarsFrame> {
        let (rf, rec_sync, rec_end) = self.retry_fixed_clock(sync_pos, end_pos)?;
        self.last_ok_end = rec_end;
        self.last_retry = Some((rf.clone(), rec_sync));
        Some(rf)
    }

    /// Re-demodulate a failed block's window at fixed clock phases. Returns
    /// the recovered frame and the filtered-stream positions of its sync and
    /// of where it ended (which can be well before `end_pos`, e.g. after a
    /// runaway).
    fn retry_fixed_clock(&mut self, sync_pos: u64, end_pos: u64) -> Option<(frame::AcarsFrame, u64, u64)> {
        let win_start = sync_pos.saturating_sub(RETRY_LEAD_IN).max(self.last_ok_end);
        let win_end = self.demod.filtered_pos().max(end_pos);
        if win_end <= win_start + RETRY_MIN_SAMPLES as u64 {
            return None;
        }
        self.demod.copy_filtered_window(win_start, win_end, &mut self.retry_iq);
        if self.retry_iq.len() <= RETRY_MIN_SAMPLES {
            return None;
        }
        // CRC-valid decodes of this block so far, with the phase behind each.
        let mut seen: Vec<(usize, frame::AcarsFrame)> = Vec::new();
        for (pi, &phase) in RETRY_PHASES.iter().enumerate() {
            demod::MskDemod::demod_fixed_phase(
                &self.retry_iq,
                phase,
                &mut self.retry_bits,
                &mut self.retry_soft,
            );
            let mut def = frame::Deframer::new();
            for (i, (&b, &s)) in self.retry_bits.iter().zip(&self.retry_soft).enumerate() {
                let pos = win_start + phase as u64 + (i * demod::SAMPLES_PER_BIT) as u64;
                let Some(f) = def.push_bit_soft_pos(b, s, pos) else { continue };
                if !f.crc_ok || def.emitted_sync_pos().abs_diff(sync_pos) > RETRY_SYNC_SLACK {
                    continue;
                }
                if seen.iter().any(|(p, g)| *p != pi && same_frame(g, &f)) {
                    return Some((f, def.emitted_sync_pos(), pos));
                }
                seen.push((pi, f));
            }
        }
        None
    }

    /// Report the failures the deframer held back and then let go, oldest
    /// first: each one, or what the timing retry makes of it.
    fn drain_orphans(&mut self, frames: &mut Vec<frame::AcarsFrame>) {
        while let Some((of, (s_pos, e_pos))) = self.deframer.take_orphan_window() {
            let rf = if self.timing_retry { self.retry_window(s_pos, e_pos) } else { None };
            frames.push(rf.unwrap_or(of));
        }
    }

    /// End of stream: the failures the deframer still holds back.
    fn finish(&mut self) -> Vec<frame::AcarsFrame> {
        self.deframer.end_stream();
        let mut frames = Vec::new();
        self.drain_orphans(&mut frames);
        frames
    }

    /// Feed already-downconverted 24 kHz channel IQ; return completed frames.
    ///
    /// Walked in [`INTERLOCK_BLOCK`] pieces so the deframer interlock is
    /// re-evaluated on a fixed timebase rather than on whatever the caller
    /// happened to pass.
    fn process(&mut self, channel: &[Complex<f32>]) -> Vec<frame::AcarsFrame> {
        let mut frames = Vec::new();
        for block in channel.chunks(INTERLOCK_BLOCK) {
            self.bit_buf.clear();
            self.soft_buf.clear();
            self.pos_buf.clear();
            self.demod.process_soft_tagged(
                block,
                &mut self.bit_buf,
                &mut self.soft_buf,
                &mut self.pos_buf,
            );
            for i in 0..self.bit_buf.len() {
                let bit = self.bit_buf[i];
                let soft = self.soft_buf[i];
                let pos = self.pos_buf[i];
                let emitted = self.deframer.push_bit_soft_pos(bit, soft, pos);
                let mut failed = self.deframer.take_failed_window();
                // A window that failed with no frame of its own (a shelf that
                // ran away holding nothing back) is retried before failures
                // released on the same bit if it is older than them.
                if emitted.is_none() && self.timing_retry {
                    if let Some(w) = failed.filter(|&w| lone_window_first(w, self.deframer.next_orphan_window())) {
                        frames.extend(self.retry_window(w.0, w.1));
                        failed = None;
                    }
                }
                // A failure the deframer held back and then lost behind a
                // restart came first: report it, or what the retry makes of it.
                self.drain_orphans(&mut frames);
                if let Some(f) = emitted {
                    if f.crc_ok {
                        self.last_ok_end = pos;
                        // The retry already reported this block (a later,
                        // retransmitted copy starts after it and is kept).
                        let sync = self.deframer.emitted_sync_pos();
                        if self.last_retry.take().is_some_and(|r| is_retry_copy(&r, &f, sync)) {
                            continue;
                        }
                        frames.push(f);
                    } else if let Some((s_pos, e_pos)) = failed.filter(|_| self.timing_retry) {
                        frames.push(self.retry_window(s_pos, e_pos).unwrap_or(f));
                    } else {
                        frames.push(f);
                    }
                } else if let Some((s_pos, e_pos)) = failed.filter(|_| self.timing_retry) {
                    frames.extend(self.retry_window(s_pos, e_pos));
                }
            }
            // Mid-block at this boundary means the gate must stay open across
            // the next one, so a fading signal is followed to the end of the
            // frame instead of being cut off by the squelch closing under it.
            self.demod.hold_squelch_open(self.hold || self.deframer.is_collecting());
        }
        frames
    }
}

/// Shared multi-channel downconverter front end. Two implementations with the
/// same `(input_rate, output_rate, offsets, passband) -> process` contract:
///
/// * [`Front::Channelized`] — a polyphase channelizer ([`xng_dsp::ChannelizedDdc`]):
///   one FFT pass produces every channel, cost independent of channel count
///   and span. The default.
/// * [`Front::Shared`] — a shared decimation ([`xng_dsp::SharedDdc`]): one
///   full-rate decimation feeds cheap per-channel finishes. The fallback; its
///   win shrinks as the channels spread across the band.
//
// Reverting the channelizer commit removes the `Channelized` arm and the
// `Front` indirection, leaving the decoder on `SharedDdc` directly.
enum Front {
    Channelized(ChannelizedDdc),
    Shared(SharedDdc),
    FastConv(FastConvDdc),
}

impl Front {
    fn process(&mut self, input: &[Complex<f32>], out: &mut [Vec<Complex<f32>>]) {
        match self {
            Self::Channelized(c) => c.process(input, out),
            Self::Shared(s) => s.process(input, out),
            Self::FastConv(f) => f.process(input, out),
        }
    }

    /// End of stream: emit what the front end still holds. Only the fast
    /// convolution holds whole blocks back; the filter banks' tails are a
    /// filter delay, as for a single-channel `Ddc`. True when it emitted.
    fn flush(&mut self, out: &mut [Vec<Complex<f32>>]) -> bool {
        match self {
            Self::FastConv(f) => {
                f.flush(out);
                true
            }
            Self::Channelized(_) | Self::Shared(_) => false,
        }
    }
}

/// Decodes SEVERAL ACARS channels out of one wideband capture with a single
/// shared downconverter front end: the wideband-rate work is done once for all
/// channels, then each channel does the usual MSK demod / deframe. Equivalent
/// output to N independent [`AcarsChannelDecoder`]s, far less CPU when the
/// channel count is high (the acarsdec-replacement scenario).
pub struct AcarsMultiChannelDecoder {
    front: Front,
    backs: Vec<ChannelBack>,
    channel_bufs: Vec<Vec<Complex<f32>>>,
}

impl AcarsMultiChannelDecoder {
    /// `input_rate` is the wideband capture rate; `offsets` are each channel's
    /// center relative to the capture center (Hz). Requires `input_rate` ≥ the
    /// 24 kHz channel rate and wide enough to span every channel.
    ///
    /// Uses the fast-convolution front end ([`FastConvDdc`]): one FFT per
    /// block of the capture serves every channel, which costs a fraction of
    /// a filter bank on the RTL-SDR and Airspy rates people run. Falls back
    /// to the 2× oversampled channelizer ([`Oversample::Twice`]) when no
    /// block size serves the rate, then to the shared decimation.
    ///
    /// Every front end filters each channel to ±[`CHANNEL_PASSBAND_HZ`] before
    /// the demod, which takes the envelope of whatever it is handed: with
    /// only the bin's anti-alias stage, a strong neighbour 5–12 kHz away
    /// swamped a weak channel the shared decimation still decoded (PERF-20).
    /// Oversampled because a critically sampled bank folds everything ½–1½
    /// bins from a bin center into that bin: with a capture centered off the
    /// 25 kHz raster, channels sit off their bin centers and a neighbour
    /// 20–25 kHz away lands inside the weak channel's passband, where no
    /// channel filter can remove it. The 2× bank matched the shared
    /// decimation on every neighbour/offset case of the `acars_interf`
    /// harness.
    pub fn new(input_rate: f64, offsets: &[f64]) -> Result<Self, String> {
        // `XNG_FASTCONV=0` keeps the channelizer (for A/B runs).
        if xng_dsp::fastconv::enabled() {
            if let Ok(d) = Self::new_fastconv(input_rate, offsets) {
                return Ok(d);
            }
        }
        let front = match ChannelizedDdc::with_oversample(
            input_rate,
            CHANNEL_RATE,
            offsets,
            CHANNEL_PASSBAND_HZ,
            Oversample::Twice,
        ) {
            Ok(c) => Front::Channelized(c),
            // On double failure report BOTH errors so an unusual capture
            // config shows why the default channelizer was rejected too.
            Err(chan_err) => Front::Shared(
                SharedDdc::new(input_rate, CHANNEL_RATE, offsets, CHANNEL_PASSBAND_HZ).map_err(
                    |shared_err| {
                        format!(
                            "channelizer rejected ({chan_err}); shared-decim also failed ({shared_err})"
                        )
                    },
                )?,
            ),
        };
        let backs = offsets.iter().map(|_| ChannelBack::new()).collect();
        let channel_bufs = offsets.iter().map(|_| Vec::new()).collect();
        Ok(Self { front, backs, channel_bufs })
    }

    /// Build with the fast-convolution front end explicitly (no fallback).
    pub fn new_fastconv(input_rate: f64, offsets: &[f64]) -> Result<Self, String> {
        let front = Front::FastConv(FastConvDdc::new(
            input_rate,
            CHANNEL_RATE,
            offsets,
            CHANNEL_PASSBAND_HZ,
        )?);
        let backs = offsets.iter().map(|_| ChannelBack::new()).collect();
        let channel_bufs = offsets.iter().map(|_| Vec::new()).collect();
        Ok(Self { front, backs, channel_bufs })
    }

    /// What ACARS needs from a fast-convolution front end, (output rate,
    /// passband): for planning a block geometry shared with other modes
    /// ([`FastConvPlan::for_channels`]).
    pub const FASTCONV_USE: (f64, f64) = (CHANNEL_RATE, CHANNEL_PASSBAND_HZ);

    /// Fast-convolution front end on a block geometry shared with other
    /// consumers of the capture: feed it with [`Self::process_spectrum`].
    pub fn new_on_plan(plan: FastConvPlan, offsets: &[f64]) -> Result<Self, String> {
        let front = Front::FastConv(FastConvDdc::with_plan(plan, CHANNEL_RATE, offsets, CHANNEL_PASSBAND_HZ)?);
        let backs = offsets.iter().map(|_| ChannelBack::new()).collect();
        let channel_bufs = offsets.iter().map(|_| Vec::new()).collect();
        Ok(Self { front, backs, channel_bufs })
    }

    /// The fast-convolution front end, when this decoder has one (to
    /// transform a shared block for [`Self::process_spectrum`]).
    pub fn fastconv(&self) -> Option<&FastConvDdc> {
        match &self.front {
            Front::FastConv(f) => Some(f),
            _ => None,
        }
    }

    /// [`Self::process`] from a shared block's transform: block `index` of
    /// the stream and its [`FastConvDdc::transform`]. Errors when the front
    /// end isn't a fast convolution.
    pub fn process_spectrum(
        &mut self,
        index: u64,
        bins: &[Complex<f32>],
    ) -> Result<Vec<(usize, Vec<frame::AcarsFrame>)>, String> {
        let Front::FastConv(f) = &mut self.front else {
            return Err("process_spectrum needs a fast-convolution front end".into());
        };
        f.process_bins(index, bins, &mut self.channel_bufs);
        Ok(self.run_backs())
    }

    /// Build with the shared-decimation front end explicitly (the fallback
    /// path; used to compare front ends and as the revert target).
    pub fn new_shared(input_rate: f64, offsets: &[f64]) -> Result<Self, String> {
        let front =
            Front::Shared(SharedDdc::new(input_rate, CHANNEL_RATE, offsets, CHANNEL_PASSBAND_HZ)?);
        let backs = offsets.iter().map(|_| ChannelBack::new()).collect();
        let channel_bufs = offsets.iter().map(|_| Vec::new()).collect();
        Ok(Self { front, backs, channel_bufs })
    }

    /// Build with the critically sampled channelizer front end explicitly
    /// (no fallback).
    pub fn new_channelized(input_rate: f64, offsets: &[f64]) -> Result<Self, String> {
        Self::new_channelized_with_oversample(input_rate, offsets, Oversample::Critical)
    }

    /// Build with the channelizer front end explicitly (no fallback), with
    /// the bank's oversampling chosen: [`Oversample::Twice`] serves every
    /// channel flat wherever it falls in its bin (no roll-off for channels
    /// off a bin center) at a higher bank cost.
    pub fn new_channelized_with_oversample(
        input_rate: f64,
        offsets: &[f64],
        oversample: Oversample,
    ) -> Result<Self, String> {
        let front = Front::Channelized(ChannelizedDdc::with_oversample(
            input_rate,
            CHANNEL_RATE,
            offsets,
            CHANNEL_PASSBAND_HZ,
            oversample,
        )?);
        let backs = offsets.iter().map(|_| ChannelBack::new()).collect();
        let channel_bufs = offsets.iter().map(|_| Vec::new()).collect();
        Ok(Self { front, backs, channel_bufs })
    }

    /// Number of channels.
    pub fn num_channels(&self) -> usize {
        self.backs.len()
    }

    /// Which front end was built, for benches, logs and tests:
    /// `"channelized <bank geometry>"` or `"shared"`.
    pub fn describe_front(&self) -> String {
        match &self.front {
            Front::Channelized(c) => format!("channelized {}", c.describe()),
            Front::Shared(_) => "shared".to_string(),
            Front::FastConv(f) => format!("fastconv {}", f.describe()),
        }
    }

    /// Hold every channel's presence gate open, disabling the squelch.
    ///
    /// The gate is a CPU optimisation, not a decode decision, so it has to be
    /// possible to take it out of the path and compare. Note that per-chunk
    /// deframer interlocking will re-assert the hold each chunk but never
    /// clears it while this is set.
    pub fn hold_squelch_open(&mut self, hold: bool) {
        for b in &mut self.backs {
            b.hold = hold;
            b.demod.hold_squelch_open(hold);
        }
    }

    /// Enable or disable burst-buffered fixed-clock timing retry on CRC
    /// failures for every channel (default: enabled).
    pub fn set_timing_retry(&mut self, enable: bool) {
        for b in &mut self.backs {
            b.timing_retry = enable;
        }
    }

    /// Feed wideband IQ; returns the completed frames for channel `i` as
    /// `(i, frames)` for every channel that produced any.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<(usize, Vec<frame::AcarsFrame>)> {
        self.front.process(input, &mut self.channel_bufs);
        self.run_backs()
    }

    /// End of stream: decode what the front end still holds (the fast
    /// convolution's last partial block). Same output as [`Self::process`].
    pub fn finish(&mut self) -> Vec<(usize, Vec<frame::AcarsFrame>)> {
        let out = if self.front.flush(&mut self.channel_bufs) { self.run_backs() } else { Vec::new() };
        // Then the failures each deframer still holds back.
        let held: Vec<_> = self.backs.iter_mut().map(ChannelBack::finish).enumerate().collect();
        merge_by_channel(out, held)
    }

    fn run_backs(&mut self) -> Vec<(usize, Vec<frame::AcarsFrame>)> {
        let mut out = Vec::new();
        for (i, (back, buf)) in self.backs.iter_mut().zip(self.channel_bufs.iter()).enumerate() {
            let frames = back.process(buf);
            if !frames.is_empty() {
                out.push((i, frames));
            }
        }
        out
    }

    /// Smoothed envelope level (dBFS) for channel `i`.
    pub fn level_dbfs(&self, i: usize) -> f32 {
        self.backs[i].demod.level_dbfs()
    }

    /// Channel noise-floor estimate (dBFS) for channel `i`.
    pub fn noise_dbfs(&self, i: usize) -> f32 {
        self.backs[i].demod.noise_dbfs()
    }
}

/// Convert a decoded frame into the normalized message model.
pub fn to_message(
    f: &frame::AcarsFrame,
    frequency_hz: u64,
    level_dbfs: f32,
    noise_dbfs: f32,
    source: Provenance,
) -> Message {
    Message {
        mode: Mode::AcarsPoa,
        timestamp: Utc::now(),
        frequency_hz,
        // Per-burst noise floor + SNR from the demod's silence EMA (XM-1 /
        // ACARS-4.1); snr = rssi - noise.
        signal: SignalQuality {
            rssi_db: Some(level_dbfs),
            noise_db: Some(noise_dbfs),
            snr_db: Some(level_dbfs - noise_dbfs),
            ..Default::default()
        },
        decode: DecodeQuality {
            crc_ok: f.crc_ok,
            fec_corrected: Some(f.fixed_bits),
            errors: Some(f.parity_errors),
        },
        body: {
            let appdec = xng_acars::decode(&f.label, &f.text, f.downlink);
            // ACARS-3.2: xng-acars sets sublabel/MFI only for H1. Extend the
            // SAME libacars grammar to the other sublabel-bearing labels (H2,
            // …) locally, so those families surface `sublabel`/`mfi` too.
            // Falls back to the H1 values when xng-acars already produced them.
            let (sublabel, mfi) = match (&appdec.sublabel, &appdec.mfi) {
                (None, None) => match sublabel::extract(&f.label, &f.text, f.downlink) {
                    Some(s) => (s.sublabel, s.mfi),
                    None => (None, None),
                },
                _ => (appdec.sublabel.clone(), appdec.mfi.clone()),
            };
            // Carry the structured application decode plus any OOOI
            // (OUT/OFF/ON/IN gate/wheels times + depa/dsta/eta) extracted
            // from the text into the body's `app` JSON value (the existing
            // structured field). OOOI fields are merged at the top of the
            // object so they serialize like acarsdec's flat JSON
            // (depa/dsta/eta/gtout/gtin/wloff/wlin).
            let app = appdec.app_value(f.downlink);
            MessageBody::Acars(AcarsCore {
                mode: f.mode,
                tail: f.tail.clone(),
                label: f.label.clone(),
                sublabel,
                mfi,
                block_id: f.block_id,
                ack: f.ack,
                flight: f.flight.clone(),
                msg_num: f.msg_num.clone(),
                text: f.text.clone(),
                more_to_come: f.more_to_come,
                reassembled: false,
                assstat: None,
                app,
                link: None,
            })
        },
        raw: Some(f.raw.clone()),
        source,
    }
}

#[cfg(test)]
mod retry_copy_tests {
    use super::*;

    fn msg(text: &str) -> frame::AcarsFrame {
        frame::AcarsFrame {
            mode: '2',
            tail: Some("N471XG".into()),
            ack: None,
            label: "Q0".into(),
            block_id: Some('5'),
            downlink: true,
            msg_num: Some("M01A".into()),
            flight: Some("XG0042".into()),
            text: text.into(),
            more_to_come: false,
            crc_ok: true,
            parity_errors: 0,
            fixed_bits: 0,
            raw: Vec::new(),
        }
    }

    #[test]
    fn finish_results_stay_in_channel_order() {
        // The flush finished a frame on channel 1; the deframers then let go
        // of held failures on channels 0 and 1.
        let flushed = vec![(1, vec!["1a"])];
        let held = vec![(0, vec!["0x"]), (1, vec!["1x"]), (2, vec![])];
        assert_eq!(merge_by_channel(flushed, held), vec![(0, vec!["0x"]), (1, vec!["1a", "1x"])]);
    }

    #[test]
    fn an_older_lone_window_is_retried_before_newer_released_failures() {
        // A runaway shelf synced at 1,000; a failure behind it at 5,000.
        assert!(lone_window_first((1_000, 30_000), Some((5_000, 9_000))));
        // A newer window waits for the older released failures.
        assert!(!lone_window_first((9_000, 12_000), Some((5_000, 9_000))));
        assert!(lone_window_first((9_000, 12_000), None));
    }

    #[test]
    fn only_a_live_frame_synced_where_the_retry_recovered_it_is_a_copy() {
        let retry = (msg("HELLO"), 10_000);
        // The same block, a few bits off between the two timing paths.
        assert!(is_retry_copy(&retry, &msg("HELLO"), 10_000 + RETRY_SYNC_SLACK));
        assert!(is_retry_copy(&retry, &msg("HELLO"), 10_000 - RETRY_SYNC_SLACK));
        // The same message from a block synced elsewhere, even one that
        // starts before the recovered block ended, is its own transmission.
        assert!(!is_retry_copy(&retry, &msg("HELLO"), 10_000 + RETRY_SYNC_SLACK + 1));
        assert!(!is_retry_copy(&retry, &msg("HELLO"), 10_000 + 2_000));
        // A different message at the same sync isn't a copy either.
        assert!(!is_retry_copy(&retry, &msg("WORLD"), 10_000));
    }
}
