//! FLEX with a bound on memory. xng's decoder keeps every sample it is given,
//! half a megabyte a second for each of two rates, so it is replaced every few
//! seconds. The new one starts on the last frame's worth of samples again, for
//! a frame that falls across the change; pages it has already given are
//! dropped.

use crate::modes::Iq;
use xng_mode_flex::{FlexChannelDecoder, FlexFrame, CHANNEL_RATE};

/// Samples a decoder gets before it is replaced: 8 s.
const LIFE: usize = 8 * CHANNEL_RATE as usize;
/// A frame lasts 1.875 s.
const OVERLAP: usize = 2 * CHANNEL_RATE as usize;

pub struct Flex {
    dec: FlexChannelDecoder,
    age: usize,
    last: Vec<Iq>,
    recent: Vec<FlexFrame>,
}

impl Flex {
    pub fn new() -> Result<Self, String> {
        Ok(Self { dec: FlexChannelDecoder::new_auto(CHANNEL_RATE, 0.0)?, age: 0, last: Vec::new(), recent: Vec::new() })
    }

    /// `iq` at xng's FLEX channel rate.
    pub fn process(&mut self, iq: &[Iq]) -> Vec<FlexFrame> {
        let mut out = self.dec.process(iq);
        self.age += iq.len();
        self.last.extend_from_slice(iq);
        let old = self.last.len().saturating_sub(OVERLAP);
        self.last.drain(..old);
        if self.age > LIFE {
            out.extend(self.dec.flush());
            if let Ok(dec) = FlexChannelDecoder::new_auto(CHANNEL_RATE, 0.0) {
                self.dec = dec;
                self.age = self.last.len();
                out.extend(self.dec.process(&self.last));
            }
        }
        // The same page in the same frame of the same cycle is one page.
        out.retain(|f| {
            let new = !self.recent.iter().any(|r| {
                (r.capcode, r.cycle, r.frame, r.kind, &r.text) == (f.capcode, f.cycle, f.frame, f.kind, &f.text)
            });
            if new {
                self.recent.push(f.clone());
            }
            new
        });
        let old = self.recent.len().saturating_sub(64);
        self.recent.drain(..old);
        out
    }

    pub fn level_dbfs(&self) -> f32 {
        self.dec.level_dbfs()
    }
}
