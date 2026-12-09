//! First-generation beacon burst demodulator (C/S T.001, biphase-L PSK
//! ±1.1 rad, 400 bps).
//!
//! The demod works on blocks of channel IQ at [`crate::CHANNEL_RATE`]
//! (20 samples per bit) instead of a carrier-tracking loop:
//!
//! 1. **Frequency.** The residual carrier frequency is read from the lag-2
//!    phase advance averaged over the block (biphase-L steps the phase up and
//!    down alternately, so the steps cancel and only the frequency offset
//!    remains), and the block is derotated by it.
//! 2. **Differential bit decisions.** Each bit is the phase change across its
//!    mid-bit transition: the sum of the second half-bit times the conjugate of
//!    the first, minus the phase the frequency offset adds over half a bit.
//!    A biphase `1` steps by -2.2 rad, a `0` by +2.2 rad. This needs no carrier
//!    phase at all, so slow drift and sudden phase jumps (both present on the
//!    real off-air EPIRB recording) do not matter.
//! 3. **Timing and sync.** All 20 sample phases of the bit grid are tried; the
//!    15-bit `1` run plus the 9-bit frame sync is searched in both polarities,
//!    and the phase whose decisions sit closest to ±2.2 rad wins.
//! 4. **FEC.** PDF-1 is corrected up to 3 bit errors and PDF-2 up to 2
//!    ([`crate::fec`]). A frame whose PDF-1 cannot be corrected is dropped.

use num_complex::Complex;

/// Samples per data bit at the channel rate.
pub const SPB: usize = 20;
const HALF: usize = SPB / 2;
/// Nominal biphase phase step at mid-bit, 2 x 1.1 rad.
const STEP: f32 = 2.2;
/// Normal-mode frame sync: 15 bit-sync `1`s, then `000101111`.
const SYNC: [u8; 24] = [
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 1, 0, 1, 1, 1, 1,
];
/// Self-test frame sync: 15 `1`s, then `011010000`.
const SYNC_TEST: [u8; 24] = [
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1, 1, 0, 1, 0, 0, 0, 0,
];
/// Mismatched sync bits tolerated.
const MAX_SYNC_ERRS: usize = 2;
/// Minimum mean decision quality (1.0 = every step exactly ±2.2 rad;
/// noise averages about 0.5).
const MIN_QUALITY: f32 = 0.72;

/// One demodulated burst.
#[derive(Debug, Clone, PartialEq)]
pub struct FgbBurst {
    /// Data bits after the frame sync (T.001 bit 25 onward): 88 (short) or
    /// 120 (long), FEC already applied.
    pub bits: Vec<u8>,
    /// Bits corrected by PDF-1 + PDF-2.
    pub corrected: u32,
    /// PDF-2 verified (or absent on a short message).
    pub pdf2_ok: bool,
    /// Self-test frame sync.
    pub self_test: bool,
    /// Residual carrier offset in Hz.
    pub freq_offset_hz: f32,
    /// Mean decision quality of the burst.
    pub quality: f32,
    /// Sample index (in the block) just past the burst.
    pub end: usize,
}

/// Outcome of scanning a block.
pub enum Scan {
    /// A burst decoded.
    Burst(FgbBurst),
    /// A sync was found but the message runs past the block end: wait for
    /// more samples, keeping everything from `keep_from` on.
    Incomplete { keep_from: usize },
    /// Nothing here.
    None,
}

/// Residual carrier frequency (Hz) of `y` at `rate`.
fn freq_offset(y: &[Complex<f32>], rate: f32) -> f32 {
    let mut acc = Complex::new(0.0f64, 0.0f64);
    for i in 2..y.len() {
        let p = y[i] * y[i - 2].conj();
        acc += Complex::new(p.re as f64, p.im as f64);
    }
    if acc.norm() == 0.0 {
        return 0.0;
    }
    (acc.arg() as f32) * rate / (2.0 * std::f32::consts::PI * 2.0)
}

