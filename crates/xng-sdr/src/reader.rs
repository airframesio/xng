//! A reader thread for radios whose library hands out samples from a blocking
//! call (bladeRF, Pluto, USRP), where the Airspy and HackRF libraries call
//! back on a thread of their own.
//!
//! The thread asks the library for the next block, converts it to
//! `Complex<f32>` and hands it to [`crate::IqSource::read`] through
//! [`crate::pump::SamplePump`]. A full channel drops the block (and counts
//! it) rather than stalling the thread, which would only move the overflow
//! into the device. The thread also keeps the loss counters the radio stats
//! read, and drops the blocks a retune leaves carrying the old frequency.

use crate::pump::{SamplePump, sample_channel};
use crate::{SdrError, StreamHealth};
use num_complex::Complex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::TrySendError;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often `read` looks for new losses to warn about.
const HEALTH_POLL: Duration = Duration::from_secs(1);
/// The skip count while a retune's control request runs: every block read
/// before it returns holds the old frequency, however many.
const SKIP_ALL: u64 = u64::MAX;

#[derive(Default)]
pub(crate) struct ReaderStats {
    blocks: AtomicU64,
    /// Samples dropped this side: blocks that found the channel full.
    chan_dropped: AtomicU64,
    /// Samples the device says it lost, when it can count them.
    pub(crate) dev_dropped: AtomicU64,
    /// Overruns of unknown size the device reported.
    pub(crate) overruns: AtomicU64,
    /// Samples still to throw away after a retune.
    skip: AtomicU64,
    /// Held by the thread from its skip check through its send, and by a
    /// retune around each change to `skip`: a block that saw the count before
    /// a retune is queued (and dropped with the queue) by the time the retune
    /// moves on.
    gate: Mutex<()>,
    /// Why the thread ended, when the device failed.
    error: Mutex<Option<String>>,
}

/// Whether a block of `n` samples is one a retune left to drop, counting it
/// off. [`SKIP_ALL`] drops every block until the retune sets a count.
fn take_skip(skip: &AtomicU64, n: u64) -> bool {
    let mut k = skip.load(Ordering::Relaxed);
    while k > 0 {
        let next = if k == SKIP_ALL { k } else { k.saturating_sub(n) };
        match skip.compare_exchange_weak(k, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(now) => k = now,
        }
    }
    false
}

pub(crate) struct Reader {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    pub(crate) stats: Arc<ReaderStats>,
    pump: SamplePump,
    last_check: Instant,
    /// Loss counters `[device, channel]` at the last warning check.
    warned: [u64; 2],
}

