//! SDR capture and IQ replay sources.
//!
//! Everything downstream of this crate consumes the [`IqSource`] trait, so
//! decode cores are agnostic to whether samples come from hardware — SoapySDR
//! behind the `soapy` feature, or native backends behind `airspy` (R2/Mini,
//! libairspy), `airspyhf` (HF+/Discovery, libairspyhf), `hackrf` (libhackrf),
//! `limesdr` (LimeSuite), `rx888` (RX-888 mkII, pure Rust USB), `sdrplay`
//! (SDRplay's API, loaded at run time), `bladerf` (libbladeRF), `pluto`
//! (libiio), `usrp` (UHD), `rtlsdr` (librtlsdr) and `fobos` (RigExpert Fobos
//! SDR, libfobos) — or from
//! recorded IQ files (always available — the basis for regression testing
//! decode cores against golden captures).

#[cfg(feature = "airspy")]
pub mod airspy;
#[cfg(feature = "airspyhf")]
pub mod airspyhf;
#[cfg(feature = "fobos")]
pub mod fobos;
#[cfg(feature = "hackrf")]
pub mod hackrf;
#[cfg(feature = "rx888")]
pub mod rx888;
#[cfg(feature = "limesdr")]
pub mod limesdr;
#[cfg(feature = "bladerf")]
pub mod bladerf;
#[cfg(feature = "pluto")]
pub mod pluto;
#[cfg(feature = "usrp")]
pub mod usrp;
#[cfg(feature = "rtlsdr")]
pub mod rtlsdr;
pub mod rtlsdr_model;
#[cfg(feature = "soapy")]
pub mod rtlsdr_probe;
pub mod audio;
pub mod file;
#[cfg(any(
    feature = "airspy",
    feature = "airspyhf",
    feature = "hackrf",
    feature = "rx888",
    feature = "sdrplay",
    feature = "bladerf",
    feature = "pluto",
    feature = "usrp",
    feature = "rtlsdr",
    feature = "fobos"
))]
mod pump;
#[cfg(feature = "fobos")]
pub mod realddc;
#[cfg(any(feature = "bladerf", feature = "pluto", feature = "usrp"))]
mod reader;
#[cfg(feature = "sdrplay")]
pub mod sdrplay;
#[cfg(feature = "soapy")]
pub mod soapy;
pub mod soapy_runtime;

pub use audio::AudioWavSource;
pub use file::{FileIqSource, IqFormat};

use num_complex::Complex;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SdrError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("end of stream")]
    EndOfStream,
    #[error("device error: {0}")]
    Device(String),
    #[error("invalid configuration: {0}")]
    Config(String),
}

/// What a radio backend knows about its own losses, counted since it
/// opened. Backends that can see them (the device's own drop counter, or
/// transfers dropped because the reader fell behind) report them, so the
/// radio stats need not estimate loss from the wall clock.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamHealth {
    /// Samples known lost, exactly.
    pub dropped_samples: u64,
    /// Overrun events of unknown size (e.g. the device found its buffer full).
    pub overruns: u64,
    /// Free-form detail for logs.
    pub detail: Option<String>,
}

/// A source of complex baseband samples at a known rate and center frequency.
pub trait IqSource: Send {
    /// Sample rate in Hz.
    fn sample_rate(&self) -> f64;
    /// RF center frequency in Hz (0 for files without metadata).
    fn center_freq_hz(&self) -> u64;
    /// Read up to `buf.len()` samples. Returns the number of samples read;
    /// `Err(SdrError::EndOfStream)` when the source is exhausted.
    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError>;
    /// Move the capture to a new centre frequency while streaming, for
    /// modes that scan a band from one radio. Samples already in flight
    /// still belong to the old frequency; the caller drops a settling
    /// period. Sources that cannot retune (files, shared captures) refuse.
    fn retune(&mut self, _center_hz: u64) -> Result<(), SdrError> {
        Err(SdrError::Config("this source cannot retune".into()))
    }
    /// `(N, V)` when the source hands out [`SharedBlock`]s: block size and
    /// the overlap each block repeats from the one before.
    fn block_plan(&self) -> Option<(usize, usize)> {
        None
    }
    /// Opt into draining on graceful stop. Returning true means the producer
    /// observes this flag, flushes buffered blocks and closes the stream.
    /// Readers must then keep consuming until end of stream.
    fn drain_on_stop(&mut self, _stop: std::sync::Arc<std::sync::atomic::AtomicBool>) -> bool {
        false
    }
    /// The reader takes its channels from the blocks' transforms: from now on
    /// [`Self::read_block`] returns a block once its transform is no longer
    /// being computed elsewhere. Readers of plain samples don't ask, and don't
    /// wait.
    fn use_spectrum(&mut self) {}
    /// The next block, for sources with a [`Self::block_plan`]. A reader
    /// uses either this or [`Self::read`], not both.
    fn read_block(&mut self) -> Result<std::sync::Arc<SharedBlock>, SdrError> {
        Err(SdrError::Config("this source does not hand out blocks".into()))
    }
    /// Losses the backend has counted itself; `None` when it can't tell
    /// (the radio stats then estimate loss from the delivered rate).
    fn stream_health(&self) -> Option<StreamHealth> {
        None
    }
    /// Whether [`Self::read_borrowed`] works: the source already holds its
    /// samples in memory (a shared capture's chunks) and can lend them
    /// instead of copying them into a caller's buffer.
    fn lends(&self) -> bool {
        false
    }
    /// Borrow the next run of samples (valid until the next call), for a
    /// source whose [`Self::lends`] is true; others use [`Self::read`].
    fn read_borrowed(&mut self) -> Result<&[Complex<f32>], SdrError> {
        Err(SdrError::Config("this source cannot lend its samples; use read".into()))
    }
}

