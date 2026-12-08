//! The LTE channel code (3GPP TS 36.212 §5.1) as DroneID uses it: CRC-24A,
//! the rate-1/3 turbo code with its QPP interleaver, and circular-buffer
//! rate matching. Written from the specification; the encoder exists for
//! the loopback modulator and tests.

/// Information block size in bits (173 payload bytes + CRC-24A).
pub const K: usize = 1408;
/// Bits per turbo output stream (`K` + 4 termination bits).
pub const D: usize = K + 4;
/// Rate-matched bits in one burst (6 data symbols × 600 carriers × 2).
pub const E: usize = 7200;
/// Decoded transport block in bytes, CRC included.
pub const BLOCK_BYTES: usize = K / 8;

/// QPP interleaver coefficients for K = 1408 (36.212 table 5.1.3-3).
const QPP_F1: usize = 43;
const QPP_F2: usize = 88;

/// Sub-block interleaver column permutation (36.212 table 5.1.4-1).
const COL_PERM: [usize; 32] = [
    0, 16, 8, 24, 4, 20, 12, 28, 2, 18, 10, 26, 6, 22, 14, 30, 1, 17, 9, 25, 5, 21, 13, 29, 3, 19,
    11, 27, 7, 23, 15, 31,
];

/// CRC-24A (generator 0x1864CFB, zero initial value, MSB first) over bits.
pub fn crc24a_bits(bits: &[u8]) -> u32 {
    let mut reg: u32 = 0;
    for &b in bits {
        let top = ((reg >> 23) & 1) as u8 ^ (b & 1);
        reg = (reg << 1) & 0xFF_FFFF;
        if top == 1 {
            reg ^= 0x86_4CFB;
        }
    }
    reg
}

/// CRC-24A over whole bytes, MSB first.
pub fn crc24a(bytes: &[u8]) -> u32 {
    crc24a_bits(&bytes_to_bits(bytes))
}

pub fn bytes_to_bits(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1))
        .collect()
}

pub fn bits_to_bytes(bits: &[u8]) -> Vec<u8> {
    bits.chunks(8)
        .map(|c| c.iter().fold(0u8, |a, &b| (a << 1) | (b & 1)))
        .collect()
}

fn qpp(i: usize) -> usize {
    (QPP_F1 * i + QPP_F2 * i * i) % K
}

/// One step of the 8-state constituent encoder (feedback 1+D²+D³, parity
/// 1+D+D³). State bit 0 is the newest register. Returns (parity, next).
#[inline]
fn step(state: usize, input: u8) -> (u8, usize) {
    let s0 = (state & 1) as u8;
    let s1 = ((state >> 1) & 1) as u8;
    let s2 = ((state >> 2) & 1) as u8;
    let fb = input ^ s1 ^ s2;
    let parity = fb ^ s0 ^ s2;
    (parity, ((state << 1) & 0b110) | fb as usize)
}

/// The input that drives the feedback to zero (trellis termination).
#[inline]
fn tail_input(state: usize) -> u8 {
    (((state >> 1) ^ (state >> 2)) & 1) as u8
}

fn constituent(bits: &[u8]) -> (Vec<u8>, [u8; 3], [u8; 3]) {
    let mut state = 0;
    let mut parity = Vec::with_capacity(bits.len());
    for &b in bits {
        let (p, n) = step(state, b);
        parity.push(p);
        state = n;
    }
    let mut tx = [0u8; 3];
    let mut tz = [0u8; 3];
    for i in 0..3 {
        let u = tail_input(state);
        let (p, n) = step(state, u);
        tx[i] = u;
        tz[i] = p;
        state = n;
    }
    (parity, tx, tz)
}

