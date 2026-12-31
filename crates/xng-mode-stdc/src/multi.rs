//! Several STD-C carriers from one capture, through one shared front end.
//!
//! [`StdcChannelDecoder`] on its own runs a full-rate DDC per carrier, so N
//! carriers cost N full-rate convolutions: on the 98W plan (NCS + six LES
//! TDM carriers) the DDCs were about 88% of the STD-C decode time at 4 MS/s,
//! and three times that at a 12 MS/s capture shared with Aero. Here one
//! front end produces every carrier at the 12 kHz channel rate in a pass
//! whose cost does not grow with the carrier count, and each carrier's
//! [`StdcChannelDecoder`] takes its stream as is (no DDC of its own).
//!
//! The front end is overlap-save fast convolution ([`FastConvDdc`]): its own,
//! or, on a radio shared with other fast-convolution sessions (Aero, ACARS,
//! VDL2), the shared block transform ([`Self::new_on_plan`],
//! [`Self::process_spectrum`]), with the channelizer banks' filter (±2 kHz
//! at −6 dB). Its length costs only the shared forward transform a larger
//! block: each carrier's share is the same whatever the block size.
//! `XNG_FASTCONV=0` keeps the 2x polyphase bank.
//!
//! The back ends are about 1% of a core per carrier, so they run in turn; a
//! thread pool would cost more in wake-ups than it saves.

use num_complex::Complex;
use xng_dsp::{ChannelizedDdc, FastConvDdc, FastConvPlan, Oversample};

use crate::{packet::StdcPacket, StdcChannelDecoder, CHANNEL_PASSBAND_HZ, CHANNEL_RATE};

enum Front {
    FastConv(FastConvDdc),
    Channelized(ChannelizedDdc),
}

pub struct StdcMultiChannelDecoder {
    front: Front,
    backs: Vec<StdcChannelDecoder>,
    bufs: Vec<Vec<Complex<f32>>>,
}

impl StdcMultiChannelDecoder {
    /// What the front end must deliver: (rate, passband), 12 kHz carriers,
    /// ±2 kHz.
    pub const FASTCONV_USE: (f64, f64) = (CHANNEL_RATE, CHANNEL_PASSBAND_HZ);

    /// Standalone: `offsets` are each carrier centre relative to the capture
    /// centre (Hz).
    pub fn new(input_rate: f64, offsets: &[f64]) -> Result<Self, String> {
        let front = match xng_dsp::fastconv::enabled()
            .then(|| FastConvDdc::new(input_rate, Self::FASTCONV_USE.0, offsets, Self::FASTCONV_USE.1))
        {
            Some(Ok(f)) => Front::FastConv(f),
            _ => Front::Channelized(ChannelizedDdc::with_oversample(
                input_rate,
                CHANNEL_RATE,
                offsets,
                CHANNEL_PASSBAND_HZ,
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
            .map(|_| StdcChannelDecoder::new(CHANNEL_RATE, 0.0))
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

    /// One wideband block in; every carrier's packets out, in channel order
    /// (an empty vector for a carrier with nothing this block).
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<Vec<StdcPacket>> {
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
    pub fn process_spectrum(&mut self, index: u64, bins: &[Complex<f32>]) -> Result<Vec<Vec<StdcPacket>>, String> {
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
    pub fn finish(&mut self) -> Vec<Vec<StdcPacket>> {
        for b in &mut self.bufs {
            b.clear();
        }
        match &mut self.front {
            Front::FastConv(f) => f.flush(&mut self.bufs),
            Front::Channelized(_) => {}
        }
        let mut out = self.run_backs();
        for (packets, dec) in out.iter_mut().zip(&mut self.backs) {
            packets.extend(dec.finish());
        }
        out
    }

    fn run_backs(&mut self) -> Vec<Vec<StdcPacket>> {
        self.backs.iter_mut().zip(&self.bufs).map(|(dec, buf)| dec.process(buf)).collect()
    }

    pub fn level_dbfs(&self, k: usize) -> f32 {
        self.backs[k].level_dbfs()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_on_the_98w_plans() {
        let f = [1537.700, 1539.525, 1539.545, 1539.555, 1539.565, 1539.585, 1539.685];
        for (fs, c) in [(4e6, 1538.6925e6), (12e6, 1541.889e6)] {
            let offs: Vec<f64> = f.iter().map(|x| x * 1e6 - c).collect();
            let d = StdcMultiChannelDecoder::new(fs, &offs).unwrap();
            assert_eq!(d.num_channels(), f.len());
            assert!(d.fastconv().is_some(), "{}", d.describe_front());
        }
    }
}
