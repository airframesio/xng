//! RS41 radiosondes only. xng tries sixteen sonde types on every channel at
//! once, which takes more than two of the chip's cores; the RS41 is by far the
//! most flown, so it is the one this decodes.

use crate::modes::Iq;
use std::time::Instant;
use xng_mode_sonde::{soft, softdec, Decoded, Rs41Session};

pub struct Rs41 {
    demod: soft::Rs41SoftDemod,
    decoder: softdec::SoftDecoder,
    session: Rs41Session,
    started: Instant,
    frames: Vec<soft::SoftFrame>,
}

impl Default for Rs41 {
    fn default() -> Self {
        Self {
            demod: soft::Rs41SoftDemod::new(),
            decoder: softdec::SoftDecoder::new(),
            session: Rs41Session::new(),
            started: Instant::now(),
            frames: Vec::new(),
        }
    }
}

impl Rs41 {
    /// `iq` at xng's sonde channel rate.
    pub fn process(&mut self, iq: &[Iq]) -> Vec<Decoded> {
        self.demod.process(iq, &mut self.frames);
        let now = self.started.elapsed().as_secs_f64();
        let mut out = Vec::new();
        for f in self.frames.drain(..) {
            if let Some(mut d) = self.decoder.decode(&f) {
                if self.session.enrich(&mut d.frame, now) {
                    out.push(d);
                }
            }
        }
        out
    }

    pub fn level_dbfs(&self) -> f32 {
        self.demod.level_dbfs()
    }
}
