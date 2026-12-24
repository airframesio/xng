//! Digital downconverter: extract one narrowband channel from a wideband
//! capture (NCO mix to baseband + decimating anti-alias FIR, split into two
//! stages when the decimation factor is large).

use crate::fir::{lowpass_taps, Fir};
use crate::nco::Nco;
use crate::resample::Resampler;
use crate::IqSample;

/// Required stopband attenuation drives taps ≈ 5.5 / normalized transition
/// width for the 4-term Blackman-Harris design.
const TAPS_PER_TRANSITION: f64 = 5.5;
const MAX_TAPS: usize = 8192;

/// Largest decimation given to the sharp final stage.
const LAST_STAGE_MAX: usize = 16;

/// Split a large decimation into two stages: a cheap coarse stage and a sharp
/// final stage at the low rate. One without a small factor stays whole.
pub(crate) fn split_decimation(decim: usize) -> Vec<usize> {
    if decim <= LAST_STAGE_MAX {
        return vec![decim];
    }
    match (2..=LAST_STAGE_MAX).rev().find(|d| decim.is_multiple_of(*d)) {
        Some(last) => vec![decim / last, last],
        None => vec![decim],
    }
}

/// The FIR stages decimating `input_rate` by `decim` with ±`passband_hz` kept:
/// each one's cutoff (relative to its input rate), taps and decimation. Errors
/// when a stage can't have the passband or needs more than [`MAX_TAPS`].
///
/// The last stage stops what would alias at its own output rate, or at
/// `final_rate` when that is given: the rate a resampler goes down to.
fn plan_stages(
    input_rate: f64,
    decim: usize,
    passband_hz: f64,
    final_rate: Option<f64>,
) -> Result<Vec<(f64, usize, usize)>, String> {
    let factors = split_decimation(decim);
    let mut stages = Vec::new();
    let mut rate = input_rate;
    let last = factors.len() - 1;
    for (i, &d) in factors.iter().enumerate() {
        let out = rate / d as f64;
        // Anti-alias: pass `passband_hz`, stop where aliases would fold
        // back into the passband (out - passband).
        let alias_rate = if i == last { final_rate.unwrap_or(out) } else { out };
        let transition = alias_rate - 2.0 * passband_hz;
        if transition <= 0.0 {
            return Err(format!("stage output rate {alias_rate} too low for ±{passband_hz} Hz passband"));
        }
        let mut ntaps = ((TAPS_PER_TRANSITION * rate / transition).ceil() as usize | 1).max(9);
        // Extreme-ratio (very narrow) final stages must also be sharp enough
        // to *realize* the narrow `passband_hz` cutoff: with only the
        // anti-alias tap count, a tiny passband/rate cutoff falls inside the
        // filter's own transition roll-off and the signal is attenuated —
        // NAVTEX (rate/passband ≈ 19) and DSC (≈ 16) decoded 0 frames through
        // the DDC for exactly this reason. Sizing the final stage so its
        // transition ≤ passband keeps [0, passband] flat. Gated to
        // out ≥ 12·passband so it touches ONLY those degenerate modes; every
        // already-validated mode (HFDL ≈8, AIS ≈6, Aero ≈9.6, …) keeps its
        // exact current filter and channel selectivity. Cheap at the low
        // final rate; coarse stages are untouched.
        if i == last && out >= 12.0 * passband_hz {
            let sharp = ((TAPS_PER_TRANSITION * rate / passband_hz).ceil() as usize | 1).max(9);
            ntaps = ntaps.max(sharp);
        }
        if ntaps > MAX_TAPS {
            return Err(format!(
                "decimation {decim} needs a {ntaps}-tap filter, more than the {MAX_TAPS} allowed; \
                 use a lower sample rate"
            ));
        }
        stages.push((passband_hz / rate, ntaps, d));
        rate = out;
    }
    Ok(stages)
}

pub struct Ddc {
    nco: Nco,
    stages: Vec<Fir>,
    /// Present when the capture rate is not an integer multiple of the output
    /// rate, or that multiple needs too long a filter: the FIR stages decimate
    /// to just above the output rate and this corrects the leftover fraction
    /// to land exactly on it.
    resampler: Option<Resampler>,
    /// Mixed copy of the input (the caller's buffer is left untouched so
    /// several channels can share one capture block).
    scratch: Vec<IqSample>,
    /// Intermediate buffer between stages (reused across calls).
    inter: Vec<IqSample>,
    /// FIR-stage output, fed to the resampler (reused across calls).
    decimated: Vec<IqSample>,
}

