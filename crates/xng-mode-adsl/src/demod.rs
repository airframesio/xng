//! ADS-L physical-layer burst demodulator (channel IQ → verified packets).
//!
//! Three modulations share one demodulator (EASA ADS-L 4 SRD860 Subpart C):
//!
//! | [`Phy`] | chips | line code | sync | framing |
//! |---|---|---|---|---|
//! | `MBand` | 100 kchip/s, ±50 kHz | Manchester (`1`→`01`, `0`→`10`) | `72 4B` | length byte + packet |
//! | `OBandLdr` | 38.4 kbit/s, ±12.5 kHz | NRZ | `B4 2B` | fixed `00 00 00 00 18 71`, 24-byte packet, CRC-8 |
//! | `OBandHdr` | 200 kbit/s, ±50 kHz | NRZ | `2D D4` | length byte + packet |
//!
//! On the M-band the Manchester code applies to the sync word and the whole
//! packet with one and the same mapping; only the preamble (`01` repeated,
//! then `1001` twice) is sent as raw chips. Bytes go out most significant bit
//! first.
//!
//! The receiver is built for short, weak bursts rather than a continuous
//! stream:
//!
//! 1. A soft chip value for every sample, so all five timing phases stay
//!    available. On the O-band it is the FM discriminator through a boxcar
//!    one chip long. On the M-band, where each bit is spread over two chips
//!    and the per-chip signal-to-noise ratio is too low for a discriminator,
//!    it is the difference in magnitude of two tone correlators (carrier
//!    ±50 kHz) over one chip.
//! 2. Soft correlation of the last preamble chips plus the sync word against
//!    that stream at every sample. The pattern is balanced, which makes the
//!    normalized correlation blind to a constant offset; its peak gives chip
//!    timing, polarity (a spectrally inverted capture correlates negative)
//!    and the carrier offset in one step.
//! 3. Soft bits read at the fixed timing the sync gave (a burst is a few
//!    milliseconds, too short for the clocks to drift apart). An O-band bit
//!    is its chip minus the offset measured over the sync. An M-band bit is
//!    detected over both of its chips at once: the modulation index is 1, so
//!    the two tones keep a fixed phase relation through the burst, the sync
//!    word measures it, and the two chips of each Manchester hypothesis are
//!    then added as complex values before the magnitudes are compared. That
//!    is non-coherent orthogonal detection with the whole bit energy.
//! 4. If the CRC-24 fails on a burst with a solid sync, up to two of the
//!    least reliable bits are flipped where the CRC syndrome says that makes
//!    the packet consistent.

use crate::{
    crc, fec, is_valid_fec_length, is_valid_packet_length, AdslFrame, Frame, LENGTH_FIELD,
};
use num_complex::Complex;
use std::collections::VecDeque;

/// Samples per chip at every band's channel rate.
pub const SPC: usize = 5;

/// An ADS-L band and modulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phy {
    /// M-band, 868.2 / 868.4 MHz ("MDR").
    MBand,
    /// O-band low data rate, 869.525 MHz.
    OBandLdr,
    /// O-band high data rate, 869.525 MHz.
    OBandHdr,
}

/// Fixed bytes between the sync word and the packet on O-band LDR (§C.3): a
/// PilotAware-compatible pre-data block ending in the packet length 0x18.
pub const LDR_HEADER: [u8; 6] = [0x00, 0x00, 0x00, 0x00, 0x18, 0x71];
/// Packet bytes on O-band LDR (network header + 20 data bytes + CRC-24).
pub const LDR_PACKET_BYTES: usize = 24;

