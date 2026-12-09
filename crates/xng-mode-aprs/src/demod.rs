//! APRS / AX.25 demodulator: narrowband FM -> Bell 202 AFSK1200 -> NRZI bits.
//!
//! On air, VHF APRS (144.39 MHz in NA, 144.800 in EU) is **Bell 202 AFSK**
//! carried in **narrowband FM**: a 1200 Hz tone ("mark") and a 2200 Hz tone
//! ("space") keyed at 1200 baud, frequency-modulated onto the RF carrier.
//!
//! Demod chain:
//!
//! 1. **FM discriminator**: `arg(x · conj(x_prev))` over the channelized IQ
//!    recovers the instantaneous audio (the AFSK tone) as a real signal.
//! 2. **Multi-slicer AFSK demodulator** ([`crate::afsk`]): band-pass, mark
//!    and space tone amplitudes, per-tone AGC, several slicers (mark/space
//!    balances and bit clocks), HDLC deframing and repair of frames with a
//!    few weak bits.
//!
//! Clean-room; no GPL decoder code copied. Validated with the synthetic
//! modulate->AWGN->demod tests and scored on real audio (the WA8LMF TNC test
//! CD) in docs/notes/APRS.md.

use crate::afsk::AfskAudioDemod;
use crate::CHANNEL_RATE;
use num_complex::Complex;

/// AFSK baud rate (Bell 202).
pub const BAUD: f64 = 1200.0;
/// Mark tone, Hz.
pub const MARK_HZ: f64 = 1200.0;
/// Space tone, Hz.
pub const SPACE_HZ: f64 = 2200.0;

/// Channel power smoothing for the level estimate.
const LEVEL_ALPHA: f32 = 0.002;

/// Streaming AFSK1200 demodulator for one APRS channel: an FM discriminator
/// in front of the multi-slicer audio demodulator
/// ([`crate::afsk::AfskAudioDemod`]), which band-passes the audio, measures
/// the mark and space tones, slices them at several balances with their own
/// bit clocks, deframes HDLC and repairs frames with a few weak bits.
pub struct AfskDemod {
    prev_iq: Complex<f32>,
    level: f32,
    audio: Vec<f32>,
    core: AfskAudioDemod,
}

impl Default for AfskDemod {
    fn default() -> Self {
        Self::new()
    }
}

impl AfskDemod {
    /// Build a demod for the fixed [`CHANNEL_RATE`] / 1200 Bd AFSK signal.
    pub fn new() -> Self {
        Self {
            prev_iq: Complex::new(0.0, 0.0),
            level: 0.0,
            audio: Vec::new(),
            core: AfskAudioDemod::new(CHANNEL_RATE as f32),
        }
    }

    /// Enable or disable bit repair (on by default).
    pub fn set_repair(&mut self, on: bool) {
        self.core.set_repair(on);
    }

    /// Feed channel IQ; return completed AX.25 frames (octets incl. a good
    /// FCS).
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<Vec<u8>> {
        self.audio.clear();
        for &x in input {
            self.level += LEVEL_ALPHA * (x.norm_sqr() - self.level);
            let d = x * self.prev_iq.conj();
            self.prev_iq = x;
            self.audio.push(d.arg());
        }
        self.core.process(&self.audio)
    }

    /// Smoothed channel power in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_per_bit_is_clean() {
        // CHANNEL_RATE must be an integer multiple of the baud rate.
        let spb = CHANNEL_RATE / BAUD;
        assert!(spb >= 4.0, "need >=4 samples/bit, got {spb}");
    }

    #[test]
    fn tones_are_bell_202() {
        assert_eq!(MARK_HZ, 1200.0);
        assert_eq!(SPACE_HZ, 2200.0);
    }
}
