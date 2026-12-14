//! The (174,91) LDPC code shared by FT8 and FT4: CRC-14, encoder, belief
//! propagation and ordered-statistics decoding.
//!
//! A codeword is 77 message bits, 14 CRC bits and 83 parity bits. Soft
//! inputs are log-likelihood ratios with **positive meaning bit 1**.

use crate::tables::{COL_CHECKS, GENERATOR, ROW_BITS};
use std::sync::OnceLock;

/// Codeword length.
pub const N: usize = 174;
/// Message + CRC bits.
pub const K: usize = 91;
/// Parity checks.
pub const M: usize = 83;

/// CRC-14 of the 77 message bits (held in the low 77 bits of `msg`, first
/// bit most significant). The CRC runs over the message zero-extended to 82
/// bits, polynomial 0x2757.
pub fn crc14(msg: u128) -> u16 {
    const POLY: u32 = 0x2757;
    let mut reg: u32 = 0;
    // 77 message bits, 5 zero bits, then 14 flush bits.
    for i in 0..(82 + 14) {
        let bit = if i < 77 {
            ((msg >> (76 - i)) & 1) as u32
        } else {
            0
        };
        reg = (reg << 1) | bit;
        if reg & (1 << 14) != 0 {
            reg ^= POLY | (1 << 14);
        }
    }
    (reg & 0x3fff) as u16
}

/// Append the CRC to a 77-bit message: the 91-bit word the LDPC code carries.
pub fn with_crc(msg77: u128) -> u128 {
    (msg77 << 14) | crc14(msg77) as u128
}

/// Encode a 91-bit word into the 174 codeword bits.
pub fn encode(word91: u128) -> [u8; N] {
    let mut cw = [0u8; N];
    for (i, b) in cw.iter_mut().take(K).enumerate() {
        *b = ((word91 >> (K - 1 - i)) & 1) as u8;
    }
    for (i, g) in GENERATOR.iter().enumerate() {
        cw[K + i] = ((word91 & g).count_ones() & 1) as u8;
    }
    cw
}

/// The 91-bit word at the front of a codeword.
pub fn word_of(cw: &[u8; N]) -> u128 {
    cw.iter().take(K).fold(0u128, |a, &b| (a << 1) | b as u128)
}

/// True when the CRC inside a 91-bit word matches its message.
pub fn crc_ok(word91: u128) -> bool {
    crc14(word91 >> 14) == (word91 & 0x3fff) as u16
}

/// Number of unsatisfied parity checks.
pub fn parity_errors(cw: &[u8; N]) -> usize {
    ROW_BITS
        .iter()
        .filter(|row| {
            row.iter()
                .filter(|&&b| b != 255)
                .fold(0u8, |a, &b| a ^ cw[b as usize])
                != 0
        })
        .count()
}

/// A decoded codeword and how hard it was to reach.
#[derive(Debug, Clone)]
pub struct Decoded {
    pub word91: u128,
    pub codeword: [u8; N],
    /// Channel bits that disagree with the hard decisions of the input.
    pub hard_errors: u32,
    /// Sum of |LLR| over the disagreeing bits, divided by the sum over all
    /// bits: 0 is a perfect match.
    pub distance: f32,
    /// True when ordered-statistics decoding (not belief propagation) found it.
    pub osd: bool,
    /// Ordered statistics only: soft distance of the runner-up codeword
    /// divided by the winner's (1 = a tie; large = an unambiguous winner).
    pub margin: f32,
}

/// Hard errors and normalised soft distance of a codeword against soft bits.
pub fn distance_to(llr: &[f32; N], cw: &[u8; N]) -> (u32, f32) {
    let d = finish(llr, *cw, false);
    (d.hard_errors, d.distance)
}

fn finish(llr: &[f32; N], cw: [u8; N], osd: bool) -> Decoded {
    let mut hard = 0;
    let mut d = 0.0;
    let mut tot = 0.0;
    for i in 0..N {
        let a = llr[i].abs();
        tot += a;
        if (llr[i] > 0.0) as u8 != cw[i] {
            hard += 1;
            d += a;
        }
    }
    Decoded {
        word91: word_of(&cw),
        codeword: cw,
        hard_errors: hard,
        distance: d / tot.max(1e-9),
        osd,
        margin: f32::INFINITY,
    }
}

