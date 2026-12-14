//! FT8 and FT4 signal definitions: symbol timing, sync patterns, bit
//! mapping, and the GFSK waveform.

use crate::ldpc;
use num_complex::Complex;
use serde::Serialize;
use std::f64::consts::PI;

/// Audio sample rate every decoder stage is defined at.
pub const SAMPLE_RATE: f64 = 12_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Ft8,
    Ft4,
}

const FT8_COSTAS: [u8; 7] = [3, 1, 4, 0, 6, 5, 2];
const FT4_COSTAS: [[u8; 4]; 4] = [[0, 1, 3, 2], [1, 0, 2, 3], [2, 3, 1, 0], [3, 2, 0, 1]];
const FT8_GRAY: [u8; 8] = [0, 1, 3, 2, 5, 6, 4, 7];
const FT4_GRAY: [u8; 4] = [0, 1, 3, 2];

/// FT4 exclusive-ors the 77 message bits with this fixed sequence before
/// coding, so an all-zero message still has transitions.
pub const FT4_SCRAMBLE: u128 = {
    let b: [u8; 10] = [0x4A, 0x5E, 0x89, 0xB4, 0xB0, 0x8A, 0x79, 0x55, 0xBE, 0x28];
    let mut v: u128 = 0;
    let mut i = 0;
    while i < 10 {
        v = (v << 8) | b[i] as u128;
        i += 1;
    }
    v >> 3
};

impl Protocol {
    pub fn name(self) -> &'static str {
        match self {
            Protocol::Ft8 => "FT8",
            Protocol::Ft4 => "FT4",
        }
    }

    /// Transmit/receive period, seconds.
    pub fn period_s(self) -> f64 {
        match self {
            Protocol::Ft8 => 15.0,
            Protocol::Ft4 => 7.5,
        }
    }

    /// Samples in one period at 12 kHz.
    pub fn period_samples(self) -> usize {
        (self.period_s() * SAMPLE_RATE) as usize
    }

    /// Samples per symbol at 12 kHz.
    pub fn nsps(self) -> usize {
        match self {
            Protocol::Ft8 => 1920,
            Protocol::Ft4 => 576,
        }
    }

    /// Symbol rate = tone spacing, Hz.
    pub fn baud(self) -> f64 {
        SAMPLE_RATE / self.nsps() as f64
    }

    pub fn ntones(self) -> usize {
        match self {
            Protocol::Ft8 => 8,
            Protocol::Ft4 => 4,
        }
    }

    pub fn bits_per_symbol(self) -> usize {
        match self {
            Protocol::Ft8 => 3,
            Protocol::Ft4 => 2,
        }
    }

    /// Symbols between the first and last sync symbol, inclusive (FT4's
    /// two ramp symbols are outside this count).
    pub fn nsym(self) -> usize {
        match self {
            Protocol::Ft8 => 79,
            Protocol::Ft4 => 103,
        }
    }

    /// Where the first counted symbol starts in a period when the sender's
    /// clock is exact, seconds. Reported time offsets are relative to this.
    pub fn nominal_start_s(self) -> f64 {
        match self {
            Protocol::Ft8 => 0.5,
            // 0.5 s plus the ramp-up symbol.
            Protocol::Ft4 => 0.5 + 576.0 / SAMPLE_RATE,
        }
    }

    /// Gaussian filter bandwidth-time product.
    pub fn bt(self) -> f64 {
        match self {
            Protocol::Ft8 => 2.0,
            Protocol::Ft4 => 1.0,
        }
    }

    /// Sync blocks as (first symbol index, tones).
    pub fn sync_blocks(self) -> Vec<(usize, &'static [u8])> {
        match self {
            Protocol::Ft8 => vec![
                (0, &FT8_COSTAS[..]),
                (36, &FT8_COSTAS[..]),
                (72, &FT8_COSTAS[..]),
            ],
            Protocol::Ft4 => vec![
                (0, &FT4_COSTAS[0][..]),
                (33, &FT4_COSTAS[1][..]),
                (66, &FT4_COSTAS[2][..]),
                (99, &FT4_COSTAS[3][..]),
            ],
        }
    }

    /// Runs of data symbols as (first symbol index, count).
    pub fn data_blocks(self) -> &'static [(usize, usize)] {
        match self {
            Protocol::Ft8 => &[(7, 29), (43, 29)],
            Protocol::Ft4 => &[(4, 29), (37, 29), (70, 29)],
        }
    }

    /// Tone for a group of bits (first bit most significant).
    pub fn gray(self) -> &'static [u8] {
        match self {
            Protocol::Ft8 => &FT8_GRAY,
            Protocol::Ft4 => &FT4_GRAY,
        }
    }

    /// The fixed pattern exclusive-ored with the message bits.
    pub fn scramble(self) -> u128 {
        match self {
            Protocol::Ft8 => 0,
            Protocol::Ft4 => FT4_SCRAMBLE,
        }
    }

    /// Channel tones (one per counted symbol) for a 174-bit codeword.
    pub fn tones_of_codeword(self, cw: &[u8; ldpc::N]) -> Vec<u8> {
        let mut tones = vec![0u8; self.nsym()];
        for (start, pat) in self.sync_blocks() {
            tones[start..start + pat.len()].copy_from_slice(pat);
        }
        let bps = self.bits_per_symbol();
        let gray = self.gray();
        let mut bit = 0;
        for &(start, count) in self.data_blocks() {
            for t in tones.iter_mut().skip(start).take(count) {
                let mut v = 0usize;
                for _ in 0..bps {
                    v = (v << 1) | cw[bit] as usize;
                    bit += 1;
                }
                *t = gray[v];
            }
        }
        tones
    }

    /// Channel tones for a 77-bit message.
    pub fn tones_of_message(self, msg77: u128) -> Vec<u8> {
        self.tones_of_codeword(&ldpc::encode(ldpc::with_crc(msg77 ^ self.scramble())))
    }
}