impl Phy {
    /// The modulations found on a channel frequency.
    pub fn for_frequency(freq_hz: u64) -> &'static [Phy] {
        // Anything from 869.4 MHz up is the O-band (869.4–869.65 MHz).
        if freq_hz >= 869_400_000 {
            &[Phy::OBandLdr, Phy::OBandHdr]
        } else {
            &[Phy::MBand]
        }
    }

    /// Short name used in message details.
    pub fn name(self) -> &'static str {
        match self {
            Phy::MBand => "m",
            Phy::OBandLdr => "o-ldr",
            Phy::OBandHdr => "o-hdr",
        }
    }

    /// On-air chip rate (chips/s).
    pub fn chip_rate(self) -> f64 {
        match self {
            Phy::MBand => 100_000.0,
            Phy::OBandLdr => 38_400.0,
            Phy::OBandHdr => 200_000.0,
        }
    }

    /// FSK deviation, one-sided (Hz).
    pub fn deviation_hz(self) -> f64 {
        match self {
            Phy::MBand | Phy::OBandHdr => 50_000.0,
            Phy::OBandLdr => 12_500.0,
        }
    }

    /// Gaussian filter bandwidth-time product of the transmitter.
    pub fn gaussian_bt(self) -> f64 {
        match self {
            Phy::MBand | Phy::OBandHdr => 0.5,
            Phy::OBandLdr => 1.0,
        }
    }

    /// Sample rate the demodulator runs at: [`SPC`] samples per chip.
    pub fn channel_rate(self) -> f64 {
        self.chip_rate() * SPC as f64
    }

    /// One-sided passband the channel filter must keep: deviation plus the
    /// first chip-rate sidebands, with a margin for crystal offset.
    pub fn passband_hz(self) -> f64 {
        match self {
            Phy::MBand => 115_000.0,
            Phy::OBandLdr => 40_000.0,
            Phy::OBandHdr => 150_000.0,
        }
    }

    /// Chips per data bit: 2 with Manchester coding, 1 with NRZ.
    pub fn chips_per_bit(self) -> usize {
        if self == Phy::MBand {
            2
        } else {
            1
        }
    }

    /// The two sync bytes (before Manchester coding on the M-band).
    pub fn sync_bytes(self) -> [u8; 2] {
        match self {
            Phy::MBand => [0x72, 0x4B],
            Phy::OBandLdr => [0xB4, 0x2B],
            Phy::OBandHdr => [0x2D, 0xD4],
        }
    }

    /// The chips the sync search correlates against: the tail of the
    /// preamble followed by the sync word, in transmit order. Every pattern
    /// has as many ones as zeros.
    pub fn sync_chips(self) -> Vec<u8> {
        let mut chips = Vec::new();
        match self {
            Phy::MBand => {
                // Last four "01" of the preamble, "1001" twice, then the
                // Manchester-coded sync word.
                chips.extend([0, 1, 0, 1, 0, 1, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1]);
                for bit in bytes_to_bits(&self.sync_bytes()) {
                    chips.extend(manchester(bit));
                }
            }
            Phy::OBandLdr | Phy::OBandHdr => {
                // Last eight "10" of the preamble, then the sync word.
                for _ in 0..8 {
                    chips.extend([1, 0]);
                }
                chips.extend(bytes_to_bits(&self.sync_bytes()));
            }
        }
        chips
    }
}

/// Manchester-code one data bit into two chips: `1` → `01`, `0` → `10`.
pub fn manchester(bit: u8) -> [u8; 2] {
    if bit != 0 {
        [0, 1]
    } else {
        [1, 0]
    }
}

/// Bits of a byte slice, most significant bit of each byte first.
pub fn bytes_to_bits(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .flat_map(|&b| (0..8).rev().map(move |i| (b >> i) & 1))
        .collect()
}

/// Normalized sync correlation a burst needs to be decoded at all. Noise
/// correlates with a standard deviation of about 1/√chips (0.14 to 0.18), so
/// this sits four standard deviations out and the CRC-24 guards the rest.
const SYNC_MIN: f32 = 0.62;
/// Correlation needed before bit repair is attempted. Repair multiplies the
/// number of CRC trials, so it is kept to bursts that are certainly signals.
const REPAIR_MIN: f32 = 0.78;
/// How many of the least reliable bits repair may choose from.
const REPAIR_CANDIDATES: usize = 10;
/// Ring length in samples; longer than the longest packet on any band.
const RING: usize = 1 << 15;
/// Smoothing of the level estimate.
const LEVEL_ALPHA: f32 = 0.002;