impl Ddc {
    /// * `input_rate` / `output_rate` — any ratio ≥ 1. A non-integer ratio is
    ///   handled by decimating to just above `output_rate` and resampling the
    ///   leftover fraction, so any SDR sample rate feeds any channel rate.
    /// * `freq_offset_hz` — channel center relative to the capture center.
    /// * `passband_hz` — one-sided width of the signal to preserve.
    pub fn new(
        input_rate: f64,
        output_rate: f64,
        freq_offset_hz: f64,
        passband_hz: f64,
    ) -> Result<Self, String> {
        let ratio = input_rate / output_rate;
        // Integer-decimate by the floor of the ratio (never below the output
        // rate), then resample the remainder. An exact integer ratio leaves no
        // remainder and skips the resampler entirely, unless it can't be used
        // (below).
        let decim = ratio.floor() as usize;
        if decim == 0 {
            return Err(format!(
                "input rate {input_rate} is below output rate {output_rate}"
            ));
        }
        if output_rate < 2.0 * passband_hz {
            return Err(format!(
                "output rate {output_rate} cannot carry a ±{passband_hz} Hz passband"
            ));
        }
        // Some decimations need a stage with more taps than allowed: one with
        // no factor for the final stage (1333 = 31·43, 32 MS/s to 24 kHz), or
        // one that leaves the coarse stage too much (2666 = 2·1333). Take the
        // next one down that fits, and let the resampler make up the larger
        // remainder: its aliases have to be filtered out before it, too. A
        // multiple of 16 is never far.
        let (decim, stages) = plan_stages(input_rate, decim, passband_hz, None)
            .map(|s| (decim, s))
            .or_else(|e| {
                (decim.saturating_sub(LAST_STAGE_MAX).max(1)..decim)
                    .rev()
                    .find_map(|d| Some((d, plan_stages(input_rate, d, passband_hz, Some(output_rate)).ok()?)))
                    .ok_or(e)
            })
            .map_err(|e| format!("{output_rate} S/s from {input_rate} S/s: {e}"))?;
        let stages = stages
            .into_iter()
            .map(|(cutoff, ntaps, d)| Fir::with_decimation(lowpass_taps(cutoff, ntaps), d))
            .collect();
        // Rate after integer decimation; equals output_rate when that was the
        // whole ratio.
        let inter_rate = input_rate / decim as f64;
        let resampler = if (inter_rate - output_rate).abs() > 1e-6 {
            Some(Resampler::new(inter_rate, output_rate))
        } else {
            None
        };

        Ok(Self {
            nco: Nco::new(freq_offset_hz, input_rate),
            stages,
            resampler,
            scratch: Vec::new(),
            inter: Vec::new(),
            decimated: Vec::new(),
        })
    }

    /// The FIR cascade as one filter at the input rate plus its total
    /// decimation, for callers that fold the mix into the taps
    /// (a frequency-translating FIR). By the noble identity, filtering with
    /// h1 then decimating by d1 then filtering with h2 equals filtering with
    /// h1 * (h2 upsampled by d1) then decimating by d1·d2; output `j` sees
    /// the input up to sample `(j + 1)·decim - 1`, as the cascade does.
    /// `None` when a fractional resampler follows the stages, which an integer
    /// ratio that needs too long a filter has too.
    pub fn single_stage_equivalent(&self) -> Option<(Vec<f32>, usize)> {
        if self.resampler.is_some() {
            return None;
        }
        let mut h: Vec<f64> = vec![1.0];
        let mut step = 1usize;
        for st in &self.stages {
            let t = st.taps();
            let mut out = vec![0.0f64; h.len() + (t.len() - 1) * step];
            for (i, &a) in h.iter().enumerate() {
                for (k, &b) in t.iter().enumerate() {
                    out[i + k * step] += a * b as f64;
                }
            }
            h = out;
            step *= st.decimation();
        }
        Some((h.into_iter().map(|v| v as f32).collect(), step))
    }

