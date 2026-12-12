//! ITC burst coding: the convolutional header code, the Reed-Solomon
//! (16,12) block code over GF(256), the block interleaver and the CRC.
//!
//! Everything here is checked two ways: against itself (encode then
//! decode) and against the two header code words published in the OpenITC
//! notes, which were read out of a real base beacon.

/// Tap masks of the rate 1/2, constraint length 7 header code, applied to
/// the 7-bit value `(state << 1) | input`.
const TAP_A: u8 = 0x6D;
const TAP_B: u8 = 0x4F;

/// Information bits in the burst header.
pub const HEADER_BITS: usize = 24;
/// Coded header bits on the air.
pub const HEADER_CODED_BITS: usize = 48;

fn parity(v: u8) -> u8 {
    (v.count_ones() & 1) as u8
}

/// Convolutional encode of the 24-bit header value, most significant bit
/// first. The code is tail-biting: the encoder starts in the state the
/// last six header bits leave it in, so no flush bits are sent.
pub fn header_encode(value: u32) -> [u8; HEADER_CODED_BITS] {
    let mut out = [0u8; HEADER_CODED_BITS];
    let mut state = (value & 0x3F) as u8;
    for t in 0..HEADER_BITS {
        let u = ((value >> (HEADER_BITS - 1 - t)) & 1) as u8;
        let idx = (state << 1) | u;
        out[2 * t] = parity(idx & TAP_A);
        out[2 * t + 1] = parity(idx & TAP_B);
        state = idx & 0x3F;
    }
    out
}

/// Soft Viterbi decode of the header. `soft[i]` is positive for a 1 bit
/// and negative for a 0 bit; the size is the confidence. Returns the
/// 24-bit value.
///
/// Tail-biting is handled exactly: one pass per possible start state,
/// keeping the best path that ends in the state it started in.
pub fn header_decode(soft: &[f32; HEADER_CODED_BITS]) -> u32 {
    const INF: f32 = 1e30;
    // Branch outputs per 7-bit index, as cost signs.
    let mut best = (INF, 0u32);
    let mut pred = [[0u8; 64]; HEADER_BITS];
    for start in 0..64usize {
        let mut metric = [INF; 64];
        metric[start] = 0.0;
        for t in 0..HEADER_BITS {
            let mut next = [INF; 64];
            let (s0, s1) = (soft[2 * t], soft[2 * t + 1]);
            for state in 0..64u8 {
                let m = metric[state as usize];
                if m >= INF {
                    continue;
                }
                for u in 0..2u8 {
                    let idx = (state << 1) | u;
                    let ns = (idx & 0x3F) as usize;
                    // Cost is the soft value's distance from the expected bit.
                    let c0 = if parity(idx & TAP_A) == 1 { -s0 } else { s0 };
                    let c1 = if parity(idx & TAP_B) == 1 { -s1 } else { s1 };
                    let c = m + c0 + c1;
                    if c < next[ns] {
                        next[ns] = c;
                        pred[t][ns] = state;
                    }
                }
            }
            metric = next;
        }
        if metric[start] < best.0 {
            let mut state = start as u8;
            let mut value = 0u32;
            for t in (0..HEADER_BITS).rev() {
                value |= u32::from(state & 1) << (HEADER_BITS - 1 - t);
                state = pred[t][state as usize];
            }
            best = (metric[start], value);
        }
    }
    best.1
}

/// Remainder of the 24-bit header value divided by x^3 + x + 1. A valid
/// header leaves 0.
pub fn header_check(value: u32) -> u32 {
    let mut v = value & 0xFF_FFFF;
    for b in (3..HEADER_BITS).rev() {
        if (v >> b) & 1 == 1 {
            v ^= 0xB << (b - 3);
        }
    }
    v & 7
}

/// CRC-16/ARC (reflected 0x8005, initial value 0), as carried low byte
/// first at the end of the burst data. The CRC of data plus its CRC is 0.
pub fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 == 1 { 0xA001 } else { 0 };
        }
    }
    crc
}

/// GF(256) with field polynomial x^8+x^4+x^3+x^2+1.
struct Gf {
    exp: [u8; 512],
    log: [u8; 256],
}

