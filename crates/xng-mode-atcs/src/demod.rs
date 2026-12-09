//! ATCS binary-FSK demodulator (AAR Spec-200 data radio).
//!
//! Input: complex channel IQ at [`crate::CHANNEL_RATE`] (5 samples/bit at
//! 4800 bd). The ATCS RF link is plain NRZ 2-FSK: the higher tone is a 0
//! bit, the lower tone a 1 (S-5800). This module outputs tone levels
//! (`1` = higher tone); [`crate::radio`] handles the polarity, since a
//! scanner's discriminator audio may be inverted.
//!
//! Chain: per-sample frequency discriminator, a slicing threshold that
//! follows the carrier offset (a fast average while hunting for a frame
//! sync, the midpoint of the two tone levels inside a frame), per-bit
//! integrate-and-dump with zero-crossing timing recovery.

use crate::CHANNEL_RATE;
use num_complex::Complex;

/// ATCS link rate.
const BAUD: f64 = 4_800.0;
/// Samples per bit at [`CHANNEL_RATE`].
const SAMPLES_PER_BIT: usize = 5;
/// Timing loop gain (fraction of the phase error applied per zero crossing).
const TIMING_GAIN: f64 = 0.08;
/// Carrier-offset (discriminator DC) tracking factor per sample while
/// hunting for a frame sync: a plain average, right for any carrier error
/// once the 40 alternating bits that open a transmission have gone by,
/// even an error larger than the FSK deviation (1 ppm of tuner error is
/// 900 Hz in this band).
const FREQ_ALPHA_HUNT: f32 = 0.012;
/// Tone-level tracking factor per bit inside a frame. There the slicing
/// threshold is the midpoint between the tracked levels of the two tones,
/// so it does not lean toward whichever bit is more common. It has to be
/// this fast for scanner audio, whose AC coupling lets the baseline wander
/// with the data; slower values lose frames on the real recordings.
const LEVEL_ALPHA_FRAME: f32 = 0.12;
/// Bits of level history kept for the frame sync.
const SYNC_BITS: usize = 40;
/// Samples at each edge of a bit left out of the integrator.
const EDGE_SKIP: f64 = 1.0;
/// Channel power smoothing for the level estimate.
const LEVEL_ALPHA: f32 = 0.005;

/// Bit slicer shared by the IQ and FM-audio front ends: discriminator
/// samples at [`SAMPLES_PER_BIT`] per bit in, tone levels (NRZ bits) out.
/// Threshold tracking (see the constants above), zero-crossing timing
/// nudge and a per-bit integrate-and-dump.
pub struct BitSlicer {
    prev_disc: f32,
    /// Slicing threshold: midpoint of the two tone levels (carrier
    /// frequency offset).
    freq_offset: f32,
    /// Tracked discriminator level of the higher and the lower tone.
    tone: [f32; 2],
    /// Mean discriminator level and decision of the last bits (one frame
    /// sync's worth), newest at `recent_at - 1`.
    recent: [(f32, u8); SYNC_BITS],
    recent_at: usize,
    /// Samples integrated in the current bit.
    acc_n: u32,
    /// Bit-timing phase in samples; wraps at SAMPLES_PER_BIT.
    timing: f64,
    /// Discriminator integrator over the current bit window.
    acc: f32,
    /// Inside a frame (set by the caller from the frame decoder).
    in_frame: bool,
}

impl BitSlicer {
    pub fn new() -> Self {
        Self {
            prev_disc: 0.0,
            freq_offset: 0.0,
            tone: [0.0; 2],
            recent: [(0.0, 0); SYNC_BITS],
            recent_at: 0,
            acc_n: 0,
            timing: 0.0,
            acc: 0.0,
            in_frame: false,
        }
    }

    /// Tell the slicer whether the frame decoder is inside a frame, which
    /// picks the slow or the fast carrier-offset tracker.
    #[inline]
    pub fn set_in_frame(&mut self, in_frame: bool) {
        if in_frame && !self.in_frame {
            // The frame sync has just gone by: take each tone's level from
            // its bits. Unlike the running average, the midpoint does not
            // lean toward the commoner bit of the sync word.
            let mut sum = [0.0f32; 2];
            let mut n = [0u32; 2];
            for &(mean, level) in &self.recent {
                sum[level as usize] += mean;
                n[level as usize] += 1;
            }
            if n[0] > 0 && n[1] > 0 {
                self.tone = [sum[0] / n[0] as f32, sum[1] / n[1] as f32];
                self.freq_offset = 0.5 * (self.tone[0] + self.tone[1]);
            } else {
                self.tone = [self.freq_offset; 2];
            }
        }
        self.in_frame = in_frame;
    }