/// One block of a shared capture cut for overlap-save fast convolution: the
/// last `overlap` samples of the previous block, then `N − overlap` new
/// ones. Every session on the radio gets the same block, so its forward
/// transform is computed once, ahead of the sessions by a transform thread or
/// else by the first that needs it ([`Self::spectrum_or`]), and sessions
/// reading plain IQ take the new samples without a copy of their
/// own.
pub struct SharedBlock {
    /// Block number from the start of the stream (hop `N − overlap`); the
    /// stream starts with `overlap` zeros of history.
    pub index: u64,
    pub samples: Vec<Complex<f32>>,
    pub overlap: usize,
    /// How many of the new samples came from the radio: fewer than
    /// `N − overlap` only in the zero-padded blocks that end a stream.
    pub real: usize,
    /// The block's forward transform. Read it through [`Self::spectrum_or`],
    /// which waits for a thread that has it in hand.
    pub spectrum: std::sync::OnceLock<Vec<Complex<f32>>>,
    /// How many [`TransformJob`]s for this block are outstanding: while any
    /// is, wait for its `spectrum` rather than compute it here.
    jobs: (std::sync::Mutex<usize>, std::sync::Condvar),
}

impl SharedBlock {
    /// A block whose transform nobody has computed yet. See the fields.
    pub fn new(index: u64, samples: Vec<Complex<f32>>, overlap: usize, real: usize) -> Self {
        Self { index, samples, overlap, real, spectrum: Default::default(), jobs: Default::default() }
    }

    /// The radio samples this block adds to the stream.
    pub fn new_samples(&self) -> &[Complex<f32>] {
        &self.samples[self.overlap..self.overlap + self.real]
    }

    /// The block's transform: from the thread that has it, else computed
    /// here by `transform`, once for every session.
    pub fn spectrum_or(&self, transform: impl FnOnce(&[Complex<f32>]) -> Vec<Complex<f32>>) -> &[Complex<f32>] {
        self.wait_transform();
        self.spectrum.get_or_init(|| transform(&self.samples))
    }

    /// Wait while a [`TransformJob`] for this block is outstanding.
    pub fn wait_transform(&self) {
        let (jobs, done) = &self.jobs;
        let guard = jobs.lock().unwrap_or_else(|e| e.into_inner());
        drop(done.wait_while(guard, |n| *n > 0).unwrap_or_else(|e| e.into_inner()));
    }
}

/// A block handed to a transform thread. Sessions wait for the block's
/// spectrum while the job exists; dropping it, done or not (the thread's
/// queue was full, or the thread died), lets them go on, and compute the
/// transform themselves if it is still missing.
pub struct TransformJob(std::sync::Arc<SharedBlock>);

impl TransformJob {
    pub fn new(block: std::sync::Arc<SharedBlock>) -> Self {
        *block.jobs.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        Self(block)
    }

    /// Compute the transform, unless the sessions have all let go of the block
    /// and only the job still holds it.
    pub fn run(self, transform: impl FnOnce(&[Complex<f32>]) -> Vec<Complex<f32>>) {
        if std::sync::Arc::strong_count(&self.0) == 1 {
            return;
        }
        self.0.spectrum.get_or_init(|| transform(&self.0.samples));
    }
}

impl Drop for TransformJob {
    fn drop(&mut self) {
        let (jobs, done) = &self.0.jobs;
        *jobs.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        done.notify_all();
    }
}

/// Wraps a source behind a frequency converter (an upconverter such as a
/// SpyVerter or Ham It Up for HF, or a downconverter): the radio is tuned
/// to `wanted + offset_hz`, while callers keep seeing and asking for the
/// wanted frequency. SoapySDR radios apply the offset themselves; this is
/// for the native backends.
pub struct OffsetSource<S> {
    inner: S,
    offset_hz: i64,
}

