//! Error correction for both beacon generations.
//!
//! * First generation (C/S T.001): PDF-1 is a BCH(82,61) code (generator
//!   `GEN1`, shortened from BCH(127,106), corrects 3 errors) and PDF-2 a
//!   BCH(38,26) code (generator `GEN2`, shortened from BCH(63,51), corrects 2).
//!   Both are short enough to correct by syndrome lookup: the syndrome of every
//!   error pattern up to the code's weight is tabulated once.
//! * Second generation (C/S T.018): BCH(250,202), the narrow-sense t = 6 BCH
//!   code over GF(2^8) (primitive polynomial x^8+x^4+x^3+x^2+1) shortened from
//!   n = 255. Decoded with syndromes S1..S12, Berlekamp-Massey and a Chien
//!   search. The generator polynomial (T.018 Appendix B) is the product of the
//!   minimal polynomials of a^1, a^3, ..., a^11; a unit test checks that.
//!
//! Bits are `u8` 0/1, most significant (first transmitted) first.

use std::collections::HashMap;
use std::sync::OnceLock;

/// PDF-1 generator, x^21 + x^17 + ... + 1 (C/S T.001).
const GEN1: u128 = 0b1001101101100111100011;
/// PDF-2 generator, x^12 + x^10 + x^8 + x^5 + x^4 + x^3 + 1 (C/S T.001).
const GEN2: u128 = 0b1010100111001;
/// BCH(250,202) generator (C/S T.018 Appendix B), degree 48.
pub const SGB_GEN: u64 = 0x1C7E_B85D_F3C97;

/// Remainder of `word` (`nbits` long, MSB first) modulo `gen` (degree `deg`).
fn poly_rem(mut word: u128, nbits: u32, gen: u128, deg: u32) -> u128 {
    let mut i = nbits;
    while i > deg {
        i -= 1;
        if (word >> i) & 1 == 1 {
            word ^= gen << (i - deg);
        }
    }
    word
}

fn to_word(bits: &[u8]) -> u128 {
    bits.iter().fold(0u128, |w, &b| (w << 1) | (b & 1) as u128)
}

/// A short cyclic code corrected by syndrome table.
struct ShortCode {
    n: u32,
    gen: u128,
    deg: u32,
    /// syndrome -> error pattern (as a word over `n` bits)
    table: HashMap<u128, u128>,
}

impl ShortCode {
    fn new(n: u32, gen: u128, deg: u32, t: u32) -> Self {
        let mut table = HashMap::new();
        let single: Vec<u128> = (0..n).map(|i| poly_rem(1u128 << i, n, gen, deg)).collect();
        for a in 0..n {
            table.entry(single[a as usize]).or_insert(1u128 << a);
            if t < 2 {
                continue;
            }
            for b in (a + 1)..n {
                let s = single[a as usize] ^ single[b as usize];
                table.entry(s).or_insert((1u128 << a) | (1u128 << b));
                if t < 3 {
                    continue;
                }
                for c in (b + 1)..n {
                    let s3 = s ^ single[c as usize];
                    table.entry(s3).or_insert((1u128 << a) | (1u128 << b) | (1u128 << c));
                }
            }
        }
        // Lower weights were inserted first, so `or_insert` keeps the
        // minimum-weight pattern for a syndrome.
        Self { n, gen, deg, table }
    }

    /// Correct `bits` (exactly `n` long) in place. Returns the number of bits
    /// flipped, or `None` when the word is not within `t` of a codeword.
    fn correct(&self, bits: &mut [u8]) -> Option<u32> {
        debug_assert_eq!(bits.len() as u32, self.n);
        let word = to_word(bits);
        let syn = poly_rem(word, self.n, self.gen, self.deg);
        if syn == 0 {
            return Some(0);
        }
        let err = *self.table.get(&syn)?;
        for (i, b) in bits.iter_mut().enumerate() {
            let pos = self.n as usize - 1 - i;
            if (err >> pos) & 1 == 1 {
                *b ^= 1;
            }
        }
        Some(err.count_ones())
    }
}

fn pdf1() -> &'static ShortCode {
    static C: OnceLock<ShortCode> = OnceLock::new();
    C.get_or_init(|| ShortCode::new(82, GEN1, 21, 3))
}

