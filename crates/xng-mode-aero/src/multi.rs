//! Several L-band P-channels from one capture, through one shared front end.
//!
//! [`AeroChannelDecoder`] on its own runs two full-rate DDCs per channel (24
//! kHz for 600/1200 bps, 48 kHz for 10.5 kbps), so N channels cost 2N
//! full-rate convolutions: on a 17-channel 98W plan at 2 MS/s that was over
//! half the decode time. Here one front end produces every channel at the 48
//! kHz high-rate channel rate (±6.5 kHz, the 10.5 kbps chain's own passband)
//! in a pass whose cost does not grow with the channel count. Each channel's
//! [`AeroChannelDecoder`] then runs at 48 kHz with no offset: its 10.5 kbps
//! chain takes the stream as is, and its 600/1200 bps chains do only a cheap
//! 48 to 24 kHz step.
//!
//! The front end is overlap-save fast convolution ([`FastConvDdc`]): its own,
//! or, on a radio shared with other fast-convolution sessions (STD-C, ACARS,
//! VDL2), the shared block transform ([`Self::new_on_plan`],
//! [`Self::process_spectrum`]). `XNG_FASTCONV=0` keeps the 2x polyphase bank
//! ([`ChannelizedDdc`]), flat across a bin because Aero channels sit on a
//! 2.5/5 kHz raster wherever they fall.
//!
//! The per-channel back ends are independent, so they run in parallel on the
//! rayon pool; results come back in channel order, so the output does not
//! depend on scheduling.

use num_complex::Complex;
use rayon::prelude::*;
use xng_dsp::{ChannelizedDdc, FastConvDdc, FastConvPlan, Oversample};

use crate::{oqpsk, AeroChannelDecoder, AeroEvent};

/// Passband of the shared front end: the 10.5 kbps chain's (see
/// [`AeroChannelDecoder::new`]).
pub const SHARED_PASSBAND_HZ: f64 = 6_500.0;

/// Parallel jobs per input block for the per-channel back ends.
const JOBS_PER_BLOCK: usize = 4;

enum Front {
    FastConv(FastConvDdc),
    Channelized(ChannelizedDdc),
}

pub struct AeroMultiChannelDecoder {
    front: Front,
    backs: Vec<AeroChannelDecoder>,
    bufs: Vec<Vec<Complex<f32>>>,
}

impl AeroMultiChannelDecoder {
    /// What the front end must deliver: 48 kHz channels, ±6.5 kHz, with
    /// the channelizer banks' filter (the demods were tuned behind it).
    pub const FASTCONV_USE: (f64, f64) = (oqpsk::CHANNEL_RATE_HR, SHARED_PASSBAND_HZ);

    /// Standalone: `offsets` are each channel centre relative to the capture
    /// centre (Hz).
    pub fn new(input_rate: f64, offsets: &[f64]) -> Result<Self, String> {
        let front = match xng_dsp::fastconv::enabled()
            .then(|| FastConvDdc::new(input_rate, Self::FASTCONV_USE.0, offsets, Self::FASTCONV_USE.1))
        {
            Some(Ok(f)) => Front::FastConv(f),
            _ => Front::Channelized(ChannelizedDdc::with_oversample(
                input_rate,
                oqpsk::CHANNEL_RATE_HR,
                offsets,
                SHARED_PASSBAND_HZ,
                Oversample::Twice,
            )?),
        };
        Self::with_front(front, offsets.len())
    }

    /// On a block geometry shared with other sessions on the radio: feed it
    /// with [`Self::process_spectrum`].
    pub fn new_on_plan(plan: FastConvPlan, offsets: &[f64]) -> Result<Self, String> {
        Self::with_front(Front::FastConv(FastConvDdc::with_plan(plan, Self::FASTCONV_USE.0, offsets, Self::FASTCONV_USE.1)?), offsets.len())
    }

    fn with_front(front: Front, n: usize) -> Result<Self, String> {
        let backs = (0..n)
            .map(|_| AeroChannelDecoder::new(oqpsk::CHANNEL_RATE_HR, 0.0))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { front, backs, bufs: vec![Vec::new(); n] })
    }

    pub fn num_channels(&self) -> usize {
        self.backs.len()
    }

    /// The fast-convolution front end, if that is what this decoder has.
    pub fn fastconv(&self) -> Option<&FastConvDdc> {
        match &self.front {
            Front::FastConv(f) => Some(f),
            Front::Channelized(_) => None,
        }
    }

    /// Front-end geometry, for the log.
    pub fn describe_front(&self) -> String {
        match &self.front {
            Front::FastConv(f) => format!("fastconv {}", f.describe()),
            Front::Channelized(c) => format!("polyphase {}", c.describe()),
        }
    }

    /// One wideband block in; every channel's events out, in channel order
    /// (an empty vector for a channel with nothing this block).
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<Vec<AeroEvent>> {
        for b in &mut self.bufs {
            b.clear();
        }
        match &mut self.front {
            Front::FastConv(f) => f.process(input, &mut self.bufs),
            Front::Channelized(c) => c.process(input, &mut self.bufs),
        }
        self.run_backs()
    }

    /// One shared block's transform in (see [`FastConvDdc::process_bins`]):
    /// block `index` of the stream and its [`FastConvDdc::transform`].
    /// Errors when the front end isn't a fast convolution.
    pub fn process_spectrum(&mut self, index: u64, bins: &[Complex<f32>]) -> Result<Vec<Vec<AeroEvent>>, String> {
        let Front::FastConv(f) = &mut self.front else {
            return Err("process_spectrum needs a fast-convolution front end".into());
        };
        f.process_bins(index, bins, &mut self.bufs);
        Ok(self.run_backs())
    }

    /// End of stream: a standalone fast-convolution front end still holds
    /// the last partial block and its filter delay; push them through. One
    /// entry per channel, as [`Self::process`]. The polyphase bank's tail
    /// is a filter delay, as for a single-channel DDC, and a front end fed
    /// shared spectra holds nothing (the shared blocks are padded at the
    /// end for every session).
    pub fn finish(&mut self) -> Vec<Vec<AeroEvent>> {
        for b in &mut self.bufs {
            b.clear();
        }
        match &mut self.front {
            Front::FastConv(f) => f.flush(&mut self.bufs),
            Front::Channelized(_) => {}
        }
        self.run_backs()
    }

    fn run_backs(&mut self) -> Vec<Vec<AeroEvent>> {
        // A few jobs per block, not one per channel: each job wakes a pool
        // thread, and on a 33 ms block the wake-ups of an all-cores pool cost
        // more CPU than the decode they spread (8 threads: +30% CPU for 17
        // channels).
        let per_job = self.backs.len().div_ceil(JOBS_PER_BLOCK).max(1);
        self.backs
            .par_iter_mut()
            .zip(self.bufs.par_iter())
            .with_min_len(per_job)
            .map(|(dec, buf)| dec.process(buf))
            .collect()
    }

    pub fn level_dbfs(&self, k: usize) -> f32 {
        self.backs[k].level_dbfs()
    }
}