    /// Feed one discriminator sample; returns the tone level (`1` for a
    /// positive frequency, `0` for negative) when a bit completes.
    #[inline]
    pub fn push(&mut self, raw: f32) -> Option<u8> {
        if !self.in_frame {
            // Hunting: plain average, right for any carrier error once the
            // alternating bit sync has gone by.
            self.freq_offset += FREQ_ALPHA_HUNT * (raw - self.freq_offset);
        }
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
        if self.timing >= EDGE_SKIP && self.timing < SAMPLES_PER_BIT as f64 - EDGE_SKIP {
            self.acc += disc;
            self.acc_n += 1;
        }
        self.timing += 1.0;
        if self.timing >= SAMPLES_PER_BIT as f64 {
            self.timing -= SAMPLES_PER_BIT as f64;
            let level = (self.acc >= 0.0) as u8;
            let mean = self.acc / self.acc_n.max(1) as f32 + self.freq_offset;
            self.recent[self.recent_at] = (mean, level);
            self.recent_at = (self.recent_at + 1) % SYNC_BITS;
            if self.acc_n > 0 && self.in_frame {
                let alpha = LEVEL_ALPHA_FRAME;
                let t = &mut self.tone[level as usize];
                *t += alpha * (mean - *t);
                self.freq_offset = 0.5 * (self.tone[0] + self.tone[1]);
            }
            self.acc = 0.0;
            self.acc_n = 0;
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

    /// Feed one channel IQ sample; returns a tone level (`1` = positive
    /// discriminator = higher tone) when a bit completes.
    #[inline]
    pub fn push(&mut self, x: Complex<f32>) -> Option<u8> {
        self.level += LEVEL_ALPHA * (x.norm_sqr() - self.level);
        // Frequency discriminator: phase advance between consecutive
        // samples.
        let raw = (x * self.prev_sample.conj()).arg();
        self.prev_sample = x;
        self.slicer.push(raw)
    }

    /// Feed channel IQ; append tone levels to `levels`. Without a frame
    /// decoder in the loop the fast carrier-offset tracker stays on.
    pub fn process_levels(&mut self, input: &[Complex<f32>], levels: &mut Vec<u8>) {
        for &x in input {
            if let Some(level) = self.push(x) {
                levels.push(level);
            }
        }
    }

    /// See [`BitSlicer::set_in_frame`].
    #[inline]
    pub fn set_in_frame(&mut self, in_frame: bool) {
        self.slicer.set_in_frame(in_frame);
    }

    /// Smoothed channel power in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }
}

/// Half-width of the resampling kernel in input samples.
const SINC_HALF: usize = 12;

/// FM-discriminator audio front end (a scanner's discriminator tap, or a
/// recording of it): resamples to [`CHANNEL_RATE`] with a windowed-sinc
/// kernel and slices tone levels with the same [`BitSlicer`] as the IQ
/// path. The kernel cuts at the lower of the two Nyquist rates, so a
/// 48 kHz recording is band-limited and an 11 kHz one (little more than
/// two samples per bit) is interpolated without the droop a straight line
/// between samples would add.
pub struct AudioDemod {
    /// Input samples per output sample.
    step: f64,
    /// Kernel cutoff as a fraction of the input sample rate.
    cutoff: f64,
    /// Last `2 * SINC_HALF` input samples, oldest first.
    hist: std::collections::VecDeque<f32>,
    /// Position of the next output sample, in input samples after
    /// `hist[SINC_HALF - 1]`; an output is due while it is below 1.
    phase: f64,
    slicer: BitSlicer,
}

impl AudioDemod {
    pub fn new(audio_rate: f32) -> Self {
        let step = audio_rate as f64 / CHANNEL_RATE;
        Self {
            step,
            cutoff: 0.5f64.min(0.5 / step),
            hist: std::iter::repeat_n(0.0, 2 * SINC_HALF).collect(),
            phase: 0.0,
            slicer: BitSlicer::new(),
        }
    }

    /// Value of the band-limited signal `frac` input samples after
    /// `hist[SINC_HALF - 1]`.
    fn interpolate(&self, frac: f64) -> f32 {
        let half = SINC_HALF as f64;
        let mut acc = 0.0f64;
        for (i, &x) in self.hist.iter().enumerate() {
            let t = i as f64 - (half - 1.0) - frac;
            if t.abs() >= half {
                continue;
            }
            let a = 2.0 * std::f64::consts::PI * self.cutoff * t;
            let sinc = if a.abs() < 1e-9 { 1.0 } else { a.sin() / a };
            // Hann window over the kernel width.
            let w = 0.5 + 0.5 * (std::f64::consts::PI * t / half).cos();
            acc += x as f64 * 2.0 * self.cutoff * sinc * w;
        }
        acc as f32
    }

    /// Feed one audio sample; calls `on_level` for every tone level (NRZ
    /// bit) it completes. `on_level` returns whether the frame decoder is
    /// now inside a frame.
    pub fn push(&mut self, a: f32, mut on_level: impl FnMut(u8) -> bool) {
        self.hist.pop_front();
        self.hist.push_back(a);
        while self.phase < 1.0 {
            let v = self.interpolate(self.phase);
            if let Some(level) = self.slicer.push(v) {
                let in_frame = on_level(level);
                self.slicer.set_in_frame(in_frame);
            }
            self.phase += self.step;
        }
        self.phase -= 1.0;
    }

    /// Feed audio samples; append tone levels to `levels`, with no frame
    /// decoder in the loop.
    pub fn process(&mut self, audio: &[f32], levels: &mut Vec<u8>) {
        for &a in audio {
            self.push(a, |l| {
                levels.push(l);
                false
            });
        }
    }
}

impl Default for FskDemod {
    fn default() -> Self {
        Self::new()
    }
}