fn pdf2() -> &'static ShortCode {
    static C: OnceLock<ShortCode> = OnceLock::new();
    C.get_or_init(|| ShortCode::new(38, GEN2, 12, 2))
}

/// Correct PDF-1 (T.001 bits 25-106: 61 data + 21 parity bits) in place.
pub fn correct_pdf1(bits: &mut [u8]) -> Option<u32> {
    pdf1().correct(bits)
}

/// Correct PDF-2 (T.001 bits 107-144: 26 data + 12 parity bits) in place.
pub fn correct_pdf2(bits: &mut [u8]) -> Option<u32> {
    pdf2().correct(bits)
}

// --------------------------------------------------------------------------
// GF(2^8) and BCH(250,202)
// --------------------------------------------------------------------------

struct Gf {
    exp: [u8; 512],
    log: [u8; 256],
}

fn gf() -> &'static Gf {
    static G: OnceLock<Gf> = OnceLock::new();
    G.get_or_init(|| {
        let mut exp = [0u8; 512];
        let mut log = [0u8; 256];
        let mut x: u16 = 1;
        for i in 0..255 {
            exp[i] = x as u8;
            log[x as usize] = i as u8;
            x <<= 1;
            if x & 0x100 != 0 {
                x ^= 0x11D;
            }
        }
        for i in 255..512 {
            exp[i] = exp[i - 255];
        }
        Gf { exp, log }
    })
}

impl Gf {
    fn mul(&self, a: u8, b: u8) -> u8 {
        if a == 0 || b == 0 {
            0
        } else {
            self.exp[self.log[a as usize] as usize + self.log[b as usize] as usize]
        }
    }
    fn inv(&self, a: u8) -> u8 {
        self.exp[255 - self.log[a as usize] as usize]
    }
    fn pow_alpha(&self, e: usize) -> u8 {
        self.exp[e % 255]
    }
}

/// Encode 202 information bits: returns the 48 parity bits.
pub fn sgb_parity(info: &[u8]) -> Vec<u8> {
    let mut rem: u64 = 0;
    for &b in info.iter().chain(std::iter::repeat_n(&0u8, 48)) {
        rem = (rem << 1) | (b & 1) as u64;
        if rem & (1u64 << 48) != 0 {
            rem ^= SGB_GEN;
        }
    }
    (0..48).map(|i| ((rem >> (47 - i)) & 1) as u8).collect()
}