impl Reader {
    /// Start the thread. `recv` blocks for the next run of samples and
    /// appends them to its buffer; it returns with none after a timeout (so
    /// the thread can see a stop request) and an error when the device
    /// failed, which ends the stream.
    pub(crate) fn spawn<F>(name: &str, block_len: usize, mut recv: F) -> Result<Self, SdrError>
    where
        F: FnMut(&mut Vec<Complex<f32>>, &ReaderStats) -> Result<(), String> + Send + 'static,
    {
        let (tx, pump) = sample_channel();
        let stats = Arc::new(ReaderStats::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (st, sp) = (stats.clone(), stop.clone());
        let handle = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                while !sp.load(Ordering::Relaxed) {
                    let mut out = Vec::with_capacity(block_len);
                    if let Err(e) = recv(&mut out, &st) {
                        if !sp.load(Ordering::Relaxed) {
                            *st.error.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
                        }
                        break;
                    }
                    if out.is_empty() {
                        continue;
                    }
                    let n = out.len() as u64;
                    let _gate = st.gate.lock().unwrap_or_else(|p| p.into_inner());
                    // Read before a retune finished: discard it, not a loss.
                    if take_skip(&st.skip, n) {
                        continue;
                    }
                    st.blocks.fetch_add(1, Ordering::Relaxed);
                    match tx.try_send(out) {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => {
                            st.chan_dropped.fetch_add(n, Ordering::Relaxed);
                        }
                        Err(TrySendError::Disconnected(_)) => break,
                    }
                }
            })
            .map_err(|e| SdrError::Device(format!("could not start the {name} thread: {e}")))?;
        Ok(Self { stop, handle: Some(handle), stats, pump, last_check: Instant::now(), warned: [0; 2] })
    }

    /// Ask the thread to end; it sees the request when `recv` next returns.
    pub(crate) fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Stop the thread and wait for it. The device must stay open until this
    /// returns.
    pub(crate) fn stop(&mut self) {
        self.request_stop();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }

    /// Run a retune's control request so that no sample from before it
    /// passes as the new frequency's: every block read while `tune` runs is
    /// dropped, then `in_flight` more samples (what the library and the
    /// device may still hold), and what is already queued. The radio's own
    /// settling is the caller's to allow.
    pub(crate) fn retune(
        &mut self,
        in_flight: u64,
        tune: impl FnOnce() -> Result<(), SdrError>,
    ) -> Result<(), SdrError> {
        let gate = |s: &ReaderStats| drop(s.gate.lock().unwrap_or_else(|p| p.into_inner()));
        self.stats.skip.store(SKIP_ALL, Ordering::Relaxed);
        gate(&self.stats);
        if let Err(e) = tune() {
            self.stats.skip.store(0, Ordering::Relaxed);
            return Err(e);
        }
        let _g = self.stats.gate.lock().unwrap_or_else(|p| p.into_inner());
        self.stats.skip.store(in_flight, Ordering::Relaxed);
        self.pump.discard_queued();
        Ok(())
    }

    /// [`crate::IqSource::read`]: the next samples, with a warning on stderr
    /// when a loss counter grew in the last second.
    pub(crate) fn read(&mut self, radio: &str, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        if self.last_check.elapsed() >= HEALTH_POLL {
            self.last_check = Instant::now();
            let now = self.losses();
            if let Some(msg) = new_losses(radio, self.warned, now, &self.stats) {
                eprintln!("{msg}");
            }
            self.warned = now;
        }
        match self.pump.read(buf) {
            Err(SdrError::EndOfStream) => {
                let why = self.stats.error.lock().unwrap_or_else(|p| p.into_inner()).clone();
                Err(why.map_or(SdrError::EndOfStream, |e| SdrError::Device(format!("{radio}: {e}"))))
            }
            r => r,
        }
    }

    fn losses(&self) -> [u64; 2] {
        let s = &self.stats;
        [
            s.dev_dropped.load(Ordering::Relaxed) + s.overruns.load(Ordering::Relaxed),
            s.chan_dropped.load(Ordering::Relaxed),
        ]
    }

    /// [`crate::IqSource::stream_health`]: samples lost exactly (the device's
    /// own count, and blocks dropped because the reader fell behind) and
    /// overruns of unknown size.
    pub(crate) fn health(&self, radio: &str) -> StreamHealth {
        health(radio, &self.stats)
    }
}

fn health(radio: &str, s: &ReaderStats) -> StreamHealth {
    let (dev, chan) = (s.dev_dropped.load(Ordering::Relaxed), s.chan_dropped.load(Ordering::Relaxed));
    let overruns = s.overruns.load(Ordering::Relaxed);
    StreamHealth {
        dropped_samples: dev + chan,
        overruns,
        detail: Some(format!(
            "{radio} blocks={}, device_overruns={overruns}, device_dropped={dev}, chan_dropped={chan}",
            s.blocks.load(Ordering::Relaxed)
        )),
    }
}