/// Scan a block of channel IQ for one burst.
pub fn scan(y: &[Complex<f32>], rate: f32) -> Scan {
    if y.len() < SPB * 40 {
        return Scan::None;
    }
    let f = freq_offset(y, rate);
    // Prefix sums of the derotated block for the half-bit integrals (the
    // offset would otherwise smear each half-bit: 180 Hz turns the carrier
    // 1.4 rad in 1.25 ms).
    let w = -2.0 * std::f64::consts::PI * f as f64 / rate as f64;
    let mut cs = Vec::with_capacity(y.len() + 1);
    cs.push(Complex::new(0.0f32, 0.0));
    let mut run = Complex::new(0.0f32, 0.0);
    for (n, &v) in y.iter().enumerate() {
        run += v * Complex::from_polar(1.0, (w * n as f64) as f32);
        cs.push(run);
    }
    let half_rot = 0.0f32;

    struct Cand {
        off: usize,
        start: usize,
        invert: bool,
        self_test: bool,
        errs: usize,
        quality: f32,
    }
    let mut best: Option<Cand> = None;
    let mut soft_by_off: Vec<Vec<f32>> = Vec::with_capacity(SPB);
    for off in 0..SPB {
        let nbits = (y.len() - off) / SPB;
        let mut soft = Vec::with_capacity(nbits);
        for k in 0..nbits {
            let s = off + k * SPB;
            let a = cs[s + HALF] - cs[s];
            let b = cs[s + SPB] - cs[s + HALF];
            let mut d = (b * a.conj()).arg() - half_rot;
            if d > std::f32::consts::PI {
                d -= 2.0 * std::f32::consts::PI;
            } else if d < -std::f32::consts::PI {
                d += 2.0 * std::f32::consts::PI;
            }
            soft.push(d);
        }
        if nbits >= SYNC.len() {
            for start in 0..=(nbits - SYNC.len()) {
                let w = &soft[start..start + SYNC.len()];
                for (self_test, pat) in [(false, &SYNC), (true, &SYNC_TEST)] {
                    for invert in [false, true] {
                        let mut errs = 0;
                        for (d, &p) in w.iter().zip(pat.iter()) {
                            let bit = ((*d < 0.0) != invert) as u8;
                            if bit != p {
                                errs += 1;
                                if errs > MAX_SYNC_ERRS {
                                    break;
                                }
                            }
                        }
                        if errs > MAX_SYNC_ERRS {
                            continue;
                        }
                        let quality = w.iter().map(|d| (d.abs() - STEP).cos()).sum::<f32>()
                            / w.len() as f32;
                        if quality < MIN_QUALITY {
                            continue;
                        }
                        // Earliest sync wins; on the same burst, the better
                        // timing phase wins.
                        let abs = off + start * SPB;
                        let better = match &best {
                            None => true,
                            Some(b) => {
                                let babs = b.off + b.start * SPB;
                                if abs + SPB * 4 < babs {
                                    true
                                } else if babs + SPB * 4 < abs {
                                    false
                                } else {
                                    (errs, -quality) < (b.errs, -b.quality)
                                }
                            }
                        };
                        if better {
                            best = Some(Cand { off, start, invert, self_test, errs, quality });
                        }
                    }
                }
            }
        }
        soft_by_off.push(soft);
    }
    let Some(c) = best else {
        return Scan::None;
    };
    let soft = &soft_by_off[c.off];
    let data_start = c.start + SYNC.len();
    let bit = |k: usize| ((soft[k] < 0.0) != c.invert) as u8;
    if data_start >= soft.len() {
        return Scan::Incomplete { keep_from: c.off + c.start * SPB };
    }
    let long = bit(data_start) == 1;
    let ndata = if long { 120 } else { 88 };
    if data_start + ndata > soft.len() {
        return Scan::Incomplete { keep_from: c.off + c.start * SPB };
    }
    let diff_bits: Vec<u8> = (data_start..data_start + ndata).map(bit).collect();
    // Coherent decisions: A + B (the two half-bit integrals) is the carrier
    // times 2·cos(1.1) whatever the bit, so a short moving average of it is a
    // carrier reference that follows drift and phase jumps; the bit is then
    // the sign of the phase step measured against that reference.
    let coherent_bits = {
        let s0 = c.off + c.start * SPB;
        let nb = data_start + ndata - c.start;
        let half = |k: usize| {
            let s = s0 + k * SPB;
            (cs[s + HALF] - cs[s], cs[s + SPB] - cs[s + HALF])
        };
        let carrier: Vec<Complex<f32>> = (0..nb).map(|k| {
            let (a, b) = half(k);
            a + b
        }).collect();
        const W: usize = 6;
        let reference = |k: usize| {
            let lo = k.saturating_sub(W);
            let hi = (k + W + 1).min(nb);
            carrier[lo..hi].iter().sum::<Complex<f32>>()
        };
        // Sign convention from the sync: the bit-sync run is all 1s.
        let raw = |k: usize| {
            let (a, b) = half(k);
            ((a - b) * reference(k).conj()).im
        };
        let ones: f32 = (0..15).map(raw).sum();
        let flip = ones < 0.0;
        ((data_start - c.start)..nb)
            .map(|k| ((raw(k) > 0.0) != flip) as u8)
            .collect::<Vec<u8>>()
    };
    let quality = soft[c.start..data_start + ndata]
        .iter()
        .map(|d| (d.abs() - STEP).cos())
        .sum::<f32>()
        / (data_start + ndata - c.start) as f32;
    let end = c.off + (data_start + ndata) * SPB;
    // Noise can pass the 24-bit sync now and then; over the whole burst its
    // decisions average about 0.5, a beacon's well above the sync threshold.
    // Of the two decision sets, keep the one needing the fewest corrections
    // (a failed PDF-2 counts as more than any correction).
    let best = if quality >= MIN_QUALITY {
        [coherent_bits, diff_bits]
            .into_iter()
            .filter_map(|b| correct(b, long))
            .min_by_key(|(n, _, ok)| if *ok { *n } else { 100 + n })
    } else {
        None
    };
    let Some((corrected, bits, pdf2_ok)) = best else {
        // Not a beacon (or too damaged): skip past this sync.
        return Scan::Burst(FgbBurst {
            bits: Vec::new(),
            corrected: 0,
            pdf2_ok: false,
            self_test: c.self_test,
            freq_offset_hz: f,
            quality,
            end: c.off + data_start * SPB,
        });
    };
    Scan::Burst(FgbBurst {
        bits,
        corrected,
        pdf2_ok,
        self_test: c.self_test,
        freq_offset_hz: f,
        quality,
        end,
    })
}

/// Error-correct one decision set: PDF-1 always, PDF-2 on long messages whose
/// tail is not the all-0/all-1 default. Returns the total number of bits
/// corrected, the corrected bits and whether PDF-2 checked out.
fn correct(mut bits: Vec<u8>, long: bool) -> Option<(u32, Vec<u8>, bool)> {
    let mut n = crate::fec::correct_pdf1(&mut bits[..82])?;
    let mut ok = true;
    if long {
        let tail = &bits[88..120];
        let default_tail = tail.iter().all(|&b| b == 1) || tail.iter().all(|&b| b == 0);
        if !default_tail {
            let mut t = bits[82..120].to_vec();
            match crate::fec::correct_pdf2(&mut t) {
                Some(c2) => {
                    bits[82..120].copy_from_slice(&t);
                    n += c2;
                }
                None => ok = false,
            }
        }
    }
    Some((n, bits, ok))
}