#[inline]
fn fast_tanh(x: f32) -> f32 {
    // Rational approximation, exact enough for message passing.
    if x < -4.97 {
        return -1.0;
    }
    if x > 4.97 {
        return 1.0;
    }
    let x2 = x * x;
    let a = x * (135135.0 + x2 * (17325.0 + x2 * (378.0 + x2)));
    let b = 135135.0 + x2 * (62370.0 + x2 * (3150.0 + x2 * 28.0));
    a / b
}

#[inline]
fn fast_atanh(x: f32) -> f32 {
    let x = x.clamp(-0.999_999, 0.999_999);
    0.5 * ((1.0 + x) / (1.0 - x)).ln()
}

/// Sum-product belief propagation. Returns the codeword when every parity
/// check and the CRC hold. `max_iter` bounds the iterations; the decoder
/// also gives up early when the count of failing checks stops falling.
pub fn bp_decode(llr: &[f32; N], max_iter: usize) -> Option<Decoded> {
    bp_decode_snap(llr, max_iter, None)
}

/// [`bp_decode`], also handing back the bit posteriors summed over the
/// first one, two and three iterations. When belief propagation fails,
/// these are a better starting point for [`osd_decode`] than the channel
/// values: the parity checks have already pulled some wrong bits back.
pub fn bp_decode_snap(
    llr: &[f32; N],
    max_iter: usize,
    mut snaps: Option<&mut Vec<[f32; N]>>,
) -> Option<Decoded> {
    let mut zsum = [0f32; N];
    // Messages bit -> check, indexed [check][slot].
    let mut toc = [[0f32; 7]; M];
    let mut tov = [[0f32; 3]; N];
    // Slot of bit n inside each of its checks.
    static SLOT: OnceLock<[[u8; 3]; N]> = OnceLock::new();
    let slot = SLOT.get_or_init(|| {
        let mut s = [[0u8; 3]; N];
        for n in 0..N {
            for (j, &m) in COL_CHECKS[n].iter().enumerate() {
                s[n][j] = ROW_BITS[m as usize]
                    .iter()
                    .position(|&b| b as usize == n)
                    .unwrap() as u8;
            }
        }
        s
    });
    for n in 0..N {
        for j in 0..3 {
            toc[COL_CHECKS[n][j] as usize][slot[n][j] as usize] = llr[n];
        }
    }
    let mut cw = [0u8; N];
    let mut best_fail = usize::MAX;
    let mut stall = 0;
    for iter in 0..=max_iter {
        // Posterior and hard decision.
        for n in 0..N {
            let z = llr[n] + tov[n][0] + tov[n][1] + tov[n][2];
            cw[n] = (z > 0.0) as u8;
            zsum[n] += z;
        }
        if (1..=3).contains(&iter) {
            if let Some(s) = snaps.as_deref_mut() {
                s.push(zsum);
            }
        }
        let fails = parity_errors(&cw);
        if fails == 0 {
            let w = word_of(&cw);
            if crc_ok(w) {
                return Some(finish(llr, cw, false));
            }
            return None;
        }
        if iter == max_iter {
            break;
        }
        if fails < best_fail {
            best_fail = fails;
            stall = 0;
        } else {
            stall += 1;
            if stall >= 5 || (iter >= 10 && fails > 15) {
                break;
            }
        }
        // Bit -> check.
        if iter > 0 {
            for n in 0..N {
                let z = llr[n] + tov[n][0] + tov[n][1] + tov[n][2];
                for j in 0..3 {
                    toc[COL_CHECKS[n][j] as usize][slot[n][j] as usize] = z - tov[n][j];
                }
            }
        }
        // Check -> bit.
        for m in 0..M {
            let row = &ROW_BITS[m];
            let deg = if row[6] == 255 { 6 } else { 7 };
            let mut t = [0f32; 7];
            for k in 0..deg {
                t[k] = fast_tanh(-0.5 * toc[m][k]);
            }
            for k in 0..deg {
                let mut p = 1.0f32;
                for (q, &tq) in t.iter().enumerate().take(deg) {
                    if q != k {
                        p *= tq;
                    }
                }
                let n = row[k] as usize;
                let j = COL_CHECKS[n].iter().position(|&c| c as usize == m).unwrap();
                tov[n][j] = -2.0 * fast_atanh(p);
            }
        }
    }
    None
}

