//! Keying envelopes at 1 kHz for the second-synchronous decoders.
//!
//! Every time station marks its seconds by switching something on or off at
//! the top of the second: the LF carrier level (WWVB, DCF77, MSF, JJY), the
//! HF carrier itself (RWM's A1 pulses), the 100 Hz subcarrier (WWV/WWVH time
//! code) or a 1000/1200 Hz audio tick (BPM, CHU, WWV, WWVH). [`Front`] turns
//! the channel IQ (at [`crate::CHANNEL_RATE`]) into one amplitude envelope per
//! source at [`ENV_RATE`] (1 sample per millisecond), which is all the
//! second sync, symbol slicer and clock check need.
//!
//! Plain DSP: boxcar decimation, RBJ biquads, magnitude. No external code.

use crate::audio::Biquad;
use num_complex::Complex;

/// Envelope sample rate: one sample per millisecond.
pub const ENV_RATE: f64 = 1_000.0;
/// Channel samples per envelope sample (12 kHz / 1 kHz).
pub const DECIM: usize = 12;

/// Which signal component carries a station's keying.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    /// Carrier amplitude, low-passed to about 60 Hz (LF stations, RWM).
    Carrier,
    /// The 100 Hz subcarrier in the AM audio (WWV/WWVH time code).
    Sub100,
    /// The 1000 Hz audio tick (WWV, BPM, CHU seconds pulses).
    Tick1000,
    /// The 1200 Hz audio tick (WWVH seconds pulses).
    Tick1200,
}

impl Source {
    pub const ALL: [Source; 4] = [
        Source::Carrier,
        Source::Sub100,
        Source::Tick1000,
        Source::Tick1200,
    ];

    fn index(self) -> usize {
        match self {
            Source::Carrier => 0,
            Source::Sub100 => 1,
            Source::Tick1000 => 2,
            Source::Tick1200 => 3,
        }
    }

    /// Delay, in milliseconds, from a step in the keyed component to where
    /// the second sync places that edge in this envelope (filter group delay
    /// plus rise). Measured on the synthetic waveforms (`front` and
    /// `stations_synth` tests) and
    /// subtracted from every detected edge, so clock offsets are referred to
    /// the on-air edge.
    pub fn latency_ms(self) -> f64 {
        match self {
            Source::Carrier => 3.5,
            Source::Sub100 => 22.7,
            Source::Tick1000 => 2.5,
            Source::Tick1200 => 2.5,
        }
    }
}

/// Envelope generator. Feed channel IQ, read 1 kHz envelopes.
pub struct Front {
    // Carrier path: 1 ms complex boxcar → complex biquad low-pass → |.|.
    acc_c: Complex<f32>,
    lp_re: Biquad,
    lp_im: Biquad,
    // Audio path: |x| with a slow DC tracker, then per-tone bandpass, square,
    // 1 ms boxcar, low-pass, sqrt.
    dc: f32,
    bp: [Biquad; 3],
    /// Second stage for the 100 Hz subcarrier (narrow, steep skirts).
    bp100b: Biquad,
    acc_p: [f32; 3],
    lp_p: [Biquad; 3],
    phase: usize,
    /// Envelope output per source (appended; the caller drains it).
    pub out: [Vec<f32>; 4],
    /// Which sources are wanted (others are skipped to save CPU).
    want: [bool; 4],
}

impl Front {
    pub fn new(sources: &[Source]) -> Self {
        let sr = crate::CHANNEL_RATE;
        let mut want = [false; 4];
        for s in sources {
            want[s.index()] = true;
        }
        Self {
            acc_c: Complex::new(0.0, 0.0),
            lp_re: Biquad::lowpass(60.0, 0.707, ENV_RATE),
            lp_im: Biquad::lowpass(60.0, 0.707, ENV_RATE),
            dc: 0.0,
            bp: [
                Biquad::bandpass(100.0, 5.0, sr),
                Biquad::bandpass(1_000.0, 5.0, sr),
                Biquad::bandpass(1_200.0, 6.0, sr),
            ],
            bp100b: Biquad::bandpass(100.0, 5.0, sr),
            acc_p: [0.0; 3],
            lp_p: [
                Biquad::lowpass(40.0, 0.707, ENV_RATE),
                Biquad::lowpass(150.0, 0.707, ENV_RATE),
                Biquad::lowpass(150.0, 0.707, ENV_RATE),
            ],
            phase: 0,
            out: Default::default(),
            want,
        }
    }

    pub fn wants(&self, s: Source) -> bool {
        self.want[s.index()]
    }