const fn build_gf() -> Gf {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x = 1u16;
    let mut i = 0;
    while i < 255 {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= 0x11D;
        }
        i += 1;
    }
    while i < 512 {
        exp[i] = exp[i - 255];
        i += 1;
    }
    Gf { exp, log }
}

static GF: Gf = build_gf();

fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        GF.exp[GF.log[a as usize] as usize + GF.log[b as usize] as usize]
    }
}

fn div(a: u8, b: u8) -> u8 {
    if a == 0 {
        0
    } else {
        GF.exp[GF.log[a as usize] as usize + 255 - GF.log[b as usize] as usize]
    }
}

fn alpha(power: usize) -> u8 {
    GF.exp[power % 255]
}

/// Bytes in one Reed-Solomon block and how many of them are data.
pub const RS_N: usize = 16;
pub const RS_K: usize = 12;

/// The four parity bytes of a 12-byte block. Generator roots are
/// alpha^0..alpha^3; the first byte is the highest power.
pub fn rs_parity(data: &[u8; RS_K]) -> [u8; 4] {
    // g(x) = (x+1)(x+a)(x+a^2)(x+a^3), built once per call (4 terms).
    let mut g = [0u8; 5];
    g[0] = 1;
    for (i, root) in (0..4).map(alpha).enumerate() {
        for j in (1..=i + 1).rev() {
            g[j] = g[j - 1] ^ mul(g[j], root);
        }
        g[0] = mul(g[0], root);
    }
    // g[j] is the coefficient of x^j, g[4] = 1.
    let mut rem = [0u8; 4];
    for &d in data {
        let fb = d ^ rem[0];
        rem[0] = rem[1] ^ mul(fb, g[3]);
        rem[1] = rem[2] ^ mul(fb, g[2]);
        rem[2] = rem[3] ^ mul(fb, g[1]);
        rem[3] = mul(fb, g[0]);
    }
    rem
}

/// Corrects up to two byte errors in a 16-byte block in place. Returns the
/// number corrected, or `None` when the block cannot be repaired.
pub fn rs_decode(block: &mut [u8; RS_N]) -> Option<usize> {
    let mut s = [0u8; 4];
    for (j, sj) in s.iter_mut().enumerate() {
        for (i, &r) in block.iter().enumerate() {
            *sj ^= mul(r, alpha(j * (RS_N - 1 - i)));
        }
    }
    if s == [0; 4] {
        return Some(0);
    }
    // One error of value s[0] at power p: s[j] = s[0] * alpha^(j*p).
    if s[0] != 0 && s[1] != 0 {
        let x = div(s[1], s[0]);
        if mul(s[1], x) == s[2] && mul(s[2], x) == s[3] {
            let p = GF.log[x as usize] as usize;
            if p < RS_N {
                block[RS_N - 1 - p] ^= s[0];
                return Some(1);
            }
            return None;
        }
    }
    // Two errors: locator x^2 + l1 x + l2 with roots at the error powers.
    let det = mul(s[0], s[2]) ^ mul(s[1], s[1]);
    if det == 0 {
        return None;
    }
    let l1 = div(mul(s[0], s[3]) ^ mul(s[1], s[2]), det);
    let l2 = div(mul(s[1], s[3]) ^ mul(s[2], s[2]), det);
    let mut roots = [0usize; 2];
    let mut found = 0;
    for p in 0..RS_N {
        let x = alpha(p);
        if mul(x, x) ^ mul(l1, x) ^ l2 == 0 {
            if found == 2 {
                return None;
            }
            roots[found] = p;
            found += 1;
        }
    }
    if found != 2 {
        return None;
    }
    let (x1, x2) = (alpha(roots[0]), alpha(roots[1]));
    let e1 = div(mul(s[0], x2) ^ s[1], x1 ^ x2);
    let e2 = s[0] ^ e1;
    if e1 == 0 || e2 == 0 {
        return None;
    }
    block[RS_N - 1 - roots[0]] ^= e1;
    block[RS_N - 1 - roots[1]] ^= e2;
    Some(2)
}

