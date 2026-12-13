//! Link counters, named as dumphfdl names its StatsD metrics
//! (`channels.<Hz>.frames.good` and so on). The decoder reports them to a
//! sink set once for the process; without one they cost a branch.

use std::sync::OnceLock;

/// One update for a channel, by its frequency in Hz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stat {
    /// Add one to a counter.
    Count { freq_hz: u32, name: &'static str },
    /// Set a gauge.
    Gauge {
        freq_hz: u32,
        name: &'static str,
        value: u64,
    },
}

/// Every per-channel counter, so a sink can start each one at zero as
/// dumphfdl does.
pub const COUNTERS: &[&str] = &[
    "demod.preamble.A2_found",
    "demod.preamble.M1_found",
    "demod.preamble.errors.M1_not_found",
    "frame.errors.bad_fcs",
    "frame.errors.too_short",
    "frame.dir.air2gnd",
    "frame.dir.gnd2air",
    "frames.good",
    "frames.processed",
    "lpdu.errors.bad_fcs",
    "lpdu.errors.too_short",
    "lpdus.good",
    "lpdus.processed",
];

type Sink = Box<dyn Fn(Stat) + Send + Sync>;
static SINK: OnceLock<Sink> = OnceLock::new();

/// Send every update to `sink`. The first call wins.
pub fn set_sink(sink: impl Fn(Stat) + Send + Sync + 'static) {
    let _ = SINK.set(Box::new(sink));
}

pub fn enabled() -> bool {
    SINK.get().is_some()
}

/// Count `name` on the channel at `freq_hz` (0: not a real channel, skipped).
pub(crate) fn count(freq_hz: u32, name: &'static str) {
    if freq_hz != 0 {
        if let Some(s) = SINK.get() {
            s(Stat::Count { freq_hz, name });
        }
    }
}

pub(crate) fn gauge(freq_hz: u32, name: &'static str, value: u64) {
    if freq_hz != 0 {
        if let Some(s) = SINK.get() {
            s(Stat::Gauge {
                freq_hz,
                name,
                value,
            });
        }
    }
}