impl<S: IqSource> OffsetSource<S> {
    pub fn new(inner: S, offset_hz: i64) -> Self {
        Self { inner, offset_hz }
    }

    /// The hardware frequency for a wanted one.
    pub fn tuned_hz(wanted_hz: u64, offset_hz: i64) -> Result<u64, SdrError> {
        converter_tuned_hz(wanted_hz, offset_hz)
    }
}

/// The frequency to tune the radio to so `wanted_hz` comes through a
/// converter of `offset_hz` (see [`OffsetSource`]).
pub fn converter_tuned_hz(wanted_hz: u64, offset_hz: i64) -> Result<u64, SdrError> {
    let f = wanted_hz as i64 + offset_hz;
    if f <= 0 {
        return Err(SdrError::Config(format!(
            "frequency offset {offset_hz} Hz puts the tuned frequency at {f} Hz"
        )));
    }
    Ok(f as u64)
}

impl<S: IqSource> IqSource for OffsetSource<S> {
    fn sample_rate(&self) -> f64 {
        self.inner.sample_rate()
    }

    fn center_freq_hz(&self) -> u64 {
        (self.inner.center_freq_hz() as i64 - self.offset_hz).max(0) as u64
    }

    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        self.inner.read(buf)
    }

    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        self.inner.retune(Self::tuned_hz(center_hz, self.offset_hz)?)
    }

    fn stream_health(&self) -> Option<StreamHealth> {
        self.inner.stream_health()
    }
}

/// The frequency (or rate) to ask a radio with this clock error for, to get
/// `hz`. `ppm` is positive when the radio's clock runs fast, so that carriers
/// read low; a carrier that reads N ppm high needs `ppm = -N`.
#[cfg(any(feature = "airspy", feature = "hackrf", feature = "limesdr", feature = "rx888", feature = "bladerf", feature = "pluto", feature = "usrp", feature = "rtlsdr", feature = "fobos", test))]
pub(crate) fn clock_corrected(hz: f64, ppm: f64) -> f64 {
    hz / (1.0 + ppm * 1e-6)
}

/// Refuse a clock correction no radio needs (a typo, or Hz given as ppm).
#[cfg(any(feature = "airspy", feature = "hackrf", feature = "limesdr", feature = "rx888", feature = "bladerf", feature = "pluto", feature = "usrp", feature = "rtlsdr", feature = "fobos", test))]
pub(crate) fn check_ppm(radio: &str, ppm: f64) -> Result<(), SdrError> {
    if ppm.is_finite() && ppm.abs() <= 200.0 {
        Ok(())
    } else {
        Err(SdrError::Config(format!("{radio} ppm {ppm} is out of range (+/-200)")))
    }
}

#[cfg(test)]
mod ppm_tests {
    use super::*;

    #[test]
    fn ppm_moves_the_tuning_against_the_clock_error() {
        // A clock 0.51 ppm slow (carriers read high): ask for a little more.
        let want = 1_545_550_000.0;
        let ask = clock_corrected(want, -0.51);
        assert!((ask - want - 788.2).abs() < 1.0, "{}", ask - want);
        assert!(clock_corrected(want, 0.51) < want);
        assert_eq!(clock_corrected(want, 0.0), want);
    }

    #[test]
    fn absurd_corrections_are_refused() {
        for ok in [0.0, -0.34, 200.0, -200.0] {
            assert!(check_ppm("x", ok).is_ok(), "{ok}");
        }
        for bad in [200.1, -558.0, f64::NAN, f64::INFINITY] {
            assert!(check_ppm("x", bad).is_err(), "{bad}");
        }
    }
}

#[cfg(test)]
mod offset_tests {
    use super::*;

    struct Fake {
        center: u64,
    }

    impl IqSource for Fake {
        fn sample_rate(&self) -> f64 {
            1e6
        }
        fn center_freq_hz(&self) -> u64 {
            self.center
        }
        fn read(&mut self, _buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
            Ok(0)
        }
        fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
            self.center = center_hz;
            Ok(())
        }
    }

    #[test]
    fn upconverter_shifts_tuning_and_reports_the_wanted_frequency() {
        // SpyVerter: HF 10 MHz arrives at 130 MHz.
        let mut s = OffsetSource::new(Fake { center: 130_000_000 }, 120_000_000);
        assert_eq!(s.center_freq_hz(), 10_000_000);
        s.retune(13_270_000).unwrap();
        assert_eq!(s.inner.center, 133_270_000);
        assert_eq!(s.center_freq_hz(), 13_270_000);
    }

    #[test]
    fn downconverter_offset_is_negative_and_never_below_zero() {
        assert_eq!(OffsetSource::<Fake>::tuned_hz(2_400_000_000, -1_998_000_000).unwrap(), 402_000_000);
        assert!(OffsetSource::<Fake>::tuned_hz(5_000_000, -125_000_000).is_err());
    }
}
