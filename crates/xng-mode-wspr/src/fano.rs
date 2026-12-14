//! Sequential (Fano) decoding of the WSPR convolutional code.
//!
//! With constraint length 32 the code has far too many states for the
//! Viterbi algorithm, so the code tree is searched instead: follow the
//! likeliest branch while the path metric stays above a threshold, back up
//! and try the other branch when it does not, and lower the threshold when
//! there is nowhere left to go. This is the textbook Fano algorithm, written
//! from its description.

use crate::protocol::{NBITS, NSYM, NTAIL, POLY1, POLY2};

/// Result of a completed search.
#[derive(Debug, Clone, Copy)]
pub struct Path {
    /// The 50 message bits, first bit highest.
    pub msg: u64,
    /// Final path metric.
    pub metric: f32,
    /// Forward and backward moves used.
    pub moves: u32,
}

/// Decode from the log-likelihood ratios of the 162 coded bits in encoder
/// order (positive means 1). `max_moves` bounds the search; `None` when it
/// runs out, which is what happens on noise and on signals too weak.
pub fn decode(llr: &[f32; NSYM], delta: f32, max_moves: u32) -> Option<Path> {
    decode_biased(llr, delta, 0.5, max_moves)
}

/// As [`decode`], with the per-bit bias (nominally the code rate) given.
pub fn decode_biased(llr: &[f32; NSYM], delta: f32, bias: f32, max_moves: u32) -> Option<Path> {
    decode_from(llr, delta, bias, max_moves, false)
}