/// Gaussian-smoothed frequency pulse, in symbol units (`t` = 0 at the
/// symbol centre). Integrates to 1 over its three-symbol span.
fn gfsk_pulse(bt: f64, t: f64) -> f64 {
    let c = PI * (2.0 / 2f64.ln()).sqrt();
    0.5 * (erf(c * bt * (t + 0.5)) - erf(c * bt * (t - 0.5)))
}

fn erf(x: f64) -> f64 {
    // Abramowitz & Stegun 7.1.26.
    let s = x.signum();
    let x = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * x);
    let y = 1.0
        - (((((1.061_405_429 * t - 1.453_152_027) * t) + 1.421_413_741) * t - 0.284_496_736) * t
            + 0.254_829_592)
            * t
            * (-x * x).exp();
    s * y
}

/// Unit-amplitude complex GFSK waveform for a tone sequence, tone 0 at
/// `f0_hz`, `sps` samples per symbol at sample rate `rate`. Length is
/// `tones.len() * sps`; the phase starts at 0. No amplitude ramps.
pub fn gfsk(
    tones: &[u8],
    f0_hz: f64,
    baud: f64,
    bt: f64,
    sps: usize,
    rate: f64,
) -> Vec<Complex<f32>> {
    let n = tones.len();
    // Frequency deviation per sample: sum of pulses. The first and last
    // symbols are extended so the frequency holds at the ends.
    let pulse: Vec<f64> = (0..3 * sps)
        .map(|i| gfsk_pulse(bt, (i as f64 + 0.5) / sps as f64 - 1.5))
        .collect();
    let mut dev = vec![0f64; (n + 2) * sps];
    for (j, &t) in tones.iter().enumerate() {
        for (i, &p) in pulse.iter().enumerate() {
            dev[j * sps + i] += t as f64 * p;
        }
    }
    // Dummy symbols before and after, equal to the first and last tones.
    for i in 0..2 * sps {
        dev[i] += tones[0] as f64 * pulse[i + sps];
        dev[n * sps + i] += tones[n - 1] as f64 * pulse[i];
    }
    let mut out = Vec::with_capacity(n * sps);
    let mut phase = 0f64;
    let w0 = 2.0 * PI * f0_hz / rate;
    let wd = 2.0 * PI * baud / rate;
    for &d in &dev[sps..(n + 1) * sps] {
        out.push(Complex::new(phase.cos() as f32, phase.sin() as f32));
        phase += w0 + wd * d;
        if phase > PI {
            phase -= 2.0 * PI;
        }
    }
    out
}

/// A real 12 kHz test signal: one transmission of `msg77` with tone 0 at
/// `f0_hz`, starting `dt_s` after the nominal start, in a full period of
/// silence. FT4's ramp symbols are included.
pub fn synth(protocol: Protocol, msg77: u128, f0_hz: f64, dt_s: f64, amplitude: f32) -> Vec<f32> {
    let mut out = vec![0f32; protocol.period_samples()];
    let tones = protocol.tones_of_message(msg77);
    let sps = protocol.nsps();
    let (tones, lead) = match protocol {
        Protocol::Ft8 => (tones, 0usize),
        Protocol::Ft4 => {
            let mut t = vec![0u8];
            t.extend(&tones);
            t.push(0);
            (t, 1)
        }
    };
    let wave = gfsk(
        &tones,
        f0_hz,
        protocol.baud(),
        protocol.bt(),
        sps,
        SAMPLE_RATE,
    );
    let start = ((protocol.nominal_start_s() + dt_s) * SAMPLE_RATE).round() as isize
        - (lead * sps) as isize;
    let n = wave.len();
    let ramp = if lead == 1 { sps } else { sps / 8 };
    for (i, w) in wave.iter().enumerate() {
        let k = start + i as isize;
        if k < 0 || k as usize >= out.len() {
            continue;
        }
        let env = if i < ramp {
            0.5 * (1.0 - (PI * i as f64 / ramp as f64).cos())
        } else if i >= n - ramp {
            0.5 * (1.0 + (PI * (i - (n - ramp)) as f64 / ramp as f64).cos())
        } else {
            1.0
        };
        out[k as usize] += amplitude * env as f32 * w.re;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(s: &str) -> u128 {
        s.bytes().fold(0u128, |a, b| (a << 1) | (b - b'0') as u128)
    }

    const MSG: &str =
        "00000000000000000000000000100000010011011110111100011010100010100001100110001";

    #[test]
    fn ft8_tones_match_wsjtx() {
        // `ft8code "CQ K1ABC FN42"`.
        let want =
            "3140652000000001005476704606021533433140652736011047517007334745455133543140652";
        let got: String = Protocol::Ft8
            .tones_of_message(bits(MSG))
            .iter()
            .map(|t| (b'0' + t) as char)
            .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn ft4_scramble_matches_wsjtx() {
        // `ft4code` prints the scrambling vector.
        assert_eq!(
            FT4_SCRAMBLE,
            bits("01001010010111101000100110110100101100001000101001111001010101011011111000101")
        );
    }
}