/// Correct a 250-bit SGB codeword in place (up to 6 bit errors). Returns the
/// number of corrected bits, or `None` when the word is uncorrectable.
pub fn correct_sgb(bits: &mut [u8]) -> Option<u32> {
    const N: usize = 250;
    const T: usize = 6;
    if bits.len() != N {
        return None;
    }
    let g = gf();
    // bits[0] is the coefficient of x^249.
    let mut syn = [0u8; 2 * T + 1];
    let mut any = false;
    for (j, s) in syn.iter_mut().enumerate().skip(1) {
        let mut v = 0u8;
        for (i, &b) in bits.iter().enumerate() {
            if b & 1 == 1 {
                v ^= g.pow_alpha(j * (N - 1 - i));
            }
        }
        *s = v;
        any |= v != 0;
    }
    if !any {
        return Some(0);
    }
    // Berlekamp-Massey.
    let mut c = vec![0u8; 2 * T + 2];
    let mut b = vec![0u8; 2 * T + 2];
    c[0] = 1;
    b[0] = 1;
    let mut l = 0usize;
    let mut m = 1usize;
    let mut bb = 1u8;
    for n in 0..2 * T {
        let mut d = syn[n + 1];
        for i in 1..=l {
            d ^= g.mul(c[i], syn[n + 1 - i]);
        }
        if d == 0 {
            m += 1;
        } else if 2 * l <= n {
            let tmp = c.clone();
            let coef = g.mul(d, g.inv(bb));
            for i in 0..c.len() - m {
                c[i + m] ^= g.mul(coef, b[i]);
            }
            l = n + 1 - l;
            b = tmp;
            bb = d;
            m = 1;
        } else {
            let coef = g.mul(d, g.inv(bb));
            for i in 0..c.len() - m {
                c[i + m] ^= g.mul(coef, b[i]);
            }
            m += 1;
        }
    }
    if l == 0 || l > T {
        return None;
    }
    // Chien search over the 250 used positions: error at degree p when
    // C(a^-p) = 0.
    let mut found = Vec::with_capacity(l);
    for p in 0..N {
        let mut v = 0u8;
        for (i, &ci) in c.iter().enumerate().take(l + 1) {
            if ci != 0 {
                v ^= g.mul(ci, g.pow_alpha((255 - p % 255) * i % 255));
            }
        }
        if v == 0 {
            found.push(p);
        }
    }
    if found.len() != l {
        return None;
    }
    for p in &found {
        bits[N - 1 - p] ^= 1;
    }
    Some(l as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_bits(hex: &str, n: usize) -> Vec<u8> {
        let mut v: Vec<u8> = hex
            .chars()
            .flat_map(|c| {
                let d = c.to_digit(16).unwrap() as u8;
                (0..4).rev().map(move |k| (d >> k) & 1)
            })
            .collect();
        v.truncate(n);
        v
    }

    #[test]
    fn sgb_generator_is_narrow_sense_t6() {
        // Product of the minimal polynomials of a^1, a^3, ..., a^11 over
        // GF(2^8)/0x11D must equal the T.018 Appendix B generator.
        let g = gf();
        let mul_poly = |p: &[u8], q: &[u8]| {
            let mut r = vec![0u8; p.len() + q.len() - 1];
            for (i, &a) in p.iter().enumerate() {
                for (j, &b) in q.iter().enumerate() {
                    r[i + j] ^= g.mul(a, b);
                }
            }
            r
        };
        let mut gen = vec![1u8];
        let mut used = std::collections::HashSet::new();
        for e in 1..=12usize {
            if used.contains(&e) {
                continue;
            }
            let mut m = vec![1u8];
            let mut c = e;
            loop {
                used.insert(c);
                m = mul_poly(&m, &[g.pow_alpha(c), 1]);
                c = c * 2 % 255;
                if c == e {
                    break;
                }
            }
            gen = mul_poly(&gen, &m);
        }
        let as_int = gen.iter().rev().fold(0u64, |w, &b| (w << 1) | b as u64);
        assert_eq!(as_int, SGB_GEN);
    }

    #[test]
    fn sgb_appendix_b1_parity() {
        // C/S T.018 Appendix B.1 main field and its BCH parity.
        let info = hex_bits("00E608F4C986196188A047C000000000000FFFC0100C1A00960", 202);
        let par = sgb_parity(&info);
        assert_eq!(par, hex_bits("492A4FC57A49", 48));
    }

    #[test]
    fn sgb_corrects_up_to_six_errors() {
        let info = hex_bits("00E608F4C986196188A047C000000000000FFFC0100C1A00960", 202);
        let mut cw = info.clone();
        cw.extend(sgb_parity(&info));
        let good = cw.clone();
        for t in 0..=6usize {
            let mut w = good.clone();
            for k in 0..t {
                w[(k * 37 + 11) % 250] ^= 1;
            }
            assert_eq!(correct_sgb(&mut w), Some(t as u32), "t={t}");
            assert_eq!(w, good);
        }
        let mut w = good.clone();
        for k in 0..7 {
            w[k * 31 + 3] ^= 1;
        }
        let r = correct_sgb(&mut w);
        assert!(r.is_none() || w != good);
    }

    #[test]
    fn pdf_codes_correct() {
        // Compliance-kit PLB vector with PDF-2 (A3E7B10016150D364D8B3689C09437).
        let good = hex_bits("A3E7B10016150D364D8B3689C09437", 120);
        let mut w = good.clone();
        w[3] ^= 1;
        w[40] ^= 1;
        w[77] ^= 1;
        w[90] ^= 1;
        w[115] ^= 1;
        assert_eq!(correct_pdf1(&mut w[..82]), Some(3));
        assert_eq!(correct_pdf2(&mut w[82..120]), Some(2));
        assert_eq!(w, good);
    }
}