/// As [`decode_biased`], from either end of the message. The encoder
/// starts and ends with its register empty, so the coded bits read
/// backwards are a code of the same kind (the taps in reverse order) and
/// the same search runs on them. A stretch of bad symbols near the start
/// costs a forward search most of its moves and a backward one few, and
/// the other way round.
pub fn decode_from(
    llr: &[f32; NSYM],
    delta: f32,
    bias: f32,
    max_moves: u32,
    backward: bool,
) -> Option<Path> {
    let (p1, p2) = if backward {
        (POLY1.reverse_bits(), POLY2.reverse_bits())
    } else {
        (POLY1, POLY2)
    };
    let branch = |reg: u32| {
        (
            ((reg & p1).count_ones() & 1) as u8,
            ((reg & p2).count_ones() & 1) as u8,
        )
    };
    // Branch metric of a coded bit: log2 of P(received | bit) over
    // P(received), less the code rate. For a likelihood ratio L that is
    // 1 - log2(1 + exp(-L)) for a 1 and 1 - log2(1 + exp(L)) for a 0.
    let rate = bias;
    let mut m = [[0f32; 2]; NSYM];
    for (i, slot) in m.iter_mut().enumerate() {
        // Backwards, pair `s` is the forward pair `80 - s`.
        let l = if backward {
            llr[2 * (NTAIL - 1 - i / 2) + (i & 1)]
        } else {
            llr[i]
        };
        let soft = |x: f32| {
            if x > 30.0 {
                x / std::f32::consts::LN_2
            } else {
                (1.0 + x.exp()).log2()
            }
        };
        slot[1] = 1.0 - soft(-l) - rate;
        slot[0] = 1.0 - soft(l) - rate;
    }
    // Node i is reached after i bits. reg[i] is the encoder register there,
    // gamma[i] the path metric, pick[i] which of the two branches leaving
    // node i is being followed (0 = the better one), first[i] the bit of
    // the better branch.
    let mut reg = [0u32; NTAIL + 1];
    let mut gamma = [0f32; NTAIL + 1];
    let mut pick = [0u8; NTAIL + 1];
    let mut cost = [[0f32; 2]; NTAIL + 1];
    let mut first = [0u8; NTAIL + 1];
    let expand =
        |i: usize, r: u32, cost: &mut [[f32; 2]; NTAIL + 1], first: &mut [u8; NTAIL + 1]| {
            let bm = |bit: u32| {
                let (a, b) = branch((r << 1) | bit);
                m[2 * i][a as usize] + m[2 * i + 1][b as usize]
            };
            let (m0, m1) = (bm(0), if i < NBITS { bm(1) } else { f32::NEG_INFINITY });
            if m1 > m0 {
                first[i] = 1;
                cost[i] = [m1, m0];
            } else {
                first[i] = 0;
                cost[i] = [m0, m1];
            }
        };
    let mut t = 0f32;
    let mut i = 0usize;
    let mut moves = 0u32;
    expand(0, 0, &mut cost, &mut first);
    loop {
        moves += 1;
        if moves > max_moves {
            return None;
        }
        let ahead = gamma[i] + cost[i][pick[i] as usize];
        if ahead >= t {
            // Forward. On a first visit, raise the threshold as far as it goes.
            if gamma[i] < t + delta {
                while ahead >= t + delta {
                    t += delta;
                }
            }
            let bit = (first[i] ^ pick[i]) as u32;
            reg[i + 1] = (reg[i] << 1) | bit;
            gamma[i + 1] = ahead;
            i += 1;
            if i == NTAIL {
                break;
            }
            pick[i] = 0;
            let r = reg[i];
            expand(i, r, &mut cost, &mut first);
            continue;
        }
        // Cannot go forward: back up until a node with an untried branch.
        loop {
            if i == 0 || gamma[i - 1] < t {
                t -= delta;
                pick[i] = 0;
                break;
            }
            i -= 1;
            if pick[i] == 0 && i < NBITS {
                pick[i] = 1;
                break;
            }
        }
    }
    // The register at node 50 holds the last 32 message bits; the first 18
    // are read off the path.
    let mut msg = 0u64;
    for k in 0..NBITS {
        msg = (msg << 1) | (reg[k + 1] & 1) as u64;
    }
    if backward {
        // The path is the message last bit first.
        msg = msg.reverse_bits() >> (64 - NBITS);
    }
    Some(Path {
        msg,
        metric: gamma[NTAIL],
        moves,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{encode, interleave_order};

    fn llrs(msg: u64, sigma: f32, seed: u64) -> [f32; NSYM] {
        let data = encode(msg);
        let order = interleave_order();
        let mut s = seed;
        let mut rnd = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 11) as f64 / (1u64 << 53) as f64) as f32
        };
        let mut out = [0f32; NSYM];
        for p in 0..NSYM {
            let g = (-2.0 * rnd().max(1e-9).ln()).sqrt() * (std::f32::consts::TAU * rnd()).cos();
            let x = if data[order[p]] == 1 { 1.0 } else { -1.0 } + sigma * g;
            out[p] = 2.0 * x / (sigma * sigma);
        }
        out
    }

    #[test]
    fn recovers_noisy_messages() {
        let msg = 0x3_DC30_8E2C_3465 & ((1u64 << 50) - 1);
        let mut ok = 0;
        for seed in 1..=30u64 {
            if let Some(p) = decode(&llrs(msg, 0.9, seed * 977), 1.0, 200_000) {
                assert_eq!(p.msg, msg);
                ok += 1;
            }
        }
        assert!(ok >= 25, "{ok}");
    }

    #[test]
    fn backward_search_finds_the_same_message() {
        let msg = 0x1_5A5A_0F0F_3C3C & ((1u64 << 50) - 1);
        for seed in 1..=10u64 {
            let l = llrs(msg, 0.7, seed * 131);
            let p = decode_from(&l, 1.0, 0.5, 200_000, true).expect("decodes");
            assert_eq!(p.msg, msg);
        }
    }

    #[test]
    fn gives_up_on_noise() {
        let mut found = 0;
        for seed in 1..=20u64 {
            let mut l = llrs(0, 0.9, seed * 31);
            // Pure noise: remove the signal (every coded bit of message 0 is 0).
            for x in l.iter_mut() {
                *x += 2.0 / 0.81;
            }
            if decode(&l, 1.0, 20_000).is_some() {
                found += 1;
            }
        }
        assert!(found <= 2, "{found}");
    }
}
