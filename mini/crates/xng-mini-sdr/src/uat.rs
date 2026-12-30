//! A UAT demodulator for small chips.
//!
//! xng's demodulator weighs every sample against both sync words with a
//! carrier estimate, which costs about 1000 instructions per sample. This one
//! slices bits without knowing the carrier (a dongle is off by far less than
//! the tone spacing), looks for the sync word with a popcount, and only then
//! does the careful part, on bursts that look real. Error correction and
//! message decoding are xng's.

use crate::modes::Iq;
use xng_mode_uat::demod::{Burst, SYNC_DOWNLINK, SYNC_LEN, SYNC_UPLINK};
use xng_mode_uat::{fec, UatDownlink, UatFrame, UatMessage, UatUplink};

/// Two samples a bit. An RTL-SDR gets within a few ppm of it.
pub const RATE: u32 = 2_083_334;

const SPB: usize = 2;
const SYNC_MASK: u64 = (1 << SYNC_LEN) - 1;
const SYNC_ERRORS: u32 = 5;
const LONG_BITS: usize = fec::DOWNLINK_LONG_BLOCK * 8;
const UPLINK_BITS: usize = fec::UPLINK_FRAME_BYTES * 8;
/// Cells kept so that a burst starting at the scan position is whole.
const LOOKAHEAD: usize = UPLINK_BITS * SPB;

pub struct UatDemod {
    prev: Iq,
    prev_d: Iq,
    /// One value per sample: the phase steps across the bit ending there,
    /// weighted by power. Positive imaginary part means `1`.
    cells: Vec<Iq>,
    /// The samples themselves, for reading a burst once it is found.
    iq: Vec<Iq>,
    /// Next cell to scan.
    pos: usize,
    /// Bits so far, for each of the two sample phases.
    reg: [u64; SPB],
    /// Cells to pass over after a decoded burst.
    skip: usize,
    level: f32,
}

impl Default for UatDemod {
    fn default() -> Self {
        let z = Iq::new(0.0, 0.0);
        Self { prev: z, prev_d: z, cells: Vec::new(), iq: Vec::new(), pos: 0, reg: [0; SPB], skip: 0, level: 0.0 }
    }
}

impl UatDemod {
    pub fn process(&mut self, iq: &[Iq]) -> Vec<UatFrame> {
        self.cells.reserve(iq.len());
        self.iq.extend_from_slice(iq);
        let (mut prev, mut prev_d) = (self.prev, self.prev_d);
        for &x in iq {
            let d = Iq::new(x.re * prev.re + x.im * prev.im, x.im * prev.re - x.re * prev.im);
            self.cells.push(d + prev_d);
            prev = x;
            prev_d = d;
        }
        (self.prev, self.prev_d) = (prev, prev_d);
        if let Some(x) = iq.first() {
            self.level += 0.05 * (x.norm_sqr() - self.level);
        }
        let mut out = Vec::new();
        while self.pos + LOOKAHEAD < self.cells.len() {
            let phase = self.pos & 1;
            let bit = (self.cells[self.pos].im > 0.0) as u64;
            let reg = (self.reg[phase] << 1) | bit;
            self.reg[phase] = reg;
            self.pos += 1;
            if self.skip > 0 {
                self.skip -= 1;
                continue;
            }
            // The two sync words are complements, so one count finds either.
            let off = ((reg & SYNC_MASK) ^ SYNC_DOWNLINK).count_ones();
            if off > SYNC_ERRORS && off < SYNC_LEN as u32 - SYNC_ERRORS {
                continue;
            }
            debug_assert_eq!(SYNC_DOWNLINK ^ SYNC_UPLINK, SYNC_MASK);
            if let Some((f, bits)) = self.burst(self.pos - 1, off <= SYNC_ERRORS) {
                out.push(f);
                self.skip = bits * SPB;
            }
        }
        // Moving what is kept costs as much as demodulating it, so do it
        // rarely. An even cut leaves the sample phases where they are.
        let cut = self.pos.saturating_sub(SYNC_LEN * SPB) & !1;
        if cut > 4 * LOOKAHEAD {
            self.cells.drain(..cut);
            self.iq.drain(..cut);
            self.pos -= cut;
        }
        out
    }