/// Solves `sum_k e_k * x_k^j = s_j` for the error values `e_k` at known
/// locators, using the first `x.len()` syndromes, and checks the rest.
fn solve_values(x: &[u8], s: &[u8; 4]) -> Option<Vec<u8>> {
    let m = x.len();
    let mut a = [[0u8; 5]; 4];
    for (j, row) in a.iter_mut().enumerate().take(m) {
        for (k, &xk) in x.iter().enumerate() {
            row[k] = if j == 0 {
                1
            } else {
                alpha(GF.log[xk as usize] as usize * j)
            };
        }
        row[m] = s[j];
    }
    for col in 0..m {
        let pivot = (col..m).find(|&r| a[r][col] != 0)?;
        a.swap(col, pivot);
        let inv = a[col][col];
        for c in col..=m {
            a[col][c] = div(a[col][c], inv);
        }
        for r in 0..m {
            if r != col && a[r][col] != 0 {
                let f = a[r][col];
                for c in col..=m {
                    a[r][c] ^= mul(f, a[col][c]);
                }
            }
        }
    }
    let e: Vec<u8> = (0..m).map(|k| a[k][m]).collect();
    for (j, &sj) in s.iter().enumerate().skip(m) {
        let mut acc = 0;
        for (k, &xk) in x.iter().enumerate() {
            acc ^= mul(e[k], alpha(GF.log[xk as usize] as usize * j));
        }
        if acc != sj {
            return None;
        }
    }
    Some(e)
}

/// Decodes a block when some byte positions are known to be doubtful
/// (erasures): two erasures plus up to one error elsewhere, or four
/// erasures. Four erasures use up all the parity, so only the burst CRC
/// can confirm that result.
pub fn rs_decode_erasures(block: &mut [u8; RS_N], erasures: &[usize]) -> Option<usize> {
    let mut s = [0u8; 4];
    for (j, sj) in s.iter_mut().enumerate() {
        for (i, &r) in block.iter().enumerate() {
            *sj ^= mul(r, alpha(j * (RS_N - 1 - i)));
        }
    }
    if s == [0; 4] {
        return Some(0);
    }
    // At most four distinct positions inside the block.
    let distinct = erasures
        .iter()
        .enumerate()
        .all(|(k, i)| *i < RS_N && !erasures[..k].contains(i));
    if erasures.len() > 4 || !distinct {
        return None;
    }
    let locator = |i: usize| alpha(RS_N - 1 - i);
    let apply = |block: &mut [u8; RS_N], pos: &[usize], e: &[u8]| {
        for (&i, &v) in pos.iter().zip(e) {
            block[i] ^= v;
        }
        e.iter().filter(|&&v| v != 0).count()
    };
    let x: Vec<u8> = erasures.iter().map(|&i| locator(i)).collect();
    if let Some(e) = solve_values(&x, &s) {
        return Some(apply(block, erasures, &e));
    }
    if erasures.len() <= 2 {
        for extra in (0..RS_N).filter(|i| !erasures.contains(i)) {
            let mut pos = erasures.to_vec();
            pos.push(extra);
            let x: Vec<u8> = pos.iter().map(|&i| locator(i)).collect();
            if let Some(e) = solve_values(&x, &s) {
                return Some(apply(block, &pos, &e));
            }
        }
    }
    None
}

/// Number of Reed-Solomon blocks for `len` data bytes (CRC included).
/// A length that is a multiple of 12 still gets a last block, which then
/// holds parity only; this follows what the reference receiver does.
pub fn block_count(len: usize) -> usize {
    len / RS_K + 1
}

/// Bytes on the air after the header for `len` data bytes.
pub fn coded_len(len: usize) -> usize {
    len + 4 * block_count(len)
}

