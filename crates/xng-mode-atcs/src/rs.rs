//! The ATCS radio link block code: an "offset" Reed-Solomon (16,12) code
//! over GF(32) (AAR S-5800 radio link FEC).
//!
//! * 5-bit symbols, field built on x^5 + x^2 + 1 with alpha = x.
//! * Generator g(x) = (x - a^14)(x - a^15)(x - a^16)(x - a^17)
//!   = x^4 + 0A x^3 + 1D x^2 + 0A x + 01.
//! * Systematic: data symbols are the coefficients of x^15..x^4, parity the
//!   remainder of that polynomial mod g(x) (x^3..x^0).
//! * Every code symbol is XORed with a fixed 16-symbol offset before it is
//!   sent, so an all-zero block never goes on air as all zeros.
//! * On air the symbols go x^15 first down to x^0, each least significant
//!   bit first.
//!
//! [`decode`] corrects up to two symbol errors per block (Peterson's
//! direct solution for t = 2) and reports failure when the block has more.

/// Field polynomial x^5 + x^2 + 1.
const POLY: u8 = 0x25;
/// Generator coefficients g0..g4.
const GEN: [u8; 5] = [0x01, 0x0A, 0x1D, 0x0A, 0x01];
/// First root exponent of the generator (roots a^14..a^17).
const FIRST_ROOT: usize = 14;
/// Offset XORed onto code symbol i (coefficient of x^i).
pub const OFFSET: [u8; 16] = [
    0x1C, 0x12, 0x13, 0x0E, 0x1F, 0x06, 0x16, 0x1C, 0x16, 0x1C, 0x16, 0x1C, 0x01, 0x06, 0x1C, 0x0C,
];

struct Gf {
    exp: [u8; 62],
    log: [u8; 32],
}

const fn tables() -> Gf {
    let mut exp = [0u8; 62];
    let mut log = [0u8; 32];
    let mut x: u8 = 1;
    let mut i = 0;
    while i < 31 {
        exp[i] = x;
        exp[i + 31] = x;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x20 != 0 {
            x ^= POLY;
        }
        i += 1;
    }
    Gf { exp, log }
}

static GF: Gf = tables();

#[inline]
fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        GF.exp[GF.log[a as usize] as usize + GF.log[b as usize] as usize]
    }
}

#[inline]
fn inv(a: u8) -> u8 {
    GF.exp[(31 - GF.log[a as usize] as usize) % 31]
}

#[inline]
fn pow_a(e: usize) -> u8 {
    GF.exp[e % 31]
}

/// Parity of 12 data symbols given in send order (coefficient of x^15
/// first). Returns the parity in send order (x^3 first). No offset.
pub fn parity(data: &[u8; 12]) -> [u8; 4] {
    let mut r = [0u8; 16];
    for (k, &d) in data.iter().enumerate() {
        r[15 - k] = d & 0x1F;
    }
    for i in (4..16).rev() {
        let f = r[i];
        if f != 0 {
            for (j, &g) in GEN.iter().enumerate() {
                r[i - 4 + j] ^= mul(f, g);
            }
        }
    }
    [r[3], r[2], r[1], r[0]]
}

/// Encode 12 data symbols into the 16 on-air symbols (send order, offset
/// applied).
pub fn encode(data: &[u8; 12]) -> [u8; 16] {
    let p = parity(data);
    let mut out = [0u8; 16];
    out[..12].copy_from_slice(data);
    out[12..].copy_from_slice(&p);
    for (k, s) in out.iter_mut().enumerate() {
        *s ^= OFFSET[15 - k];
    }
    out
}

fn syndromes(c: &[u8; 16]) -> [u8; 4] {
    let mut s = [0u8; 4];
    for (j, sj) in s.iter_mut().enumerate() {
        let root = FIRST_ROOT + j;
        let mut acc = 0u8;
        for (i, &ci) in c.iter().enumerate() {
            if ci != 0 {
                acc ^= GF.exp[(GF.log[ci as usize] as usize + root * i) % 31];
            }
        }
        *sj = acc;
    }
    s
}