    /// Reads the burst whose sync word ends at cell `end`.
    fn burst(&self, end: usize, downlink: bool) -> Option<(UatFrame, usize)> {
        let sync = if downlink { SYNC_DOWNLINK } else { SYNC_UPLINK };
        // The sum over each tone's sync cells points at that tone; half way
        // between them is the carrier.
        let (mut one, mut zero) = (Iq::new(0.0, 0.0), Iq::new(0.0, 0.0));
        for i in 0..SYNC_LEN {
            let c = self.cells.get((end + i * SPB).checked_sub((SYNC_LEN - 1) * SPB)?)?;
            if sync >> (SYNC_LEN - 1 - i) & 1 == 1 {
                one += c;
            } else {
                zero += c;
            }
        }
        let dir = one / one.norm().max(1e-20) + zero / zero.norm().max(1e-20);
        // `dir` is the carrier's turn over one sample: cells are sums of
        // single steps.
        let turn = dir.conj() / dir.norm().max(1e-20);
        let nbits = if downlink { LONG_BITS } else { UPLINK_BITS };
        let soft = read_bits(&self.iq[end - SPB..end + (nbits + 1) * SPB + 1], turn);
        let power = (one.norm() + zero.norm()) / (2 * SYNC_LEN) as f32;
        let burst = Burst { soft, downlink, level_dbfs: 10.0 * power.max(1e-12).log10() };
        decode(&burst)
    }

    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }
}

/// Reads bits from `x`, which begins one bit before the first and ends one bit
/// after the last. The phase runs on from bit to bit, so each is judged with
/// its neighbours: of the eight ways three bits can go, the best with a `1` in
/// the middle against the best with a `0`. Worth 2 dB over one bit at a time.
fn read_bits(x: &[Iq], turn: Iq) -> Vec<f32> {
    // Phase over one sample at either tone: 0.3 of half a turn.
    let step = Iq::from_polar(1.0, -0.3 * std::f32::consts::PI);
    let mut rot = Iq::new(1.0, 0.0);
    let y: Vec<Iq> = x
        .iter()
        .map(|v| {
            let r = v * rot;
            rot *= turn;
            r
        })
        .collect();
    // Two steps' rotation, for a one and for a zero.
    let on = [(step * step).conj(), step * step];
    // Each bit's two samples turned back to its start, for each tone.
    let half: Vec<[Iq; 2]> =
        y[1..].as_chunks::<SPB>().0.iter().map(|s| [s[0] * step.conj() + s[1] * on[0], s[0] * step + s[1] * on[1]]).collect();
    (1..half.len() - 1)
        .map(|i| {
            let start = y[(i - 1) * SPB];
            let best = [0, 1].map(|b| {
                let mut most = 0f32;
                for c in [0, 1] {
                    let tail = half[i][b] + on[b] * half[i + 1][c];
                    for a in [0, 1] {
                        most = most.max((start + half[i - 1][a] + on[a] * tail).norm_sqr());
                    }
                }
                most.sqrt()
            });
            best[1] - best[0]
        })
        .collect()
}

