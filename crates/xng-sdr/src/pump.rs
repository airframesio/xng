//! Bounded channel between a vendor USB callback thread and [`crate::IqSource::read`].
//!
//! The vendor libraries deliver samples on their own thread via a C callback
//! (the bladeRF, Pluto and USRP backends run a thread that does the same,
//! see `reader.rs`).
//! The callback converts each transfer into an owned `Vec` and `try_send`s it;
//! a full channel drops the transfer (slow consumer) rather than stalling the
//! USB thread, which would overflow the device's own buffers anyway.

use num_complex::Complex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::Duration;

use crate::SdrError;

/// ~1 s of headroom at typical transfer sizes (65536 samples each).
const CHANNEL_DEPTH: usize = 64;

pub(crate) fn sample_channel() -> (SyncSender<Vec<Complex<f32>>>, SamplePump) {
    let (tx, rx) = sync_channel(CHANNEL_DEPTH);
    (tx, SamplePump { rx, pending: Vec::new(), pos: 0 })
}

pub(crate) struct SamplePump {
    rx: Receiver<Vec<Complex<f32>>>,
    pending: Vec<Complex<f32>>,
    pos: usize,
}

impl SamplePump {
    /// Throw away every sample already queued or half-read (after a retune,
    /// say), without waiting for more.
    // The retunes of the HackRF, RX-888, SDRplay, RTL-SDR, Fobos and reader-thread backends.
    #[cfg_attr(
        not(any(
            feature = "hackrf",
            feature = "rx888",
            feature = "sdrplay",
            feature = "bladerf",
            feature = "pluto",
            feature = "usrp",
            feature = "rtlsdr",
            feature = "fobos"
        )),
        allow(dead_code)
    )]
    pub(crate) fn discard_queued(&mut self) {
        self.pending.clear();
        self.pos = 0;
        while self.rx.try_recv().is_ok() {}
    }

    pub(crate) fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        if self.pos >= self.pending.len() {
            self.pending = match self.rx.recv_timeout(Duration::from_secs(2)) {
                Ok(v) => v,
                Err(RecvTimeoutError::Timeout) => {
                    return Err(SdrError::Device("no samples from device for 2 s".into()));
                }
                Err(RecvTimeoutError::Disconnected) => return Err(SdrError::EndOfStream),
            };
            self.pos = 0;
        }
        let n = buf.len().min(self.pending.len() - self.pos);
        buf[..n].copy_from_slice(&self.pending[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discard_queued_drops_old_samples_and_keeps_new_ones() {
        let (tx, mut pump) = sample_channel();
        let old = |v: f32| vec![Complex::new(v, 0.0); 4];
        tx.send(old(1.0)).unwrap();
        tx.send(old(2.0)).unwrap();
        let mut buf = [Complex::new(0.0f32, 0.0); 2];
        assert_eq!(pump.read(&mut buf).unwrap(), 2); // half of the first
        pump.discard_queued();
        tx.send(old(3.0)).unwrap();
        assert_eq!(pump.read(&mut buf).unwrap(), 2);
        assert_eq!(buf[0].re, 3.0, "only samples sent after the discard");
    }
}