    /// Mix + filter + decimate `input` (resampling to the exact output rate
    /// when needed), appending baseband output to `out`.
    pub fn process(&mut self, input: &[IqSample], out: &mut Vec<IqSample>) {
        self.scratch.clear();
        self.scratch.extend_from_slice(input);
        self.nco.mix(&mut self.scratch);

        // Integer-decimate through the FIR stage(s). With no resampler the
        // output rate is already exact, so write straight to `out`.
        let sink = if self.resampler.is_some() {
            self.decimated.clear();
            &mut self.decimated
        } else {
            &mut *out
        };
        match self.stages.len() {
            1 => self.stages[0].process(&self.scratch, sink),
            _ => {
                // Two stages is the max produced by `new`.
                self.inter.clear();
                let (first, rest) = self.stages.split_at_mut(1);
                first[0].process(&self.scratch, &mut self.inter);
                rest[0].process(&self.inter, sink);
            }
        }

        if let Some(rs) = &mut self.resampler {
            rs.process(&self.decimated, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn tone(freq: f64, fs: f64, n: usize) -> Vec<IqSample> {
        (0..n)
            .map(|i| {
                let ph = TAU * freq * i as f64 / fs;
                IqSample::new(ph.cos() as f32, ph.sin() as f32)
            })
            .collect()
    }

    #[test]
    fn passes_channel_rejects_neighbor() {
        let fs = 2_400_000.0;
        let out_rate = 24_000.0;
        let offset = 25_000.0;

        // In-channel tone: offset + 1 kHz → should appear at 1 kHz, near unit gain
        let mut ddc = Ddc::new(fs, out_rate, offset, 5_000.0).unwrap();
        let input = tone(offset + 1_000.0, fs, 240_000);
        let mut out = Vec::new();
        ddc.process(&input, &mut out);
        let settled = &out[out.len() / 2..];
        let amp = settled.iter().map(|s| s.norm()).sum::<f32>() / settled.len() as f32;
        assert!((amp - 1.0).abs() < 0.05, "in-channel gain should be ~1, got {amp}");

        // Adjacent channel (+25 kHz away): must be strongly rejected
        let mut ddc = Ddc::new(fs, out_rate, offset, 5_000.0).unwrap();
        let input = tone(offset + 25_000.0, fs, 240_000);
        let mut out = Vec::new();
        ddc.process(&input, &mut out);
        let settled = &out[out.len() / 2..];
        let amp = settled.iter().map(|s| s.norm()).sum::<f32>() / settled.len() as f32;
        assert!(amp < 0.01, "adjacent channel should be rejected, got {amp}");
    }

    /// 32 MS/s to 24 kHz decimates by 1333 = 31·43, too long a filter for one
    /// stage; it has to land on 24 kHz all the same, with the channel intact.
    #[test]
    fn a_decimation_that_does_not_split_takes_a_neighbour_that_does() {
        let (fs, out_rate, offset) = (32e6, 24_000.0, 3_025_000.0);
        assert!(plan_stages(fs, 1333, 5_000.0, None).is_err());
        let gain = |f: f64| {
            let mut ddc = Ddc::new(fs, out_rate, offset, 5_000.0).unwrap();
            let mut out = Vec::new();
            ddc.process(&tone(offset + f, fs, 1_600_000), &mut out);
            assert!((out.len() as i64 - 1_200).abs() <= 4, "got {} samples", out.len());
            let settled = &out[out.len() / 2..];
            // The tone comes out at `f`, not at the rate before resampling.
            let turn = settled.windows(2).map(|w| w[1] * w[0].conj()).sum::<IqSample>().arg() as f64;
            (settled.iter().map(|s| s.norm()).sum::<f32>() / settled.len() as f32, turn / TAU * out_rate)
        };
        let (amp, freq) = gain(1_000.0);
        assert!((amp - 1.0).abs() < 0.05 && (freq - 1_000.0).abs() < 1.0, "gain {amp} at {freq} Hz");
        assert!(gain(25_000.0).0 < 0.01, "adjacent channel");
    }

    /// Stepping a small decimation down leaves the resampler a lot to do, so
    /// the filter must stop what aliases there: a tone just past the output's
    /// own Nyquist stays out, and where no filter can do that, it is an error.
    #[test]
    fn a_stepped_down_decimation_still_stops_the_resamplers_aliases() {
        assert!(Ddc::new(48_000.0, 24_000.0, 0.0, 11_999.0).is_err());
        // 127 is prime and too long as one stage; 126 leaves 24.19 kHz.
        let (fs, out_rate, pb) = (127.0 * 24_000.0, 24_000.0, 11_000.0);
        let mut ddc = Ddc::new(fs, out_rate, 0.0, pb).unwrap();
        assert!(ddc.resampler.is_some());
        for (f, want) in [(13_050.0, 0.0), (-13_050.0, 0.0), (1_000.0, 1.0)] {
            let mut out = Vec::new();
            ddc.process(&tone(f, fs, 1_524_000), &mut out);
            let settled = &out[out.len() / 2..];
            let amp = settled.iter().map(|s| s.norm()).sum::<f32>() / settled.len() as f32;
            assert!((amp - want).abs() < 0.01, "{f} Hz comes out at {amp}");
        }
    }

    /// Too large a ratio for the narrow passband, whatever the decimation: the
    /// error says what helps.
    #[test]
    fn a_ratio_no_decimation_fits_asks_for_a_lower_rate() {
        let e = Ddc::new(122.88e6, 4_800.0, 0.0, 250.0).err().expect("too many taps");
        assert!(e.contains("lower sample rate") && e.contains("decimation 25600 "), "{e}");
    }

    /// Where the plain decimation works, split (416 = 26·16) or not (41),
    /// nothing changes.
    #[test]
    fn other_decimations_keep_their_stages() {
        // (input rate, output rate, passband, taps and decimation per stage),
        // as in 0.45.0: written out, so that a changed plan shows.
        type Case = (f64, f64, f64, &'static [(usize, usize)]);
        let cases: &[Case] = &[
            (2.4e6, 24000.0, 5000.0, &[(59, 10), (95, 10)]),
            (10e6, 24000.0, 5000.0, &[(147, 26), (151, 16)]),
            (10e6, 100_000.0, 8500.0, &[(57, 10), (67, 10)]),
            (20e6, 12000.0, 2000.0, &[(671, 119), (117, 14)]),
            (2.048e6, 24000.0, 5000.0, &[(103, 17), (49, 5)]),
            (2e6, 48000.0, 6500.0, &[(309, 41)]),
            (12e6, 12000.0, 2000.0, &[(569, 100), (83, 10)]),
        ];
        for &(fs, out, pb, want) in cases {
            let ddc = Ddc::new(fs, out, 0.0, pb).unwrap();
            let got: Vec<(usize, usize)> = ddc.stages.iter().map(|f| (f.taps().len(), f.decimation())).collect();
            assert_eq!(got, want, "{fs} to {out}");
            let decim: usize = want.iter().map(|s| s.1).product();
            assert_eq!(ddc.resampler.is_some(), (fs / decim as f64 - out).abs() > 1e-6, "{fs} to {out}");
        }
    }

    #[test]
    fn output_rate_correct() {
        let mut ddc = Ddc::new(2_400_000.0, 24_000.0, 0.0, 5_000.0).unwrap();
        let input = vec![IqSample::new(0.0, 0.0); 240_000];
        let mut out = Vec::new();
        ddc.process(&input, &mut out);
        assert_eq!(out.len(), 2_400);
    }

    #[test]
    fn resamples_non_integer_ratio() {
        // 2.048 MS/s is not an integer multiple of 24 kHz (ratio 85.33): the
        // DDC now decimates by 85 and resamples the remainder to land exactly
        // on 24 kHz, instead of rejecting the rate.
        let fs = 2_048_000.0;
        let out_rate = 24_000.0;
        let mut ddc = Ddc::new(fs, out_rate, 0.0, 5_000.0).unwrap();
        let input = vec![IqSample::new(0.0, 0.0); 2_048_000];
        let mut out = Vec::new();
        ddc.process(&input, &mut out);
        // ~1 s of capture → ~24000 output samples (within edge effects).
        assert!((out.len() as i64 - 24_000).abs() <= 4, "got {}", out.len());
    }

    #[test]
    fn resamples_in_channel_tone_at_non_integer_ratio() {
        // Airspy R2 case: extract a 24 kHz ACARS channel from 2.5 MS/s, which
        // 24 kHz does not divide. The in-channel tone must survive at unit
        // gain; an adjacent channel must still be rejected.
        let fs = 2_500_000.0;
        let out_rate = 24_000.0;
        let offset = 50_000.0;

        let mut ddc = Ddc::new(fs, out_rate, offset, 5_000.0).unwrap();
        let input = tone(offset + 1_000.0, fs, 2_500_000);
        let mut out = Vec::new();
        ddc.process(&input, &mut out);
        let settled = &out[out.len() / 2..];
        let amp = settled.iter().map(|s| s.norm()).sum::<f32>() / settled.len() as f32;
        assert!((amp - 1.0).abs() < 0.05, "in-channel gain should be ~1, got {amp}");

        let mut ddc = Ddc::new(fs, out_rate, offset, 5_000.0).unwrap();
        let input = tone(offset + 50_000.0, fs, 2_500_000);
        let mut out = Vec::new();
        ddc.process(&input, &mut out);
        let settled = &out[out.len() / 2..];
        let amp = settled.iter().map(|s| s.norm()).sum::<f32>() / settled.len() as f32;
        assert!(amp < 0.02, "adjacent channel should be rejected, got {amp}");
    }
}
