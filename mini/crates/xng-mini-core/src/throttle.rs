//! Holding back repeats, so that a slow serial line keeps up.

/// A drone repeats an unchanged frame several times a second, and a pack
/// takes 28 ms on a 115200 baud line. This lets each distinct frame through
/// once per period, a second unless asked for another. xng does the same with
/// what it receives itself.
#[derive(Debug)]
pub struct Throttle<const N: usize> {
    /// (frame hash, when it was last let through)
    seen: [Option<(u32, u64)>; N],
}

impl<const N: usize> Default for Throttle<N> {
    fn default() -> Self {
        Self { seen: [None; N] }
    }
}

impl<const N: usize> Throttle<N> {
    pub const PERIOD_MS: u64 = 1000;

    /// Whether to send a frame, given everything that identifies it.
    pub fn allow(&mut self, parts: &[&[u8]], now_ms: u64) -> bool {
        self.allow_every(Self::PERIOD_MS, parts, now_ms)
    }

    pub fn allow_every(&mut self, period_ms: u64, parts: &[&[u8]], now_ms: u64) -> bool {
        let h = fnv1a(parts);
        let fresh = |t: u64| now_ms.saturating_sub(t) < period_ms;
        if self.seen.iter().flatten().any(|&(k, t)| k == h && fresh(t)) {
            return false;
        }
        // Reuse this frame's slot, else an empty one, else the oldest.
        let slot = self
            .seen
            .iter_mut()
            .min_by_key(|s| match s {
                Some((k, _)) if *k == h => (0, 0),
                None => (1, 0),
                Some((_, t)) => (2, *t),
            })
            .expect("N > 0");
        *slot = Some((h, now_ms));
        true
    }
}

/// FNV-1a. A collision would hide one frame for a period.
fn fnv1a(parts: &[&[u8]]) -> u32 {
    parts.iter().flat_map(|p| p.iter()).fold(0x811C_9DC5, |h, b| (h ^ *b as u32).wrapping_mul(0x0100_0193))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_wait_and_changes_do_not() {
        let mut t = Throttle::<2>::default();
        assert!(t.allow(&[b"a", b"1"], 0));
        assert!(!t.allow(&[b"a", b"1"], 999));
        assert!(t.allow(&[b"a", b"2"], 999));
        assert!(t.allow(&[b"a", b"1"], 1000));
        assert!(!t.allow_every(5000, &[b"a", b"1"], 5999) && t.allow_every(5000, &[b"a", b"1"], 6000));
        // More senders than slots: nothing is lost, repeats just pass.
        assert!(t.allow(&[b"b"], 6001) && t.allow(&[b"c"], 6002) && t.allow(&[b"a", b"1"], 6003));
    }
}