    /// Envelope samples produced so far for `s` (not yet drained).
    pub fn env(&self, s: Source) -> &[f32] {
        &self.out[s.index()]
    }

    pub fn drain(&mut self) {
        for o in &mut self.out {
            o.clear();
        }
    }

    pub fn process(&mut self, channel: &[Complex<f32>]) {
        let audio_wanted = self.want[1] || self.want[2] || self.want[3];
        for &x in channel {
            self.acc_c += x;
            if audio_wanted {
                // AM audio normalized by the slowly tracked carrier level,
                // so HF fading does not modulate the tone envelopes.
                let env = x.norm();
                self.dc += 0.001 * (env - self.dc);
                let a = if self.dc > 1e-9 {
                    env / self.dc - 1.0
                } else {
                    0.0
                };
                for k in 0..3 {
                    if self.want[k + 1] {
                        let mut y = self.bp[k].process(a);
                        if k == 0 {
                            y = self.bp100b.process(y);
                        }
                        self.acc_p[k] += y * y;
                    }
                }
            }
            self.phase += 1;
            if self.phase == DECIM {
                self.phase = 0;
                if self.want[0] {
                    let c = self.acc_c / DECIM as f32;
                    let re = self.lp_re.process(c.re);
                    let im = self.lp_im.process(c.im);
                    self.out[0].push((re * re + im * im).sqrt());
                }
                self.acc_c = Complex::new(0.0, 0.0);
                for k in 0..3 {
                    if self.want[k + 1] {
                        // Mean power over the millisecond, ×2 so a sine of
                        // amplitude A reads A.
                        let p = self.lp_p[k].process(2.0 * self.acc_p[k] / DECIM as f32);
                        self.out[k + 1].push(p.max(0.0).sqrt());
                        self.acc_p[k] = 0.0;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Index of the first sample at or above half of the final level.
    fn half_point(env: &[f32], from: usize) -> f64 {
        let hi = env[env.len() - 50..].iter().sum::<f32>() / 50.0;
        let lo = env[from - 50..from].iter().sum::<f32>() / 50.0;
        let mid = (hi + lo) / 2.0;
        for i in from..env.len() {
            if (env[i] - mid).signum() == (hi - mid).signum() && env[i - 1] != env[i] {
                // Linear interpolation between i-1 and i.
                let a = env[i - 1] - mid;
                let b = env[i] - mid;
                return (i - 1) as f64 + (a / (a - b)) as f64;
            }
        }
        f64::NAN
    }

    /// A carrier that steps from 0.2 to 1.0 at 500 ms: the envelope's half
    /// point lands `Carrier.latency_ms()` later (±0.5 ms).
    #[test]
    fn carrier_latency_matches_constant() {
        let sr = crate::CHANNEL_RATE;
        let n = (sr * 1.0) as usize;
        let step = (sr * 0.5) as usize;
        let iq: Vec<Complex<f32>> = (0..n)
            .map(|i| Complex::new(if i < step { 0.2 } else { 1.0 }, 0.0))
            .collect();
        let mut f = Front::new(&[Source::Carrier]);
        f.process(&iq);
        let hp = half_point(f.env(Source::Carrier), 500);
        let lat = hp - 500.0;
        assert!(
            (lat - Source::Carrier.latency_ms()).abs() < 0.6,
            "carrier latency {lat:.2} ms"
        );
    }

    /// A tone that switches on at 500 ms: check each audio source's latency.
    #[test]
    fn tone_latencies_match_constants() {
        let sr = crate::CHANNEL_RATE;
        for (src, hz) in [
            (Source::Sub100, 100.0),
            (Source::Tick1000, 1_000.0),
            (Source::Tick1200, 1_200.0),
        ] {
            let n = (sr * 1.0) as usize;
            let step = (sr * 0.5) as usize;
            let iq: Vec<Complex<f32>> = (0..n)
                .map(|i| {
                    let a = if i < step {
                        0.0
                    } else {
                        0.5 * (std::f64::consts::TAU * hz * (i - step) as f64 / sr).sin() as f32
                    };
                    Complex::new(1.0 + a, 0.0)
                })
                .collect();
            let mut f = Front::new(&[src]);
            f.process(&iq);
            let hp = half_point(f.env(src), 500);
            let lat = hp - 500.0;
            // The edge detector finds the steepest point of the rise, which
            // for the slow 100 Hz envelope sits ahead of the half point.
            let tol = if src == Source::Sub100 { 12.0 } else { 1.0 };
            assert!(
                (lat - src.latency_ms()).abs() < tol,
                "{src:?} latency {lat:.2} ms"
            );
        }
    }
}