/// Adds Reed-Solomon parity and interleaves. `data` already ends with its
/// CRC. The last block is shortened: only its data bytes and parity are
/// sent.
pub fn encode_data(data: &[u8]) -> Vec<u8> {
    let blocks = block_count(data.len());
    let total = coded_len(data.len());
    let mut laid = vec![0u8; blocks * RS_N];
    for b in 0..blocks {
        let mut d = [0u8; RS_K];
        let from = b * RS_K;
        let n = data.len().saturating_sub(from).min(RS_K);
        d[..n].copy_from_slice(&data[from..from + n]);
        let par = rs_parity(&d);
        laid[b * RS_N..b * RS_N + n].copy_from_slice(&d[..n]);
        // Parity follows the data directly, also in the short last block.
        laid[b * RS_N + n..b * RS_N + n + 4].copy_from_slice(&par);
    }
    let mut out = Vec::with_capacity(total);
    for col in 0..RS_N {
        for b in 0..blocks {
            let p = col + RS_N * b;
            if p < total {
                out.push(laid[p]);
            }
        }
    }
    out
}

/// Result of [`decode_data`].
pub struct DecodedData {
    /// The `len` data bytes, CRC included.
    pub data: Vec<u8>,
    pub corrected: usize,
    pub failed_blocks: usize,
    pub crc_ok: bool,
}

/// Undoes [`encode_data`]: de-interleave, Reed-Solomon, CRC. `coded` holds
/// at least `coded_len(len)` bytes. `confidence`, when given, has one
/// value per coded byte (larger is surer). Each block is decoded plainly
/// and with sets of its least sure bytes as erasures; when the first
/// choices fail the CRC, a few other combinations are tried.
pub fn decode_data(coded: &[u8], len: usize, confidence: Option<&[f32]>) -> Option<DecodedData> {
    let blocks = block_count(len);
    let total = coded_len(len);
    if len == 0 || coded.len() < total {
        return None;
    }
    let confidence = confidence.filter(|c| c.len() >= total);
    let mut laid = vec![0u8; blocks * RS_N];
    // Bytes that are not sent (the zero fill) are certain.
    let mut sure = vec![f32::INFINITY; blocks * RS_N];
    let mut k = 0;
    for col in 0..RS_N {
        for b in 0..blocks {
            let p = col + RS_N * b;
            if p < total {
                laid[p] = coded[k];
                sure[p] = confidence.map_or(0.0, |c| c[k]);
                k += 1;
            }
        }
    }
    // The short last block: move its parity to the block end, zero fill.
    for j in 0..4 {
        let (to, from) = (blocks * RS_N - 1 - j, total - 1 - j);
        if to != from {
            laid[to] = laid[from];
            sure[to] = sure[from];
            laid[from] = 0;
            sure[from] = f32::INFINITY;
        }
    }
    // Candidate code words per block, cheapest first. The cost of a
    // candidate is the confidence of the bytes it changes.
    let mut lists: Vec<Vec<Candidate>> = Vec::with_capacity(blocks);
    let mut failed_blocks = 0;
    for b in 0..blocks {
        let hard: [u8; RS_N] = laid[b * RS_N..(b + 1) * RS_N].try_into().unwrap();
        let conf = &sure[b * RS_N..(b + 1) * RS_N];
        let mut list: Vec<Candidate> = Vec::new();
        let add = |blk: [u8; RS_N], list: &mut Vec<Candidate>| {
            let mut cost = 0f32;
            let mut changed = 0;
            for i in 0..RS_N {
                if blk[i] != hard[i] {
                    // The zero fill of a short block is never wrong.
                    if conf[i].is_infinite() {
                        return;
                    }
                    cost += conf[i];
                    changed += 1;
                }
            }
            if !list.iter().any(|c| c.block == blk) {
                list.push(Candidate {
                    block: blk,
                    cost,
                    changed,
                });
            }
        };
        let mut blk = hard;
        let plain = rs_decode(&mut blk).is_some();
        if plain {
            add(blk, &mut list);
        }
        if confidence.is_some() {
            let mut order: Vec<usize> = (0..RS_N).collect();
            order.sort_by(|&x, &y| conf[x].total_cmp(&conf[y]));
            let doubtful = order.iter().filter(|&&i| conf[i].is_finite()).count();
            let try_set = |set: &[usize], list: &mut Vec<Candidate>| {
                let mut blk = hard;
                if rs_decode_erasures(&mut blk, set).is_some() {
                    add(blk, list);
                }
            };
            // The first choices, as before: the 2, then the 4 least sure.
            if doubtful >= 2 {
                try_set(&order[..2], &mut list);
            }
            if doubtful >= 4 {
                try_set(&order[..4], &mut list);
            }
            // More sets, for the search below: pairs among the 4 least
            // sure bytes and fours among the 6 least sure.
            let pool2 = doubtful.min(4);
            for i in 0..pool2 {
                for j in i + 1..pool2 {
                    try_set(&[order[i], order[j]], &mut list);
                }
            }
            if doubtful >= 6 {
                for skip_a in 0..6 {
                    for skip_b in skip_a + 1..6 {
                        let set: Vec<usize> = (0..6)
                            .filter(|&i| i != skip_a && i != skip_b)
                            .map(|i| order[i])
                            .collect();
                        try_set(&set, &mut list);
                    }
                }
            }
        }
        if list.is_empty() {
            failed_blocks += 1;
            list.push(Candidate {
                block: hard,
                cost: 0.0,
                changed: 0,
            });
        } else {
            // Keep the first choice first; order the rest by cost.
            list[1..].sort_by(|x, y| x.cost.total_cmp(&y.cost));
            list.truncate(MAX_CANDIDATES);
        }
        lists.push(list);
    }
    let assemble = |pick: &[usize]| -> (Vec<u8>, usize) {
        let mut data = Vec::with_capacity(blocks * RS_K);
        let mut corrected = 0;
        for (list, &i) in lists.iter().zip(pick) {
            data.extend_from_slice(&list[i].block[..RS_K]);
            corrected += list[i].changed;
        }
        data.truncate(len);
        (data, corrected)
    };
    let first = vec![0usize; blocks];
    let (mut data, mut corrected) = assemble(&first);
    let mut crc_ok = failed_blocks == 0 && crc16(&data) == 0;
    if !crc_ok && failed_blocks == 0 {
        // Other combinations of candidates, cheapest first, a few only:
        // each one tried is one more chance for a wrong packet to pass
        // the 16-bit CRC.
        let mut combos: Vec<(f32, Vec<usize>)> = vec![(0.0, Vec::new())];
        for list in &lists {
            let mut next = Vec::with_capacity(combos.len() * list.len());
            for (cost, pick) in &combos {
                for (i, c) in list.iter().enumerate() {
                    let mut p = pick.clone();
                    p.push(i);
                    next.push((cost + c.cost, p));
                }
            }
            next.sort_by(|x, y| x.0.total_cmp(&y.0));
            next.truncate(64);
            combos = next;
        }
        for (_, pick) in combos
            .iter()
            .filter(|c| c.1 != first)
            .take(MAX_COMBINATIONS)
        {
            let (d, n) = assemble(pick);
            if crc16(&d) == 0 {
                data = d;
                corrected = n;
                crc_ok = true;
                break;
            }
        }
    }
    Some(DecodedData {
        data,
        corrected,
        failed_blocks,
        crc_ok,
    })
}