/// Turbo-encode `K` bits into the three streams d0/d1/d2 of `D` bits each.
pub fn turbo_encode(bits: &[u8]) -> [Vec<u8>; 3] {
    assert_eq!(bits.len(), K);
    let interleaved: Vec<u8> = (0..K).map(|i| bits[qpp(i)]).collect();
    let (z, tx, tz) = constituent(bits);
    let (z2, tx2, tz2) = constituent(&interleaved);
    let mut d0 = bits.to_vec();
    let mut d1 = z;
    let mut d2 = z2;
    d0.extend([tx[0], tz[1], tx2[0], tz2[1]]);
    d1.extend([tz[0], tx[2], tz2[0], tx2[2]]);
    d2.extend([tx[1], tz[2], tx2[1], tz2[2]]);
    [d0, d1, d2]
}

/// For each of the `E` transmitted bits, the (stream, index) it carries
/// (redundancy version 0, no soft-buffer limit).
fn rate_match_map() -> Vec<(u8, u16)> {
    let rows = D.div_ceil(32);
    let k_pi = rows * 32;
    let nd = k_pi - D;
    // Circular buffer entries: Some((stream, index)) or None for a filler.
    let mut w: Vec<Option<(u8, u16)>> = vec![None; 3 * k_pi];
    for k in 0..k_pi {
        let (col, row) = (k / rows, k % rows);
        let y = row * 32 + COL_PERM[col];
        if y >= nd {
            let idx = (y - nd) as u16;
            w[k] = Some((0, idx));
            w[k_pi + 2 * k] = Some((1, idx));
        }
        let y2 = (COL_PERM[col] + 32 * row + 1) % k_pi;
        if y2 >= nd {
            w[k_pi + 2 * k + 1] = Some((2, (y2 - nd) as u16));
        }
    }
    let ncb = 3 * k_pi;
    let k0 = rows * 2;
    let mut out = Vec::with_capacity(E);
    let mut j = 0;
    while out.len() < E {
        if let Some(e) = w[(k0 + j) % ncb] {
            out.push(e);
        }
        j += 1;
    }
    out
}

/// Rate-match the three encoder streams to the `E` transmitted bits.
pub fn rate_match(d: &[Vec<u8>; 3]) -> Vec<u8> {
    rate_match_map()
        .iter()
        .map(|&(s, i)| d[s as usize][i as usize])
        .collect()
}

/// Soft decoder for one DroneID transport block.
pub struct TurboDecoder {
    map: Vec<(u8, u16)>,
    perm: Vec<usize>,
    max_iterations: usize,
}

/// Outcome of a turbo decode.
pub struct Decoded {
    /// The `BLOCK_BYTES` decoded bytes (payload followed by CRC-24A).
    pub bytes: Vec<u8>,
    /// Whether CRC-24A over the block came out zero.
    pub crc_ok: bool,
    /// Iterations run before the CRC passed (or the limit).
    pub iterations: usize,
    /// Received hard decisions that disagree with the re-encoded block;
    /// only meaningful when `crc_ok`.
    pub channel_errors: u32,
}

const NEG: f32 = -1.0e30;

impl Default for TurboDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl TurboDecoder {
    pub fn new() -> Self {
        Self {
            map: rate_match_map(),
            perm: (0..K).map(qpp).collect(),
            max_iterations: 8,
        }
    }

