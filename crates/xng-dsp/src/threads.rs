//! How many threads decoding may use.

use std::sync::atomic::{AtomicUsize, Ordering};

/// Set by [`set_decode_threads`]; 0 until then.
static DECODE_THREADS: AtomicUsize = AtomicUsize::new(0);

/// Pin the count [`decode_threads`] answers (`--decode-threads`).
pub fn set_decode_threads(n: usize) {
    DECODE_THREADS.store(n, Ordering::Relaxed);
}

/// The size of the decode worker pool, for code sizing threads of its own.
/// Unlike `rayon::current_num_threads` it doesn't start that pool, which
/// panics when the OS refuses the threads.
pub fn decode_threads() -> usize {
    match DECODE_THREADS.load(Ordering::Relaxed) {
        0 => std::env::var("RAYON_NUM_THREADS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&n| n > 0)
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get())),
        n => n,
    }
}