/// Candidate code words kept per block, and combinations of them tried
/// against the CRC after the first choice fails.
const MAX_CANDIDATES: usize = 4;
const MAX_COMBINATIONS: usize = 8;

struct Candidate {
    block: [u8; RS_N],
    cost: f32,
    changed: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits_of(bytes: &[u8]) -> Vec<u8> {
        bytes
            .iter()
            .flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1))
            .collect()
    }

    /// Header code words read from a real base beacon (OpenITC notes):
    /// both decode to 0x0E8810 (length 29, mode 1, type 2). The second is
    /// the exact code word, which shows the code is tail-biting (start
    /// state 0 would give 00 as its first byte); the first has 3 bit
    /// errors.
    #[test]
    fn header_matches_published_code_words() {
        let clean = bits_of(&[0xb0, 0xe5, 0xca, 0x33, 0x2f, 0x7c]);
        assert_eq!(header_encode(0x0E8810).to_vec(), clean);
        for word in [
            [0xb0u8, 0xe5, 0xc2, 0x33, 0x0f, 0x6c],
            [0xb0, 0xe5, 0xca, 0x33, 0x2f, 0x7c],
        ] {
            let mut soft = [0f32; HEADER_CODED_BITS];
            for (s, b) in soft.iter_mut().zip(bits_of(&word)) {
                *s = if b == 1 { 1.0 } else { -1.0 };
            }
            assert_eq!(header_decode(&soft), 0x0E8810);
        }
        assert_eq!(header_check(0x0E8810), 0);
        assert_ne!(header_check(0x0E8811), 0);
    }

    #[test]
    fn crc16_arc_check_value() {
        assert_eq!(crc16(b"123456789"), 0xBB3D);
    }

    #[test]
    fn rs_corrects_two_errors_and_rejects_three() {
        let data: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let par = rs_parity(&data);
        let mut clean = [0u8; 16];
        clean[..12].copy_from_slice(&data);
        clean[12..].copy_from_slice(&par);
        let mut b = clean;
        assert_eq!(rs_decode(&mut b), Some(0));
        for i in 0..16 {
            let mut b = clean;
            b[i] ^= 0x5A;
            assert_eq!(rs_decode(&mut b), Some(1));
            assert_eq!(b, clean);
            for j in i + 1..16 {
                let mut b = clean;
                b[i] ^= 0x81;
                b[j] ^= 0x17;
                assert_eq!(rs_decode(&mut b), Some(2), "{i} {j}");
                assert_eq!(b, clean);
            }
        }
        let mut b = clean;
        b[0] ^= 1;
        b[5] ^= 2;
        b[9] ^= 3;
        assert_ne!(rs_decode(&mut b).map(|_| b), Some(clean));
    }

    #[test]
    fn rs_erasures() {
        let data: [u8; 12] = [200, 2, 33, 4, 5, 60, 7, 8, 9, 10, 110, 12];
        let mut clean = [0u8; 16];
        clean[..12].copy_from_slice(&data);
        clean[12..].copy_from_slice(&rs_parity(&data));
        // Four wrong bytes at known places.
        let mut b = clean;
        for i in [1, 6, 9, 14] {
            b[i] ^= 0x3C;
        }
        assert!(rs_decode_erasures(&mut b.clone(), &[0, 1, 2, 3, 4]).is_none());
        assert!(rs_decode_erasures(&mut b.clone(), &[1, 1]).is_none());
        assert!(rs_decode_erasures(&mut b.clone(), &[16, 1]).is_none());
        assert!(rs_decode_erasures(&mut b, &[1, 6, 9, 14]).is_some());
        assert_eq!(b, clean);
        // Two known places and one unknown error.
        let mut b = clean;
        for i in [0, 7, 15] {
            b[i] ^= 0xA1;
        }
        assert_eq!(rs_decode_erasures(&mut b, &[0, 15]), Some(3));
        assert_eq!(b, clean);
        // Confidence steers decode_data to the damaged bytes.
        let mut payload: Vec<u8> = (0..20).collect();
        let crc = crc16(&payload);
        payload.extend_from_slice(&crc.to_le_bytes());
        let mut coded = encode_data(&payload);
        let mut conf = vec![1.0f32; coded.len()];
        for i in [0, 2, 4, 6] {
            coded[i] ^= 0x77;
            conf[i] = 0.1;
        }
        assert!(!decode_data(&coded, payload.len(), None).unwrap().crc_ok);
        let d = decode_data(&coded, payload.len(), Some(&conf)).unwrap();
        assert!(d.crc_ok);
        assert_eq!(d.data, payload);
    }

    #[test]
    fn data_round_trip_all_lengths() {
        for len in 3..=192usize {
            let mut data: Vec<u8> = (0..len - 2).map(|i| (i * 7 + len) as u8).collect();
            let crc = crc16(&data);
            data.extend_from_slice(&crc.to_le_bytes());
            let mut coded = encode_data(&data);
            assert_eq!(coded.len(), coded_len(len));
            // A burst of 2 wrong bytes lands in different blocks.
            if coded.len() > 8 {
                coded[3] ^= 0xFF;
                coded[4] ^= 0xFF;
            }
            let d = decode_data(&coded, len, None).unwrap();
            assert!(d.crc_ok, "len {len}");
            assert_eq!(d.data, data);
        }
    }
}