/// A sync hit waiting for the rest of its burst to arrive.
struct Candidate {
    /// Absolute index of the sample that ends the last sync chip.
    end: u64,
    /// +1 for upright, −1 for a spectrally inverted burst.
    polarity: f32,
    /// Normalized correlation of the sync, 0..1.
    quality: f32,
    /// Mean soft chip value over the sync (the O-band decision threshold).
    dc: f32,
    /// M-band: rotation that lines the second chip of a `1` (`01`) and of a
    /// `0` (`10`) up with its first chip.
    rot: [Complex<f32>; 2],
    /// Packet length in bytes once the length byte has been read.
    packet_len: Option<usize>,
    /// Sample index at which the next stage can run.
    ready_at: u64,
}

/// Burst demodulator for one ADS-L modulation at [`Phy::channel_rate`].
pub struct BurstDemod {
    phy: Phy,
    /// Sync pattern as ±1.
    pattern: Vec<f32>,
    prev: Complex<f32>,
    /// Last [`SPC`] discriminator samples (boxcar state).
    window: [f32; SPC],
    boxcar: f32,
    /// Soft chip value per sample that the sync search and the O-band bit
    /// decisions use (see the module docs).
    mf: Vec<f32>,
    /// Chip-filtered discriminator output per sample (carrier offset).
    fm: Vec<f32>,
    /// M-band only: products of the input with the two reference tones over
    /// the last chip, their running sums, and the sums per sample.
    tone_window: [[Complex<f32>; SPC]; 2],
    tone_sum: [Complex<f32>; 2],
    tone_hi: Vec<Complex<f32>>,
    tone_lo: Vec<Complex<f32>>,
    /// Reference tone at +deviation over one period (two chips).
    tone_ref: Vec<Complex<f32>>,
    /// Instantaneous power per sample.
    power: Vec<f32>,
    /// Samples consumed so far.
    n: u64,
    level: f32,
    noise: f32,
    block_power: f32,
    /// Correlation at the two previous samples, for peak picking.
    corr_hist: [(f32, f32); 2],
    candidates: VecDeque<Candidate>,
    /// Last emitted packet, to drop a second hit on the same burst.
    last_emit: Option<(u64, Vec<u8>)>,
}

impl BurstDemod {
    pub fn new(phy: Phy) -> Self {
        let pattern: Vec<f32> = phy
            .sync_chips()
            .iter()
            .map(|&c| if c != 0 { 1.0 } else { -1.0 })
            .collect();
        debug_assert!(
            pattern.iter().sum::<f32>().abs() < 0.5,
            "sync pattern must be balanced"
        );
        Self {
            phy,
            pattern,
            prev: Complex::new(0.0, 0.0),
            window: [0.0; SPC],
            boxcar: 0.0,
            mf: vec![0.0; RING],
            fm: vec![0.0; RING],
            tone_window: [[Complex::new(0.0, 0.0); SPC]; 2],
            tone_sum: [Complex::new(0.0, 0.0); 2],
            tone_hi: if phy == Phy::MBand {
                vec![Complex::new(0.0, 0.0); RING]
            } else {
                Vec::new()
            },
            tone_lo: if phy == Phy::MBand {
                vec![Complex::new(0.0, 0.0); RING]
            } else {
                Vec::new()
            },
            tone_ref: {
                // deviation / channel rate = 1 / (2·SPC) cycles per sample.
                let period = 2 * SPC;
                (0..period)
                    .map(|k| {
                        let a = std::f32::consts::TAU * k as f32 / period as f32;
                        Complex::new(a.cos(), -a.sin())
                    })
                    .collect()
            },
            power: vec![0.0; RING],
            n: 0,
            level: 0.0,
            noise: 0.0,
            block_power: 0.0,
            corr_hist: [(0.0, 0.0); 2],
            candidates: VecDeque::new(),
            last_emit: None,
        }
    }

    /// The modulation this demodulator handles.
    pub fn phy(&self) -> Phy {
        self.phy
    }

    /// Smoothed channel power in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }

    #[inline]
    fn mf_at(&self, idx: u64) -> f32 {
        self.mf[(idx as usize) & (RING - 1)]
    }