/// 174 bits in three words, bit `i` at word `i / 64`, position `i % 64`.
type Row = [u64; 3];

/// Generator of the (174,77) code formed by the CRC and the LDPC code
/// together: row `i` is the codeword of the message with only bit `i` set.
fn generator77() -> &'static [Row; 77] {
    static G: OnceLock<[Row; 77]> = OnceLock::new();
    G.get_or_init(|| {
        let mut g = [[0u64; 3]; 77];
        for (i, row) in g.iter_mut().enumerate() {
            let cw = encode(with_crc(1u128 << (76 - i)));
            for (b, &v) in cw.iter().enumerate() {
                if v != 0 {
                    row[b / 64] |= 1 << (b % 64);
                }
            }
        }
        g
    })
}

/// Ordered-statistics decoding over the (174,77) code (CRC included, so
/// every result passes the CRC by construction).
///
/// Bits are ranked by |LLR|, the generator is reduced so that the 77 most
/// reliable independent bits form the information set, and codewords within
/// `order` flips of their hard decisions are compared by soft distance.
/// `order` 0..=3; order 3 only flips within the least reliable `span3` bits
/// of the information set.
pub fn osd_decode(llr: &[f32; N], order: usize, span3: usize) -> Decoded {
    const KK: usize = 77;
    let mut idx: [usize; N] = std::array::from_fn(|i| i);
    idx.sort_unstable_by(|&a, &b| llr[b].abs().total_cmp(&llr[a].abs()));
    // Permuted generator: column j of the working matrix is original bit idx[j].
    let g0 = generator77();
    let mut g = [[0u64; 3]; KK];
    for (r, row) in g.iter_mut().enumerate() {
        for (j, &o) in idx.iter().enumerate() {
            if (g0[r][o / 64] >> (o % 64)) & 1 != 0 {
                row[j / 64] |= 1 << (j % 64);
            }
        }
    }
    // Gaussian elimination, swapping in later columns when one is dependent.
    let mut perm: [usize; N] = std::array::from_fn(|i| i); // working column -> sorted column
    let mut col = 0;
    for r in 0..KK {
        // Find a column >= col with a pivot in rows r.. .
        let mut c = col;
        let piv = loop {
            if let Some(p) = (r..KK).find(|&p| (g[p][c / 64] >> (c % 64)) & 1 != 0) {
                break p;
            }
            c += 1;
        };
        g.swap(r, piv);
        if c != r {
            // Swap working columns r and c in every row.
            for row in g.iter_mut() {
                let br = (row[r / 64] >> (r % 64)) & 1;
                let bc = (row[c / 64] >> (c % 64)) & 1;
                if br != bc {
                    row[r / 64] ^= 1 << (r % 64);
                    row[c / 64] ^= 1 << (c % 64);
                }
            }
            perm.swap(r, c);
        }
        let pr = g[r];
        for (p, row) in g.iter_mut().enumerate() {
            if p != r && (row[r / 64] >> (r % 64)) & 1 != 0 {
                row[0] ^= pr[0];
                row[1] ^= pr[1];
                row[2] ^= pr[2];
            }
        }
        col = r + 1;
    }
    // Reliabilities and hard decisions in working order.
    let mut rel = [0f32; N];
    let mut hard: Row = [0; 3];
    for j in 0..N {
        let o = idx[perm[j]];
        rel[j] = llr[o].abs();
        if llr[o] > 0.0 {
            hard[j / 64] |= 1 << (j % 64);
        }
    }
    // Order-0 codeword: re-encode the information set's hard decisions.
    let mut c0: Row = [0; 3];
    for (r, row) in g.iter().enumerate() {
        if (hard[r / 64] >> (r % 64)) & 1 != 0 {
            c0[0] ^= row[0];
            c0[1] ^= row[1];
            c0[2] ^= row[2];
        }
    }
    let e0 = [c0[0] ^ hard[0], c0[1] ^ hard[1], c0[2] ^ hard[2]];
    let dist = |e: &Row, limit: f32| -> f32 {
        let mut d = 0.0;
        for (w, &word) in e.iter().enumerate() {
            let mut x = word;
            while x != 0 {
                let b = x.trailing_zeros() as usize;
                d += rel[w * 64 + b];
                x &= x - 1;
            }
            if d >= limit {
                return d;
            }
        }
        d
    };
    let mut best_e = e0;
    let mut best_d = dist(&e0, f32::INFINITY);
    let mut second_d = f32::INFINITY;
    let mut consider = |e: Row| {
        let d = dist(&e, second_d);
        if d < best_d {
            second_d = best_d;
            best_d = d;
            best_e = e;
        } else if d < second_d {
            second_d = d;
        }
    };
    if order >= 1 {
        for i in 0..KK {
            let ei = [e0[0] ^ g[i][0], e0[1] ^ g[i][1], e0[2] ^ g[i][2]];
            consider(ei);
            if order >= 2 {
                for j in (i + 1)..KK {
                    let eij = [ei[0] ^ g[j][0], ei[1] ^ g[j][1], ei[2] ^ g[j][2]];
                    consider(eij);
                    if order >= 3 && i >= KK - span3 {
                        for row in g.iter().take(KK).skip(j + 1) {
                            consider([eij[0] ^ row[0], eij[1] ^ row[1], eij[2] ^ row[2]]);
                        }
                    }
                }
            }
        }
    }
    let mut cw = [0u8; N];
    for j in 0..N {
        let bit = ((best_e[j / 64] ^ hard[j / 64]) >> (j % 64)) & 1;
        cw[idx[perm[j]]] = bit as u8;
    }
    let mut out = finish(llr, cw, true);
    out.margin = second_d / best_d.max(1e-9);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(s: &str) -> u128 {
        s.bytes().fold(0u128, |a, b| (a << 1) | (b - b'0') as u128)
    }

    // `ft8code "CQ K1ABC FN42"` (WSJT-X 2.7.0): message, CRC and parity bits.
    const MSG: &str =
        "00000000000000000000000000100000010011011110111100011010100010100001100110001";
    const CRC: &str = "00101100101110";
    const PAR: &str =
        "10101000001001000110111100001111000000111010010110111110100110100100001010010100110";

    #[test]
    fn crc_and_parity_match_wsjtx() {
        let m = bits(MSG);
        assert_eq!(crc14(m), bits(CRC) as u16);
        let cw = encode(with_crc(m));
        let par: String = cw[K..].iter().map(|&b| (b'0' + b) as char).collect();
        assert_eq!(par, PAR);
        assert_eq!(parity_errors(&cw), 0);
    }

    fn noisy(cw: &[u8; N], sigma: f32, seed: u64) -> [f32; N] {
        let mut s = seed;
        let mut rnd = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 11) as f32 / (1u64 << 53) as f32
        };
        let mut llr = [0f32; N];
        for i in 0..N {
            let g = (-2.0 * rnd().max(1e-9).ln()).sqrt() * (std::f32::consts::TAU * rnd()).cos();
            let x = if cw[i] == 1 { 1.0 } else { -1.0 } + sigma * g;
            llr[i] = 2.0 * x / (sigma * sigma);
        }
        llr
    }

    #[test]
    fn bp_and_osd_recover_noisy_codewords() {
        let m = bits(MSG);
        let cw = encode(with_crc(m));
        let mut bp_ok = 0;
        let mut osd_ok = 0;
        for seed in 1..=40u64 {
            let llr = noisy(&cw, 0.7, seed * 7919);
            if let Some(d) = bp_decode(&llr, 30) {
                assert_eq!(d.word91 >> 14, m);
                bp_ok += 1;
            }
            let d = osd_decode(&llr, 2, 0);
            assert!(crc_ok(d.word91));
            if d.word91 >> 14 == m {
                osd_ok += 1;
            }
        }
        assert!(bp_ok >= 20, "bp {bp_ok}");
        assert!(osd_ok >= bp_ok, "osd {osd_ok} < bp {bp_ok}");
    }
}