    /// Decode `E` log-likelihood ratios (positive = bit 0).
    pub fn decode(&self, llr: &[f32]) -> Decoded {
        assert_eq!(llr.len(), E);
        // Undo rate matching: repeated bits add.
        let mut d = [vec![0f32; D], vec![0f32; D], vec![0f32; D]];
        for (&(s, i), &l) in self.map.iter().zip(llr) {
            d[s as usize][i as usize] += l;
        }
        let sys = &d[0][..K];
        let par1 = &d[1][..K];
        let par2 = &d[2][..K];
        // Termination bits, as (systematic, parity) per tail step.
        let tail1 = [
            (d[0][K], d[1][K]),
            (d[2][K], d[0][K + 1]),
            (d[1][K + 1], d[2][K + 1]),
        ];
        let tail2 = [
            (d[0][K + 2], d[1][K + 2]),
            (d[2][K + 2], d[0][K + 3]),
            (d[1][K + 3], d[2][K + 3]),
        ];
        let sys2: Vec<f32> = self.perm.iter().map(|&p| sys[p]).collect();

        let mut apriori1 = vec![0f32; K];
        let mut apriori2 = vec![0f32; K];
        let mut ext = vec![0f32; K];
        let mut post = vec![0f32; K];
        let mut bits = vec![0u8; K];
        let mut iterations = 0;
        let mut crc_ok = false;
        for it in 1..=self.max_iterations {
            iterations = it;
            map_decode(sys, par1, &apriori1, &tail1, &mut ext, &mut post);
            for (i, &p) in self.perm.iter().enumerate() {
                apriori2[i] = 0.75 * ext[p];
            }
            map_decode(&sys2, par2, &apriori2, &tail2, &mut ext, &mut post);
            for (i, &p) in self.perm.iter().enumerate() {
                apriori1[p] = 0.75 * ext[i];
                bits[p] = (post[i] < 0.0) as u8;
            }
            if crc24a_bits(&bits) == 0 && bits.iter().any(|&b| b != 0) {
                crc_ok = true;
                break;
            }
        }
        let channel_errors = if crc_ok {
            let tx = rate_match(&turbo_encode(&bits));
            tx.iter()
                .zip(llr)
                .filter(|(&t, &l)| l != 0.0 && (l < 0.0) as u8 != t)
                .count() as u32
        } else {
            0
        };
        Decoded {
            bytes: bits_to_bytes(&bits),
            crc_ok,
            iterations,
            channel_errors,
        }
    }
}

/// Max-log-MAP over one constituent code. `ext` gets the extrinsic and
/// `post` the full a-posteriori LLR of each information bit.
fn map_decode(
    sys: &[f32],
    par: &[f32],
    apriori: &[f32],
    tail: &[(f32, f32); 3],
    ext: &mut [f32],
    post: &mut [f32],
) {
    let n = sys.len();
    // Transition table: for state s and input u, (parity, next state).
    let mut trans = [[(0u8, 0usize); 2]; 8];
    for (s, t) in trans.iter_mut().enumerate() {
        for u in 0..2 {
            t[u] = step(s, u as u8);
        }
    }
    let mut alpha = vec![[NEG; 8]; n + 1];
    alpha[0][0] = 0.0;
    for k in 0..n {
        let ls = 0.5 * (sys[k] + apriori[k]);
        let lp = 0.5 * par[k];
        let mut next = [NEG; 8];
        for s in 0..8 {
            let a = alpha[k][s];
            if a <= NEG {
                continue;
            }
            for u in 0..2 {
                let (p, ns) = trans[s][u];
                let g = if u == 0 { ls } else { -ls } + if p == 0 { lp } else { -lp };
                if a + g > next[ns] {
                    next[ns] = a + g;
                }
            }
        }
        let m = next.iter().cloned().fold(NEG, f32::max);
        for v in next.iter_mut() {
            *v -= m;
        }
        alpha[k + 1] = next;
    }
    // Backward start: walk the three termination steps back from state 0.
    let mut beta = [NEG; 8];
    beta[0] = 0.0;
    for &(tx, tz) in tail.iter().rev() {
        let mut prev = [NEG; 8];
        for (s, pv) in prev.iter_mut().enumerate() {
            let u = tail_input(s);
            let (p, ns) = step(s, u);
            if beta[ns] <= NEG {
                continue;
            }
            let g = 0.5 * if u == 0 { tx } else { -tx } + 0.5 * if p == 0 { tz } else { -tz };
            *pv = beta[ns] + g;
        }
        beta = prev;
    }
    for k in (0..n).rev() {
        let ls = 0.5 * (sys[k] + apriori[k]);
        let lp = 0.5 * par[k];
        let mut best = [NEG; 2];
        let mut prev = [NEG; 8];
        for s in 0..8 {
            for u in 0..2 {
                let (p, ns) = trans[s][u];
                let g = if u == 0 { ls } else { -ls } + if p == 0 { lp } else { -lp };
                let b = beta[ns] + g;
                if b > prev[s] {
                    prev[s] = b;
                }
                let m = alpha[k][s] + b;
                if m > best[u] {
                    best[u] = m;
                }
            }
        }
        let l = best[0] - best[1];
        post[k] = l;
        ext[k] = l - sys[k] - apriori[k];
        let m = prev.iter().cloned().fold(NEG, f32::max);
        for v in prev.iter_mut() {
            *v -= m;
        }
        beta = prev;
    }
}

