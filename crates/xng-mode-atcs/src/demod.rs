//! ATCS binary-FSK demodulator (AAR Spec-200 data radio).
//!
//! Input: complex channel IQ at [`crate::CHANNEL_RATE`] (5 samples/bit at
//! 4800 bd). The ATCS RF link is plain NRZ 2-FSK: the higher tone is a 0
//! bit, the lower tone a 1 (S-5800). This module outputs tone levels
//! (`1` = higher tone); [`crate::radio`] handles the polarity, since a
//! scanner's discriminator audio may be inverted.
//!
//! Chain: per-sample frequency discriminator, slow DC tracker (absorbs the
//! carrier offset), per-bit integrate-and-dump with zero-crossing timing
//! recovery. Same pattern as `xng-mode-ais::demod::GmskDemod`, retuned for
//! 4800 bd.

use crate::CHANNEL_RATE;
use num_complex::Complex;

/// ATCS link rate.
const BAUD: f64 = 4_800.0;
/// Samples per bit at [`CHANNEL_RATE`].
const SAMPLES_PER_BIT: usize = 5;
/// Timing loop gain (fraction of the phase error applied per zero crossing).
const TIMING_GAIN: f64 = 0.15;
/// Carrier-offset (discriminator DC) tracking factor. Slow enough not to
/// chase the data, fast enough to settle during the alternating-bit /
/// flag preamble that precedes every frame.
const FREQ_ALPHA: f32 = 0.002;
/// Channel power smoothing for the level estimate.
const LEVEL_ALPHA: f32 = 0.005;

/// Bit slicer shared by the IQ and FM-audio front ends: discriminator
/// samples at [`SAMPLES_PER_BIT`] per bit in, tone levels (NRZ bits) out.
/// Slow DC tracker (carrier offset), zero-crossing timing nudge and a
/// per-bit integrate-and-dump.
pub struct BitSlicer {
    prev_disc: f32,
    /// Discriminator DC estimate (carrier frequency offset / FSK midpoint).
    freq_offset: f32,
    /// Bit-timing phase in samples; wraps at SAMPLES_PER_BIT.
    timing: f64,
    /// Discriminator integrator over the current bit window.
    acc: f32,
}

impl BitSlicer {
    pub fn new() -> Self {
        Self {
            prev_disc: 0.0,
            freq_offset: 0.0,
            timing: 0.0,
            acc: 0.0,
        }
    }

    /// Feed one discriminator sample; returns the tone level (`1` for a
    /// positive frequency, `0` for negative) when a bit completes.
    #[inline]
    pub fn push(&mut self, raw: f32) -> Option<u8> {
        self.freq_offset += FREQ_ALPHA * (raw - self.freq_offset);
        let disc = raw - self.freq_offset;

        // Tone transitions cross zero at bit boundaries; nudge the timing
        // phase so crossings land on the boundary.
        if disc != 0.0 && self.prev_disc != 0.0 && (disc < 0.0) != (self.prev_disc < 0.0) {
            let spb = SAMPLES_PER_BIT as f64;
            let err = self.timing - (self.timing / spb).round() * spb;
            self.timing -= TIMING_GAIN * err;
        }
        self.prev_disc = disc;

        // Integrate the middle of the bit only: the edges carry the
        // neighbours' intersymbol interference on band-limited audio.
        if self.timing >= 0.5 && self.timing < SAMPLES_PER_BIT as f64 - 0.5 {
            self.acc += disc;
        }
        self.timing += 1.0;
        if self.timing >= SAMPLES_PER_BIT as f64 {
            self.timing -= SAMPLES_PER_BIT as f64;
            let level = (self.acc >= 0.0) as u8;
            self.acc = 0.0;
            Some(level)
        } else {
            None
        }
    }
}

impl Default for BitSlicer {
    fn default() -> Self {
        Self::new()
    }
}

/// 2-FSK discriminator demod producing tone levels (NRZ, as ATCS sends
/// them on air).
pub struct FskDemod {
    prev_sample: Complex<f32>,
    slicer: BitSlicer,
    /// Smoothed channel power.
    level: f32,
}

impl FskDemod {
    pub fn new() -> Self {
        assert_eq!(CHANNEL_RATE as usize, (BAUD as usize) * SAMPLES_PER_BIT);
        Self {
            prev_sample: Complex::new(0.0, 0.0),
            slicer: BitSlicer::new(),
            level: 0.0,
        }
    }

    /// Feed channel IQ; append tone levels to `levels` (`1` = positive
    /// discriminator = higher tone).
    pub fn process_levels(&mut self, input: &[Complex<f32>], levels: &mut Vec<u8>) {
        for &x in input {
            self.level += LEVEL_ALPHA * (x.norm_sqr() - self.level);
            // Frequency discriminator: phase advance between consecutive
            // samples.
            let raw = (x * self.prev_sample.conj()).arg();
            self.prev_sample = x;
            if let Some(level) = self.slicer.push(raw) {
                levels.push(level);
            }
        }
    }

    /// Smoothed channel power in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }
}

/// FM-discriminator audio front end (a scanner's discriminator tap, or a
/// recording of it): resamples to [`CHANNEL_RATE`] and slices tone levels
/// with the same [`BitSlicer`] as the IQ path. Band-limits first with a
/// one-pole low-pass at about the bit rate.
pub struct AudioDemod {
    step: f64,
    phase: f64,
    prev: f32,
    lp: f32,
    lp_a: f32,
    slicer: BitSlicer,
}

impl AudioDemod {
    pub fn new(audio_rate: f32) -> Self {
        let lp_a = 1.0 - (-2.0 * std::f32::consts::PI * 4_000.0 / audio_rate).exp();
        Self {
            step: audio_rate as f64 / CHANNEL_RATE,
            phase: 0.0,
            prev: 0.0,
            lp: 0.0,
            lp_a: lp_a.min(1.0),
            slicer: BitSlicer::new(),
        }
    }

    /// Feed audio samples; append tone levels (NRZ bits) to `levels`.
    pub fn process(&mut self, audio: &[f32], levels: &mut Vec<u8>) {
        for &a in audio {
            self.lp += self.lp_a * (a - self.lp);
            let cur = self.lp;
            // Linear-interpolated resampling to the channel rate.
            while self.phase < 1.0 {
                let v = self.prev + (cur - self.prev) * self.phase as f32;
                if let Some(level) = self.slicer.push(v) {
                    levels.push(level);
                }
                self.phase += self.step;
            }
            self.phase -= 1.0;
            self.prev = cur;
        }
    }
}

impl Default for FskDemod {
    fn default() -> Self {
        Self::new()
    }
}