/// The stream-health warning, when a loss counter grew since `last`: running
/// totals, then what is new since the last check.
fn new_losses(radio: &str, last: [u64; 2], now: [u64; 2], s: &ReaderStats) -> Option<String> {
    if now.iter().zip(&last).all(|(n, l)| n <= l) {
        return None;
    }
    Some(format!(
        "{radio} stream WARNING: device_overruns={}, device_dropped={} samples, chan_dropped={} samples over {} blocks \
         (new: +{}, +{})",
        s.overruns.load(Ordering::Relaxed),
        s.dev_dropped.load(Ordering::Relaxed),
        now[1],
        s.blocks.load(Ordering::Relaxed),
        now[0].saturating_sub(last[0]),
        now[1].saturating_sub(last[1])
    ))
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device that hands out blocks numbered from 0, `n` samples each.
    fn counting(n: usize) -> impl FnMut(&mut Vec<Complex<f32>>, &ReaderStats) -> Result<(), String> + Send {
        let mut k = 0.0f32;
        move |out, _| {
            std::thread::sleep(Duration::from_millis(1));
            out.resize(n, Complex::new(k, 0.0));
            k += 1.0;
            Ok(())
        }
    }

    #[test]
    fn blocks_arrive_in_order() {
        let mut r = Reader::spawn("test", 8, counting(8)).unwrap();
        let mut buf = [Complex::new(0.0f32, 0.0); 8];
        for want in 0..5 {
            assert_eq!(r.read("test", &mut buf).unwrap(), 8);
            assert_eq!(buf[0].re, want as f32);
        }
        assert_eq!(r.health("test").dropped_samples, 0);
    }

    #[test]
    fn a_device_error_ends_the_stream_with_its_reason() {
        let mut calls = 0;
        let mut r = Reader::spawn("test", 4, move |out, _| {
            calls += 1;
            if calls > 2 {
                return Err("unplugged".into());
            }
            out.resize(4, Complex::new(1.0, 0.0));
            Ok(())
        })
        .unwrap();
        let mut buf = [Complex::new(0.0f32, 0.0); 4];
        assert_eq!(r.read("test", &mut buf).unwrap(), 4);
        assert_eq!(r.read("test", &mut buf).unwrap(), 4);
        let e = r.read("test", &mut buf).unwrap_err().to_string();
        assert!(e.contains("test: unplugged"), "{e}");
    }

    #[test]
    fn a_slow_consumer_loses_whole_blocks_and_they_are_counted() {
        let mut r = Reader::spawn("test", 4, |out, _| {
            out.resize(4, Complex::new(0.0, 0.0));
            Ok(())
        })
        .unwrap();
        // Nobody reads: the channel fills, then blocks are dropped.
        let until = Instant::now() + Duration::from_secs(5);
        while r.health("test").dropped_samples == 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        r.stop();
        let h = r.health("test");
        assert!(h.dropped_samples > 0 && h.dropped_samples.is_multiple_of(4), "{h:?}");
        assert!(h.detail.unwrap().contains("chan_dropped="));
    }

    #[test]
    fn a_retune_drops_what_was_read_before_it() {
        let mut r = Reader::spawn("test", 8, counting(8)).unwrap();
        let mut buf = [Complex::new(0.0f32, 0.0); 8];
        r.read("test", &mut buf).unwrap();
        // Blocks read while the control request runs, and 16 samples after.
        r.retune(16, || {
            std::thread::sleep(Duration::from_millis(30));
            Ok(())
        })
        .unwrap();
        r.read("test", &mut buf).unwrap();
        // At 1 ms a block, the 30 ms request covers many blocks: the next
        // one delivered is well past the one read before the retune.
        assert!(buf[0].re >= 10.0, "old-frequency block {} passed", buf[0].re);
        assert_eq!(r.health("test").dropped_samples, 0, "skipped blocks are not losses");
    }

    #[test]
    fn a_failed_retune_keeps_the_stream_going() {
        let mut r = Reader::spawn("test", 8, counting(8)).unwrap();
        let mut buf = [Complex::new(0.0f32, 0.0); 8];
        assert!(r.retune(1 << 40, || Err(SdrError::Device("refused".into()))).is_err());
        assert_eq!(r.read("test", &mut buf).unwrap(), 8);
    }

    #[test]
    fn skip_counts_samples_and_skip_all_never_runs_out() {
        let skip = AtomicU64::new(0);
        assert!(!take_skip(&skip, 8));
        skip.store(SKIP_ALL, Ordering::Relaxed);
        assert!((0..1000).all(|_| take_skip(&skip, 1 << 20)));
        skip.store(20, Ordering::Relaxed);
        // 8 + 8 + 8 covers 20: three blocks go, the fourth stays.
        assert_eq!((0..10).filter(|_| take_skip(&skip, 8)).count(), 3);
    }

    #[test]
    fn a_loss_warns_once_not_forever() {
        let s = ReaderStats::default();
        assert_eq!(new_losses("x", [0; 2], [0; 2], &s), None);
        s.overruns.store(2, Ordering::Relaxed);
        let w = new_losses("x", [0; 2], [2, 0], &s).unwrap();
        assert!(w.contains("x stream WARNING: device_overruns=2") && w.contains("(new: +2, +0)"), "{w}");
        assert_eq!(new_losses("x", [2, 0], [2, 0], &s), None);
    }
}
