//! Finding DroneID-shaped signals in a capture wider than one channel.
//!
//! A burst is a flat 9 MHz block of spectrum lasting 0.6 ms. This looks at
//! short spectra of the capture, keeps the ones where a 9 MHz window holds
//! clearly more power than the rest, and reports where those windows sit,
//! so a recording of unknown tuning can still be decoded.

use crate::ofdm::{C32, HALF_BANDWIDTH_HZ};
use rustfft::FftPlanner;

const FFT: usize = 1024;

/// Offsets (Hz from the capture center) at which 9 MHz-wide bursts were
/// seen, most frequent first, at most `max` of them. The estimate is good
/// to a few tens of kHz, inside the decoder's carrier-offset search range.
pub fn find_offsets(iq: &[C32], sample_rate: f64, max: usize) -> Vec<f64> {
    let bin_hz = sample_rate / FFT as f64;
    let width = ((2.0 * HALF_BANDWIDTH_HZ) / bin_hz).round() as usize;
    if width + 8 >= FFT || iq.len() < FFT {
        return Vec::new();
    }
    let fft = FftPlanner::<f32>::new().plan_fft_forward(FFT);
    // Votes per spectrum bin for "a burst is centered here".
    let mut votes = vec![0f32; FFT];
    let mut buf = vec![C32::new(0.0, 0.0); FFT];
    let mut psd = vec![0f32; FFT];
    for frame in iq.chunks_exact(FFT) {
        buf.copy_from_slice(frame);
        fft.process(&mut buf);
        // Reorder to ascending frequency.
        for (i, p) in psd.iter_mut().enumerate() {
            *p = buf[(i + FFT / 2) % FFT].norm_sqr();
        }
        let total: f32 = psd.iter().sum();
        let mut win: f32 = psd[..width].iter().sum();
        let (mut best, mut at) = (win, 0);
        for start in 1..=(FFT - width) {
            win += psd[start + width - 1] - psd[start - 1];
            if win > best {
                best = win;
                at = start;
            }
        }
        let outside = (total - best) / (FFT - width) as f32;
        let inside = best / width as f32;
        if outside > 0.0 && inside > 2.0 * outside {
            votes[at + width / 2] += (inside / outside).min(100.0);
        }
    }
    // Merge neighbouring bins and take the heaviest clusters.
    let merge = (150_000.0 / bin_hz).ceil() as usize;
    let mut out: Vec<(f32, f64)> = Vec::new();
    loop {
        let sums: Vec<f32> = (0..FFT)
            .map(|i| {
                votes[i.saturating_sub(merge)..(i + merge + 1).min(FFT)]
                    .iter()
                    .sum()
            })
            .collect();
        let (peak, &weight) = sums
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap();
        if weight <= 0.0 || out.len() >= max {
            break;
        }
        let lo = peak.saturating_sub(merge);
        let hi = (peak + merge + 1).min(FFT);
        let center: f32 = (lo..hi).map(|i| votes[i] * i as f32).sum::<f32>() / weight;
        out.push((weight, (center as f64 - (FFT / 2) as f64) * bin_hz));
        let clear = 2 * merge;
        votes[peak.saturating_sub(clear)..(peak + clear + 1).min(FFT)].fill(0.0);
    }
    out.into_iter().map(|(_, f)| f).collect()
}