/// Decode 16 received symbols (send order, offset still applied). Returns
/// the 12 data symbols (send order) and the number of symbols corrected,
/// or `None` when the block has more errors than the code can fix.
pub fn decode(rx: &[u8; 16]) -> Option<([u8; 12], usize)> {
    // c[i] = coefficient of x^i with the offset removed.
    let mut c = [0u8; 16];
    for (k, &s) in rx.iter().enumerate() {
        c[15 - k] = (s & 0x1F) ^ OFFSET[15 - k];
    }
    let s = syndromes(&c);
    let mut fixed = 0;
    if s.iter().any(|&x| x != 0) {
        let [s0, s1, s2, s3] = s;
        let det = mul(s0, s2) ^ mul(s1, s1);
        let locs: Vec<usize> = if det != 0 {
            let di = inv(det);
            let l2 = mul(mul(s1, s3) ^ mul(s2, s2), di);
            let l1 = mul(mul(s1, s2) ^ mul(s0, s3), di);
            // Roots of 1 + l1 x + l2 x^2 at x = a^-i mark error position i.
            let locs: Vec<usize> = (0..16)
                .filter(|&i| 1 ^ mul(l1, pow_a(31 - i)) ^ mul(l2, pow_a(2 * (31 - i))) == 0)
                .collect();
            if locs.len() != 2 {
                return None;
            }
            locs
        } else {
            if s0 == 0 || s1 == 0 {
                return None;
            }
            let i = GF.log[mul(s1, inv(s0)) as usize] as usize;
            if i >= 16 {
                return None;
            }
            vec![i]
        };
        // Error values from S_j = sum Y_k X_k^(14 + j).
        if let [a] = locs[..] {
            c[a] ^= mul(s0, inv(pow_a(FIRST_ROOT * a)));
        } else {
            let (a, b) = (locs[0], locs[1]);
            let (xa, xb) = (pow_a(FIRST_ROOT * a), pow_a(FIRST_ROOT * b));
            let (xa1, xb1) = (mul(xa, pow_a(a)), mul(xb, pow_a(b)));
            let d = mul(xa, xb1) ^ mul(xb, xa1);
            if d == 0 {
                return None;
            }
            let di = inv(d);
            c[a] ^= mul(mul(s0, xb1) ^ mul(s1, xb), di);
            c[b] ^= mul(mul(s1, xa) ^ mul(s0, xa1), di);
        }
        if syndromes(&c).iter().any(|&x| x != 0) {
            return None;
        }
        fixed = locs.len();
    }
    let mut data = [0u8; 12];
    for (k, d) in data.iter_mut().enumerate() {
        *d = c[15 - k];
    }
    Some((data, fixed))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The four encoder test vectors of the radio link FEC definition
    /// (data x^15..x^4, parity x^3..x^0, before the offset).
    #[test]
    fn standard_test_vectors() {
        let cases: [([u8; 12], [u8; 4]); 4] = [
            ([0; 12], [0; 4]),
            (
                [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0x0A, 0x0B],
                [0x02, 0x05, 0x04, 0x03],
            ),
            (
                [
                    0x0E, 0x17, 0x14, 0x1D, 0x0C, 0x0C, 0x0C, 0x12, 0x0B, 0x01, 0x05, 0x0B,
                ],
                [0x19, 0x00, 0x17, 0x1A],
            ),
            (
                [
                    0x12, 0x12, 0x1B, 0x19, 0x00, 0x04, 0x1F, 0x0B, 0x1B, 0x00, 0x19, 0x17,
                ],
                [0x0F, 0x0D, 0x18, 0x0D],
            ),
        ];
        for (d, p) in cases {
            assert_eq!(parity(&d), p);
            assert_eq!(decode(&encode(&d)), Some((d, 0)));
        }
    }

    #[test]
    fn corrects_one_and_two_symbol_errors_everywhere() {
        let mut seed = 0x1234_5678u32;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for _ in 0..3000 {
            let mut d = [0u8; 12];
            d.iter_mut().for_each(|x| *x = (rnd() % 32) as u8);
            let mut rx = encode(&d);
            let a = (rnd() % 16) as usize;
            let mut b = (rnd() % 16) as usize;
            rx[a] ^= (rnd() % 31 + 1) as u8;
            let n = if rnd() % 2 == 0 && b != a {
                rx[b] ^= (rnd() % 31 + 1) as u8;
                2
            } else {
                b = a;
                let _ = b;
                1
            };
            assert_eq!(decode(&rx), Some((d, n)));
        }
    }

    #[test]
    fn three_errors_are_mostly_detected() {
        let d = [7u8; 12];
        let mut wrong = 0;
        for a in 0..14 {
            let mut rx = encode(&d);
            rx[a] ^= 1;
            rx[a + 1] ^= 3;
            rx[a + 2] ^= 5;
            if let Some((out, _)) = decode(&rx) {
                if out == d {
                    panic!("three errors cannot be corrected");
                }
                wrong += 1;
            }
        }
        assert!(wrong < 4);
    }
}
