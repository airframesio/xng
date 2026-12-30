//! NAVTEX, one message at a time. xng's channel decoder reports a message
//! again each time it grows, and keeps every bit it ever heard: fine for a
//! recording, not for a device that stays on. This waits for the end and then
//! forgets it. It also finds the characters again after a lost or doubled bit,
//! which there turns the rest of the message to garbage.

use crate::modes::Iq;
use xng_mode_navtex::{decode_symbols, demod, NavtexFrame, CHANNEL_RATE};

/// Look for messages this often: 5 s.
const SCAN: usize = 5 * CHANNEL_RATE as usize;
/// Bits in one scan.
const SCAN_BITS: usize = 500;
/// Share of proper characters (four ones in seven bits) below which there is
/// no signal any more. Noise makes a quarter.
const SIGNAL: f32 = 0.6;
/// Bits kept while no message has begun: enough for its phasing signal and
/// header.
const IDLE_BITS: usize = 3_000;
/// Longest message, 20 minutes. NAVTEX slots are 10.
const MAX_BITS: usize = 120_000;

pub struct Navtex {
    demod: demod::FskDemod,
    bits: Vec<u8>,
    unscanned: usize,
    /// The message so far.
    current: Option<NavtexFrame>,
}

impl Default for Navtex {
    fn default() -> Self {
        Self { demod: demod::FskDemod::new(), bits: Vec::new(), unscanned: 0, current: None }
    }
}

impl Navtex {
    /// `iq` at xng's NAVTEX channel rate.
    pub fn process(&mut self, iq: &[Iq]) -> Vec<NavtexFrame> {
        self.demod.process(iq, &mut self.bits);
        self.unscanned += iq.len();
        if self.unscanned < SCAN {
            return Vec::new();
        }
        self.unscanned = 0;
        // Without a signal nothing follows but garbage.
        let recent = self.bits.len().saturating_sub(SCAN_BITS);
        if !(0..7).any(|phase| proper(&demod::pack_codes(&self.bits[recent..], phase)) > SIGNAL) {
            let old = self.bits.len().saturating_sub(IDLE_BITS);
            self.bits.drain(..old);
            if let Some(f) = self.current.take() {
                self.bits.clear();
                return vec![f];
            }
        }
        // Which of seven bits begins a character is unknown: the right guess
        // reads the most text.
        let best = (0..7)
            .filter_map(|phase| {
                let symbols = characters(&self.bits, phase);
                let message = decode_symbols(&symbols, None).filter(|m| m.header_ok)?;
                Some(NavtexFrame { message, symbols })
            })
            .max_by_key(|f| f.message.text.len());
        if best.as_ref().is_some_and(|f| f.message.end_ok || self.bits.len() > MAX_BITS) {
            self.bits.clear();
            self.current = None;
            return best.into_iter().collect();
        }
        // A signal that goes on without a message, such as endless phasing.
        if best.is_none() {
            let old = self.bits.len().saturating_sub(IDLE_BITS);
            self.bits.drain(..old);
        }
        self.current = best;
        Vec::new()
    }

    pub fn level_dbfs(&self) -> f32 {
        self.demod.level_dbfs()
    }
}

fn proper(codes: &[u8]) -> f32 {
    codes.iter().filter(|c| c.count_ones() == 4).count() as f32 / codes.len().max(1) as f32
}

/// Cuts bits into characters from `start`, stepping over when they stop being
/// proper ones and a neighbouring cut makes them so.
fn characters(bits: &[u8], start: usize) -> Vec<u8> {
    const LOOK: usize = 12 * 7;
    let quality = |at: usize| match bits.get(at..at + LOOK) {
        Some(b) => proper(&demod::pack_codes(b, 0)),
        None => 0.0,
    };
    let mut out = Vec::with_capacity(bits.len() / 7);
    let mut at = start;
    while at + 7 <= bits.len() {
        if out.len() >= 3 && quality(at) < 0.5 {
            // The nearest first: a slip is nearly always one bit.
            if let Some(better) = [at + 1, at - 1, at + 2, at - 2, at + 3, at - 3].into_iter().find(|&a| quality(a) > 0.8) {
                at = better;
            }
        }
        out.extend(demod::pack_codes(&bits[at..at + 7], 0));
        at += 7;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signal_without_a_message_does_not_fill_memory() {
        // Proper characters for two minutes, never a header.
        let mut n = Navtex::default();
        let per_bit = CHANNEL_RATE as usize / 100;
        let (mut phase, mut most) = (0f32, 0);
        for bit in [1, 1, 1, 1, 0, 0, 0].iter().cycle().take(12_000) {
            let step = std::f32::consts::TAU * if *bit == 1 { 85.0 } else { -85.0 } / CHANNEL_RATE as f32;
            let iq: Vec<Iq> = (0..per_bit)
                .map(|_| {
                    phase = (phase + step) % std::f32::consts::TAU;
                    Iq::from_polar(0.5, phase)
                })
                .collect();
            assert!(n.process(&iq).is_empty());
            most = most.max(n.bits.len());
        }
        let last = &n.bits[n.bits.len() - 500..];
        assert!((0..7).any(|p| proper(&demod::pack_codes(last, p)) > SIGNAL), "heard as a signal");
        assert!(most <= IDLE_BITS + 2 * SCAN_BITS, "kept {most} bits");
    }
}