/// The frame, and how many bits of the burst it took.
fn decode(b: &Burst) -> Option<(UatFrame, usize)> {
    let (message, errors, wire_bytes, payload) = if b.downlink {
        let bytes = b.bytes(fec::DOWNLINK_LONG_BLOCK);
        let c = fec::correct_downlink_soft(&bytes, &b.reliability(fec::DOWNLINK_LONG_BLOCK)).ok()?;
        let n = if c.payload.len() == fec::DOWNLINK_SHORT_DATA { fec::DOWNLINK_SHORT_BLOCK } else { bytes.len() };
        let m = UatMessage::Downlink(Box::new(UatDownlink::decode(&c.payload).ok()?));
        (m, c.errors, bytes[..n].to_vec(), c.payload)
    } else {
        let bytes = b.bytes(fec::UPLINK_FRAME_BYTES);
        let (data, errors) = fec::correct_uplink_soft(&bytes, &b.reliability(fec::UPLINK_FRAME_BYTES)).ok()?;
        let m = UatMessage::Uplink(Box::new(UatUplink::decode(&data).ok()?));
        (m, errors, bytes, data)
    };
    // All zeros is a valid codeword: silence, not a message.
    if payload.iter().all(|&x| x == 0) {
        return None;
    }
    let bits = wire_bytes.len() * 8;
    Some((UatFrame { message, errors, wire_bytes, payload, level_dbfs: b.level_dbfs }, bits))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xng_mode_uat::modulate::burst_iq;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn noise(&mut self) -> f32 {
            (self.next().to_le_bytes().iter().map(|&b| b as f32).sum::<f32>() - 1020.0) / 209.0
        }
    }

    /// Bursts with noise, 120 of them, half as long again apart.
    fn capture(downlink: bool, sigma: f32) -> Vec<Iq> {
        let mut r = Rng(7);
        let mut iq = Vec::new();
        for i in 0..120u64 {
            let frame = if downlink {
                let mut p: Vec<u8> = (0..fec::DOWNLINK_LONG_DATA).map(|_| r.next() as u8).collect();
                // Message type 1, address qualifier 0.
                p[0] = 0x08;
                p.extend(fec::encode_downlink_long(&p));
                p
            } else {
                let mut blocks = [[0u8; fec::UPLINK_BLOCK]; fec::UPLINK_BLOCKS_PER_FRAME];
                for b in &mut blocks {
                    let mut data: Vec<u8> = (0..fec::UPLINK_BLOCK_DATA).map(|_| r.next() as u8).collect();
                    data.extend(fec::encode_uplink_block(&data));
                    b.copy_from_slice(&data);
                }
                fec::interleave_uplink(&blocks)
            };
            let offset = (i as f64 - 60.0) * 50.0;
            iq.extend(vec![Iq::new(0.0, 0.0); 700 + (i as usize * 37) % 91]);
            iq.extend(burst_iq(&frame, downlink, RATE as f64, offset, 0.3));
        }
        iq.extend(vec![Iq::new(0.0, 0.0); LOOKAHEAD + 100]);
        iq.iter_mut().for_each(|x| *x += Iq::new(r.noise(), r.noise()) * sigma);
        iq
    }

    fn ours(iq: &[Iq]) -> usize {
        let mut d = UatDemod::default();
        // Odd sizes: the sample phases have to survive them.
        iq.chunks(4095).map(|c| d.process(c).len()).sum()
    }

    fn theirs(iq: &[Iq]) -> usize {
        let mut d = xng_mode_uat::UatChannelDecoder::new(RATE as f64).unwrap();
        iq.chunks(4096).map(|c| d.process(c).len()).sum()
    }

    #[test]
    fn clean_bursts_all_decode() {
        assert_eq!(ours(&capture(true, 0.02)), 120);
        assert_eq!(ours(&capture(false, 0.02)), 120);
    }

    #[test]
    fn weak_bursts_decode_nearly_as_often_as_with_xng() {
        for (downlink, sigma) in [(true, 0.15), (true, 0.17), (false, 0.13), (false, 0.15)] {
            let iq = capture(downlink, sigma);
            let (a, b) = (ours(&iq), theirs(&iq));
            println!("downlink {downlink} noise {sigma}: {a}, xng {b}");
            assert!(a * 10 >= b * 9, "downlink {downlink} noise {sigma}: {a}, xng {b}");
        }
    }

    #[test]
    fn noise_is_not_a_message() {
        let mut r = Rng(3);
        let iq: Vec<Iq> = (0..4_000_000).map(|_| Iq::new(r.noise(), r.noise()) * 0.1).collect();
        assert_eq!(ours(&iq), 0);
    }
}