/// Encode a transport block of `BLOCK_BYTES - 3` payload bytes: append
/// CRC-24A, turbo-encode and rate-match to `E` bits.
pub fn encode_block(payload: &[u8]) -> Vec<u8> {
    assert_eq!(payload.len(), BLOCK_BYTES - 3);
    let mut block = payload.to_vec();
    let crc = crc24a(payload);
    block.extend([(crc >> 16) as u8, (crc >> 8) as u8, crc as u8]);
    rate_match(&turbo_encode(&bytes_to_bits(&block)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(seed: u32) -> Vec<u8> {
        let mut s = seed;
        (0..BLOCK_BYTES - 3)
            .map(|_| {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                (s >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn crc24a_check_value() {
        // CRC-24/LTE-A check value for "123456789".
        assert_eq!(crc24a(b"123456789"), 0xCDE703);
    }

    #[test]
    fn qpp_is_a_permutation() {
        let mut seen = vec![false; K];
        for i in 0..K {
            seen[qpp(i)] = true;
        }
        assert!(seen.iter().all(|&s| s));
    }

    #[test]
    fn rate_match_covers_every_bit() {
        let map = rate_match_map();
        assert_eq!(map.len(), E);
        let mut count = [vec![0u32; D], vec![0u32; D], vec![0u32; D]];
        for &(s, i) in &map {
            count[s as usize][i as usize] += 1;
        }
        // 7200 bits over 4236 coded bits: each is sent once or twice.
        assert!(count.iter().flatten().all(|&c| c == 1 || c == 2));
    }

    #[test]
    fn clean_roundtrip() {
        let p = payload(1);
        let tx = encode_block(&p);
        let llr: Vec<f32> = tx
            .iter()
            .map(|&b| if b == 0 { 4.0 } else { -4.0 })
            .collect();
        let out = TurboDecoder::new().decode(&llr);
        assert!(out.crc_ok);
        assert_eq!(&out.bytes[..p.len()], &p[..]);
        assert_eq!(out.channel_errors, 0);
        assert_eq!(out.iterations, 1);
    }

    #[test]
    fn corrects_heavy_bit_errors() {
        let p = payload(7);
        let tx = encode_block(&p);
        // Flip about 18% of the hard decisions.
        let mut s = 99u32;
        let mut flipped = 0;
        let llr: Vec<f32> = tx
            .iter()
            .map(|&b| {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                let flip = (s >> 16) % 100 < 18;
                flipped += flip as u32;
                let v = if b == 0 { 1.0 } else { -1.0 };
                if flip {
                    -v
                } else {
                    v
                }
            })
            .collect();
        let out = TurboDecoder::new().decode(&llr);
        assert!(out.crc_ok, "turbo decode failed with {flipped} flips");
        assert_eq!(&out.bytes[..p.len()], &p[..]);
        assert_eq!(out.channel_errors, flipped);
    }

    #[test]
    fn noise_does_not_pass_crc() {
        let mut s = 5u32;
        let llr: Vec<f32> = (0..E)
            .map(|_| {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                ((s >> 16) & 0xff) as f32 - 127.5
            })
            .collect();
        assert!(!TurboDecoder::new().decode(&llr).crc_ok);
    }
}
