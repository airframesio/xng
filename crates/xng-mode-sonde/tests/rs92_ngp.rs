//! RS92-NGP on the 1680 MHz channel.
//!
//! There is no public RS92-NGP recording. RS92-NGP sends the RS92-SGP
//! frame at 1680 MHz with a wider deviation, so these tests send the real
//! RS92-SGP frames of `tests/data/rs92_frames.txt` (see `rs92_frames.rs`)
//! that way: 4800 Bd Manchester, UART 8N1, frequency shift keyed at
//! several deviations, off the channel center as a drifting 1680 MHz
//! sonde would be, with noise.

use num_complex::Complex;
use std::f64::consts::TAU;
use xng_mode_sonde::{SondeChannelDecoder, SondeFrame, LBAND_RATE};

fn frames() -> Vec<Vec<u8>> {
    include_str!("data/rs92_frames.txt")
        .lines()
        .map(|l| {
            (0..l.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&l[i..i + 2], 16).unwrap())
                .collect()
        })
        .collect()
}

/// Manchester chips (+1/-1) of the frames, after an idle line.
fn chips(frames: &[Vec<u8>]) -> Vec<f64> {
    let mut out = [1.0, -1.0].repeat(800);
    for f in frames {
        for &b in f {
            let mut bits = vec![0u8];
            bits.extend((0..8).map(|i| (b >> i) & 1));
            bits.push(1);
            for bit in bits {
                let v = if bit == 1 { 1.0 } else { -1.0 };
                out.extend([v, -v]);
            }
        }
    }
    out.extend([1.0, -1.0].repeat(800));
    out
}

/// FSK at `LBAND_RATE`: tones at `offset_hz` ± `dev_hz`, phase continuous,
/// lightly smoothed, plus complex Gaussian noise at `snr_db` in the
/// channel's ±`LBAND_RATE/2`.
fn modulate(
    chips: &[f64],
    dev_hz: f64,
    offset_hz: f64,
    snr_db: f64,
    seed: u64,
) -> Vec<Complex<f32>> {
    let sps = LBAND_RATE / xng_mode_sonde::rs92::BAUD;
    let n = (chips.len() as f64 * sps) as usize;
    let mut state = seed;
    let mut uniform = move || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((state >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    };
    let sigma = (10f64.powf(-snr_db / 10.0) / 2.0).sqrt();
    let mut phase = 0.0f64;
    let mut f = 0.0f64;
    (0..n)
        .map(|i| {
            let target = chips[((i as f64 / sps) as usize).min(chips.len() - 1)] * dev_hz;
            f += 0.3 * (target - f);
            phase += TAU * (offset_hz + f) / LBAND_RATE;
            let (u1, u2) = (uniform(), uniform());
            let r = sigma * (-2.0 * u1.ln()).sqrt();
            let noise = Complex::from_polar(r, TAU * u2);
            let x = Complex::from_polar(1.0, phase) + noise;
            Complex::new(x.re as f32, x.im as f32)
        })
        .collect()
}

/// Frame numbers the 1680 MHz channel decodes, with every report checked.
fn decode(x: &[Complex<f32>]) -> Vec<u32> {
    decode_chunks(x, 8192)
}

fn decode_chunks(x: &[Complex<f32>], chunk: usize) -> Vec<u32> {
    let mut d = SondeChannelDecoder::new_l_band(LBAND_RATE, 0.0).unwrap();
    let mut out: Vec<SondeFrame> = x.chunks(chunk).flat_map(|c| d.process_frames(c)).collect();
    out.extend(d.finish());
    let mut nums = Vec::new();
    for f in out {
        let SondeFrame::Report(r) = f else {
            panic!("not an RS92 report");
        };
        assert_eq!(r.kind, "rs92");
        assert_eq!(r.subtype.as_deref(), Some("RS92-NGP"));
        assert_eq!(r.serial.as_deref(), Some("M2513116"));
        // The calibration is scrambled on NGP: no weather, no frequency.
        assert!(r.temp_c.is_none() && r.humidity_pct.is_none() && r.pressure_hpa.is_none());
        let extra = r.extra.unwrap();
        assert!(extra["freq_mhz"].is_null());
        nums.push(r.frame_num.unwrap());
    }
    nums
}

#[test]
fn ngp_frames_decode_at_any_deviation_and_offset() {
    let fs = frames();
    let c = chips(&fs[..30]);
    for (dev, offset) in [(10_000.0, 25_000.0), (6_000.0, -40_000.0), (14_000.0, 0.0)] {
        let nums = decode(&modulate(&c, dev, offset, 15.0, 7));
        assert_eq!(
            nums,
            (174..204).collect::<Vec<_>>(),
            "dev {dev} offset {offset}"
        );
    }
}

#[test]
fn weak_ngp_frames_still_decode() {
    let fs = frames();
    let c = chips(&fs[..30]);
    // 3 dB over the noise in the whole 192 kHz channel: about 9 dB in
    // the ±18 kHz the decoder keeps.
    let nums = decode(&modulate(&c, 10_000.0, 20_000.0, 3.0, 11));
    assert!(nums.len() >= 28, "{} of 30", nums.len());
}

#[test]
fn ngp_frames_do_not_depend_on_chunk_size() {
    let fs = frames();
    let x = modulate(&chips(&fs[..30]), 6_000.0, -40_000.0, 15.0, 7);
    let whole = decode_chunks(&x, x.len());
    assert_eq!(whole, (174..204).collect::<Vec<_>>());
    assert_eq!(whole, decode_chunks(&x, 8192));
}