    /// Feed channel IQ; returns the packets completed in this block.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<AdslFrame> {
        let mut out = Vec::new();
        let sync_span = (self.pattern.len() * SPC) as u64;
        for &x in input {
            let p = x.norm_sqr();
            self.level += LEVEL_ALPHA * (p - self.level);
            // Noise floor: follow quiet blocks quickly, loud ones slowly, so
            // bursts do not drag the estimate up.
            self.block_power += p;
            if self.n % 256 == 255 {
                let b = self.block_power / 256.0;
                self.block_power = 0.0;
                if self.noise == 0.0 {
                    self.noise = b;
                } else if b < self.noise {
                    self.noise += 0.25 * (b - self.noise);
                } else {
                    self.noise += 0.002 * (b - self.noise);
                }
            }

            let disc = (x * self.prev.conj()).arg();
            self.prev = x;
            let slot = (self.n as usize) % SPC;
            self.boxcar += disc - self.window[slot];
            self.window[slot] = disc;
            let i = (self.n as usize) & (RING - 1);
            self.fm[i] = self.boxcar;
            self.power[i] = p;
            if self.phy == Phy::MBand {
                // Correlate against both tones; the references run on the
                // global sample count so every chip shares one phase origin.
                let r = self.tone_ref[(self.n as usize) % (2 * SPC)];
                for (t, prod) in [x * r, x * r.conj()].into_iter().enumerate() {
                    self.tone_sum[t] += prod - self.tone_window[t][slot];
                    self.tone_window[t][slot] = prod;
                }
                self.tone_hi[i] = self.tone_sum[0];
                self.tone_lo[i] = self.tone_sum[1];
                self.mf[i] = self.tone_sum[0].norm() - self.tone_sum[1].norm();
            } else {
                self.mf[i] = self.boxcar;
            }

            // Periodically rebuild the running sums so rounding cannot build up.
            if i == 0 {
                self.boxcar = self.window.iter().sum();
                for t in 0..2 {
                    self.tone_sum[t] = self.tone_window[t].iter().sum();
                }
            }

            if self.n >= sync_span {
                let (rho, dc) = self.correlate(self.n);
                let [(r2, _), (r1, d1)] = self.corr_hist;
                // The previous sample is a peak if it beats both neighbours.
                if r1.abs() >= SYNC_MIN && r1.abs() >= r2.abs() && r1.abs() > rho.abs() {
                    let end = self.n - 1;
                    // A candidate waiting on a long packet must not hold up
                    // newer ones that are ready sooner: keep the queue sorted.
                    let c = Candidate {
                        end,
                        polarity: r1.signum(),
                        quality: r1.abs(),
                        dc: d1,
                        rot: self.chip_rotations(end, r1.signum()),
                        packet_len: None,
                        ready_at: end + self.first_stage_samples(),
                    };
                    self.enqueue(c);
                }
                self.corr_hist = [(r1, d1), (rho, dc)];
            }

            while let Some(c) = self.candidates.front() {
                if c.ready_at > self.n {
                    break;
                }
                let mut c = self.candidates.pop_front().unwrap();
                match self.advance(&mut c) {
                    Step::Wait => {
                        self.enqueue(c);
                    }
                    Step::Done(Some(frame)) => {
                        let dup = self.last_emit.as_ref().is_some_and(|(at, bytes)| {
                            *bytes == frame.wire_bytes && c.end.abs_diff(*at) < sync_span
                        });
                        if !dup {
                            self.last_emit = Some((c.end, frame.wire_bytes.clone()));
                            out.push(frame);
                        }
                    }
                    Step::Done(None) => {}
                }
            }
            self.n += 1;
        }
        out
    }

    /// Normalized correlation of the sync pattern ending at sample `end`,
    /// and the mean of the correlated chips.
    fn correlate(&self, end: u64) -> (f32, f32) {
        let len = self.pattern.len();
        let start = end - ((len - 1) * SPC) as u64;
        let (mut dot, mut sum, mut sq) = (0.0f32, 0.0f32, 0.0f32);
        for (k, &s) in self.pattern.iter().enumerate() {
            let v = self.mf_at(start + (k * SPC) as u64);
            dot += s * v;
            sum += v;
            sq += v * v;
        }
        let n = len as f32;
        let mean = sum / n;
        let var = (sq - n * mean * mean).max(1e-12);
        (dot / (n * var).sqrt(), mean)
    }

    /// Samples from the end of the sync to the end of the first stage: the
    /// length byte, or the whole fixed-size LDR burst.
    fn first_stage_samples(&self) -> u64 {
        let bits = match self.phy {
            Phy::OBandLdr => (LDR_HEADER.len() + LDR_PACKET_BYTES + 1) * 8,
            _ => 8,
        };
        (bits * self.phy.chips_per_bit() * SPC) as u64
    }

    /// Soft value of data bit `bit` after the sync (positive = 1).
    fn soft_bit(&self, c: &Candidate, bit: usize) -> f32 {
        let chip_end = |chip: usize| c.end + ((chip + 1) * SPC) as u64;
        match self.phy {
            Phy::MBand => {
                let (hi1, lo1) = self.tones(chip_end(2 * bit), c.polarity);
                let (hi2, lo2) = self.tones(chip_end(2 * bit + 1), c.polarity);
                // `1` is low tone then high tone, `0` the other way round.
                (lo1 + c.rot[1] * hi2).norm() - (hi1 + c.rot[0] * lo2).norm()
            }
            _ => c.polarity * (self.mf_at(chip_end(bit)) - c.dc),
        }
    }

    /// The (high, low) tone correlations of the chip ending at `idx`, as the
    /// transmitter meant them (swapped for a spectrally inverted burst).
    fn tones(&self, idx: u64, polarity: f32) -> (Complex<f32>, Complex<f32>) {
        let i = (idx as usize) & (RING - 1);
        if polarity >= 0.0 {
            (self.tone_hi[i], self.tone_lo[i])
        } else {
            (self.tone_lo[i], self.tone_hi[i])
        }
    }

    /// Measure, over the known chips of the sync pattern, the phase step from
    /// the first to the second chip of a `0` (`10`) and of a `1` (`01`).
    fn chip_rotations(&self, end: u64, polarity: f32) -> [Complex<f32>; 2] {
        let one = Complex::new(1.0, 0.0);
        if self.phy != Phy::MBand {
            return [one, one];
        }
        let len = self.pattern.len();
        let start = end - ((len - 1) * SPC) as u64;
        let mut acc = [Complex::new(0.0f32, 0.0); 2];
        for pair in 0..len / 2 {
            let (hi1, lo1) = self.tones(start + (2 * pair * SPC) as u64, polarity);
            let (hi2, lo2) = self.tones(start + ((2 * pair + 1) * SPC) as u64, polarity);
            match (
                self.pattern[2 * pair] > 0.0,
                self.pattern[2 * pair + 1] > 0.0,
            ) {
                (false, true) => acc[1] += lo1 * hi2.conj(),
                (true, false) => acc[0] += hi1 * lo2.conj(),
                _ => {}
            }
        }
        acc.map(|a| if a.norm() > 0.0 { a / a.norm() } else { one })
    }

    fn soft_bits(&self, c: &Candidate, first: usize, count: usize) -> Vec<f32> {
        (first..first + count)
            .map(|b| self.soft_bit(c, b))
            .collect()
    }

    /// Queue a candidate in `ready_at` order.
    fn enqueue(&mut self, c: Candidate) {
        let pos = self
            .candidates
            .iter()
            .position(|o| o.ready_at > c.ready_at)
            .unwrap_or(self.candidates.len());
        self.candidates.insert(pos, c);
    }

    fn advance(&self, c: &mut Candidate) -> Step {
        if self.phy == Phy::OBandLdr {
            return Step::Done(self.finish_ldr(c));
        }
        match c.packet_len {
            None => {
                let len = pack(&self.soft_bits(c, 0, 8))[0];
                // Nearly every packet is the 24-byte Traffic size, so an
                // impossible length one bit away from it is taken as that.
                let valid = |n: usize| is_valid_packet_length(n) || is_valid_fec_length(n);
                let len = if !valid(len as usize) && (len ^ LENGTH_FIELD).count_ones() == 1 {
                    LENGTH_FIELD
                } else {
                    len
                } as usize;
                if !valid(len) {
                    return Step::Done(None);
                }
                c.packet_len = Some(len);
                c.ready_at = c.end + ((8 + len * 8) * self.phy.chips_per_bit() * SPC) as u64;
                Step::Wait
            }
            Some(len) => {
                let soft = self.soft_bits(c, 8, len * 8);
                Step::Done(self.finish(c, soft, 8 + len * 8, None))
            }
        }
    }

    fn finish_ldr(&self, c: &Candidate) -> Option<AdslFrame> {
        let header_bits = LDR_HEADER.len() * 8;
        let header = pack(&self.soft_bits(c, 0, header_bits));
        let wrong: u32 = header
            .iter()
            .zip(LDR_HEADER)
            .map(|(a, b)| (a ^ b).count_ones())
            .sum();
        if wrong > 4 {
            return None;
        }
        let soft = self.soft_bits(c, header_bits, LDR_PACKET_BYTES * 8);
        let crc8 = pack(&self.soft_bits(c, header_bits + LDR_PACKET_BYTES * 8, 8))[0];
        let total = header_bits + (LDR_PACKET_BYTES + 1) * 8;
        self.finish(c, soft, total, Some(crc8))
    }

    /// Verify (and if needed repair) a packet's soft bits and wrap it up.
    fn finish(
        &self,
        c: &Candidate,
        soft: Vec<f32>,
        burst_bits: usize,
        crc8: Option<u8>,
    ) -> Option<AdslFrame> {
        let mut bytes = pack(&soft);
        let mut corrected = 0;
        let residue = if is_valid_fec_length(bytes.len()) {
            // Reed-Solomon packet: byte errors are corrected here so the
            // count reaches the message; `corrected_bits` is bytes for these.
            corrected = fec::correct(&mut bytes)? as u32;
            // The length byte is outside the code, and a codeword followed
            // by zeros is again a codeword: a length read one word too long
            // "corrects" the noise after the burst to zeros. Parity that
            // really ends in four zero bytes is a 2^-32 event, so drop them.
            while bytes.ends_with(&[0; 4]) && is_valid_fec_length(bytes.len() - 4) {
                bytes.truncate(bytes.len() - 4);
            }
            0
        } else {
            crc::check(&bytes)
        };
        if residue != 0 {
            if c.quality < REPAIR_MIN {
                return None;
            }
            let flips = repair(&soft, residue, bytes.len())?;
            for &bit in &flips {
                bytes[bit / 8] ^= 0x80 >> (bit % 8);
            }
            corrected = flips.len() as u32;
        }
        let frame = Frame::parse(&bytes).ok()?;

        // Burst power from the start of the sync pattern to the last bit.
        let span = (self.pattern.len() + burst_bits * self.phy.chips_per_bit()) * SPC;
        let last = c.end + (burst_bits * self.phy.chips_per_bit() * SPC) as u64;
        let span = span.min(RING - 1).min(last as usize + 1);
        let mut sum = 0.0f32;
        for k in 0..span as u64 {
            sum += self.power[((last - k) as usize) & (RING - 1)];
        }
        let burst = (sum / span as f32).max(1e-12);
        let noise = self.noise.max(1e-12);
        let snr = 10.0 * ((burst / noise - 1.0).max(1e-3)).log10();
        // Filtered discriminator → Hz: one chip accumulates 2π·f/chip_rate.
        // The sync pattern is balanced, so its mean is the carrier offset.
        let len = self.pattern.len();
        let fm_mean = (0..len)
            .map(|k| self.fm[((c.end - ((len - 1 - k) * SPC) as u64) as usize) & (RING - 1)])
            .sum::<f32>()
            / len as f32;
        let freq_offset_hz = fm_mean / std::f32::consts::TAU * self.phy.chip_rate() as f32;
        let crc8_ok = crc8.map(|got| got == crc::crc8_ldr(&bytes));
        Some(AdslFrame {
            wire_bytes: bytes,
            frame,
            phy: self.phy,
            rssi_dbfs: 10.0 * burst.log10(),
            snr_db: snr,
            freq_offset_hz,
            corrected_bits: corrected,
            crc8_ok,
        })
    }
}

