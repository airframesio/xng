//! The length-31 Gold sequence of 3GPP TS 36.211 §7.2, which DroneID uses
//! as its bit scrambler.

/// Offset into the two m-sequences before output starts (36.211 `Nc`).
const NC: usize = 1600;

/// Seed of the second m-sequence in DroneID bursts.
pub const DRONEID_C_INIT: u32 = 0x1234_5678;

/// `len` scrambler bits (0/1) for the second-sequence seed `c_init`.
pub fn gold_sequence(c_init: u32, len: usize) -> Vec<u8> {
    let total = NC + len + 31;
    let mut x1 = vec![0u8; total];
    let mut x2 = vec![0u8; total];
    x1[0] = 1;
    for (i, b) in x2.iter_mut().take(31).enumerate() {
        *b = ((c_init >> i) & 1) as u8;
    }
    for n in 0..(NC + len) {
        x1[n + 31] = x1[n + 3] ^ x1[n];
        x2[n + 31] = x2[n + 3] ^ x2[n + 2] ^ x2[n + 1] ^ x2[n];
    }
    (0..len).map(|n| x1[n + NC] ^ x2[n + NC]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balanced_and_deterministic() {
        let a = gold_sequence(DRONEID_C_INIT, 7200);
        let b = gold_sequence(DRONEID_C_INIT, 7200);
        assert_eq!(a, b);
        let ones = a.iter().filter(|&&v| v == 1).count();
        assert!((3300..3900).contains(&ones), "ones = {ones}");
        assert_ne!(a, gold_sequence(1, 7200));
    }

    /// With `c_init = 0` the second sequence is all zeros, so the output is
    /// the first m-sequence alone: x1(n+31) = x1(n+3) + x1(n).
    #[test]
    fn zero_seed_is_first_m_sequence() {
        let c = gold_sequence(0, 200);
        for n in 0..(200 - 31) {
            assert_eq!(c[n + 31], c[n + 3] ^ c[n]);
        }
    }
}