enum Step {
    /// The candidate needs more samples; `ready_at` has been moved.
    Wait,
    /// The candidate is finished, with or without a packet.
    Done(Option<AdslFrame>),
}

/// Hard-decide soft bits and pack them MSB-first into bytes.
fn pack(soft: &[f32]) -> Vec<u8> {
    soft.chunks_exact(8)
        .map(|c| c.iter().fold(0u8, |b, &v| (b << 1) | (v > 0.0) as u8))
        .collect()
}

/// Find one or two of the least reliable bits whose flipping clears the
/// CRC-24 `residue` of a `len`-byte packet. Returns their bit indices.
fn repair(soft: &[f32], residue: u32, len: usize) -> Option<Vec<usize>> {
    let mut order: Vec<usize> = (0..soft.len()).collect();
    order.sort_by(|&a, &b| soft[a].abs().total_cmp(&soft[b].abs()));
    order.truncate(REPAIR_CANDIDATES);
    let syndromes: Vec<u32> = order.iter().map(|&b| crc::bit_syndrome(len, b)).collect();
    if let Some(i) = syndromes.iter().position(|&s| s == residue) {
        return Some(vec![order[i]]);
    }
    for i in 0..order.len() {
        for j in i + 1..order.len() {
            if syndromes[i] ^ syndromes[j] == residue {
                return Some(vec![order[i], order[j]]);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_patterns_are_balanced() {
        for phy in [Phy::MBand, Phy::OBandLdr, Phy::OBandHdr] {
            let chips = phy.sync_chips();
            let ones = chips.iter().filter(|&&c| c == 1).count();
            assert_eq!(ones * 2, chips.len(), "{phy:?}");
        }
    }

    #[test]
    fn m_band_sync_matches_the_reference_chip_bytes() {
        // SoftRF and the OGN tracker program their radios with the chip
        // bytes 55 99 95 A6 9A 65 (then A9 6A for the 0x18 length byte).
        let chips = Phy::MBand.sync_chips();
        let bytes: Vec<u8> = chips
            .chunks(8)
            .map(|c| c.iter().fold(0u8, |b, &v| (b << 1) | v))
            .collect();
        assert_eq!(bytes, [0x55, 0x99, 0x95, 0xA6, 0x9A, 0x65]);
        let len: Vec<u8> = bytes_to_bits(&[LENGTH_FIELD])
            .iter()
            .flat_map(|&b| manchester(b))
            .collect();
        let len: Vec<u8> = len
            .chunks(8)
            .map(|c| c.iter().fold(0u8, |b, &v| (b << 1) | v))
            .collect();
        assert_eq!(len, [0xA9, 0x6A]);
    }

    #[test]
    fn channel_rates_and_bands() {
        assert_eq!(Phy::MBand.channel_rate(), 500_000.0);
        assert_eq!(Phy::OBandLdr.channel_rate(), 192_000.0);
        assert_eq!(Phy::OBandHdr.channel_rate(), 1_000_000.0);
        assert_eq!(Phy::for_frequency(868_200_000), [Phy::MBand]);
        assert_eq!(Phy::for_frequency(868_400_000), [Phy::MBand]);
        assert_eq!(
            Phy::for_frequency(869_525_000),
            [Phy::OBandLdr, Phy::OBandHdr]
        );
    }

    #[test]
    fn repair_finds_the_flipped_weak_bits() {
        let mut body: Vec<u8> = (0u8..21).collect();
        let c = crc::calc(&body);
        body.extend([(c >> 16) as u8, (c >> 8) as u8, c as u8]);
        let mut soft: Vec<f32> = bytes_to_bits(&body)
            .iter()
            .map(|&b| if b == 1 { 1.0 } else { -1.0 })
            .collect();
        // Two weak, wrong bits.
        soft[17] *= -0.1;
        soft[101] *= -0.2;
        let bad = pack(&soft);
        let residue = crc::check(&bad);
        assert_ne!(residue, 0);
        let mut flips = repair(&soft, residue, bad.len()).expect("repairable");
        flips.sort();
        assert_eq!(flips, [17, 101]);
        // A strong wrong bit is not among the candidates: no repair.
        let mut soft2: Vec<f32> = bytes_to_bits(&body)
            .iter()
            .enumerate()
            .map(|(i, &b)| (if b == 1 { 1.0 } else { -1.0 }) * (1.0 + i as f32 * 0.01))
            .collect();
        soft2[150] = -soft2[150];
        let bad2 = pack(&soft2);
        assert!(repair(&soft2, crc::check(&bad2), bad2.len()).is_none());
    }
}
