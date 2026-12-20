//! Native HackRF capture via libhackrf (GPL-2.0-or-later library, linked
//! dynamically; the FFI declarations below are transcribed from hackrf.h).
//!
//! Direct FFI, so a HackRF works without SoapySDR and SoapyHackRF. Three
//! things this gives a long-running station that the SoapySDR route does not:
//! - **Real loss counts.** The firmware's M0 core counts every time it found
//!   the USB buffer full and had to discard samples (`num_shortfalls` in
//!   `hackrf_get_m0_state`). Those, and any transfer this side drops because
//!   the decoder fell behind, are counted, reported to the radio stats
//!   through [`crate::IqSource::stream_health`], and named in a warning
//!   when they grow, as the Airspy backend does.
//! - **Frequency correction.** SoapyHackRF has none (`setFrequency(CORR)
//!   unknown name`); here `ppm` scales the tuned frequency and the sample
//!   rate, so a radio whose clock is off is corrected at the source.
//! - **The gain stages by name**, with the hardware's step sizes: the RF
//!   amplifier (0 or 14 dB), LNA (0-40 dB in 8 dB steps) and VGA (0-62 dB
//!   in 2 dB steps).
//!
//! libhackrf delivers 8-bit signed IQ on its own USB thread; the callback
//! scales it to `Complex<f32>` there and hands each transfer to
//! [`crate::IqSource::read`] through [`crate::pump::SamplePump`], as the
//! Airspy backends do.

use crate::pump::{SamplePump, sample_channel};
use crate::{IqSource, SdrError, StreamHealth};
use num_complex::Complex;
use std::ffi::{CStr, CString};
use std::os::raw::{c_int, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

mod ffi {
    use std::os::raw::{c_char, c_int, c_void};

    pub enum Device {}

    #[repr(C)]
    pub struct Transfer {
        pub device: *mut Device,
        pub buffer: *mut u8,
        pub buffer_length: c_int,
        pub valid_length: c_int,
        pub rx_ctx: *mut c_void,
        pub tx_ctx: *mut c_void,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct M0State {
        pub requested_mode: u16,
        pub request_flag: u16,
        pub active_mode: u32,
        pub m0_count: u32,
        pub m4_count: u32,
        pub num_shortfalls: u32,
        pub longest_shortfall: u32,
        pub shortfall_limit: u32,
        pub threshold: u32,
        pub next_mode: u32,
        pub error: u32,
    }

    #[repr(C)]
    pub struct DeviceList {
        pub serial_numbers: *mut *mut c_char,
        pub usb_board_ids: *mut c_int,
        pub usb_device_index: *mut c_int,
        pub devicecount: c_int,
        pub usb_devices: *mut *mut c_void,
        pub usb_devicecount: c_int,
    }

    pub const HACKRF_SUCCESS: c_int = 0;

    pub type SampleBlockCb = unsafe extern "C" fn(*mut Transfer) -> c_int;

    extern "C" {
        pub fn hackrf_init() -> c_int;
        pub fn hackrf_library_version() -> *const c_char;
        pub fn hackrf_library_release() -> *const c_char;
        pub fn hackrf_device_list() -> *mut DeviceList;
        pub fn hackrf_device_list_free(list: *mut DeviceList);
        pub fn hackrf_open(device: *mut *mut Device) -> c_int;
        pub fn hackrf_open_by_serial(serial: *const c_char, device: *mut *mut Device) -> c_int;
        pub fn hackrf_close(device: *mut Device) -> c_int;
        pub fn hackrf_start_rx(device: *mut Device, cb: SampleBlockCb, rx_ctx: *mut c_void) -> c_int;
        pub fn hackrf_stop_rx(device: *mut Device) -> c_int;
        pub fn hackrf_get_m0_state(device: *mut Device, value: *mut M0State) -> c_int;
        pub fn hackrf_set_freq(device: *mut Device, freq_hz: u64) -> c_int;
        pub fn hackrf_set_sample_rate(device: *mut Device, freq_hz: f64) -> c_int;
        pub fn hackrf_set_baseband_filter_bandwidth(device: *mut Device, bandwidth_hz: u32) -> c_int;
        pub fn hackrf_compute_baseband_filter_bw(bandwidth_hz: u32) -> u32;
        pub fn hackrf_set_amp_enable(device: *mut Device, value: u8) -> c_int;
        pub fn hackrf_set_lna_gain(device: *mut Device, value: u32) -> c_int;
        pub fn hackrf_set_vga_gain(device: *mut Device, value: u32) -> c_int;
        pub fn hackrf_set_antenna_enable(device: *mut Device, value: u8) -> c_int;
        pub fn hackrf_error_name(errcode: c_int) -> *const c_char;
    }
}

/// HackRF One / Pro receive range.
pub const FREQ_MIN_HZ: u64 = 1_000_000;
pub const FREQ_MAX_HZ: u64 = 7_250_000_000;
/// The RF amplifier is either off or 14 dB.
pub const AMP_DB: u32 = 14;
pub const LNA_MAX_DB: u32 = 40;
pub const LNA_STEP_DB: u32 = 8;
pub const VGA_MAX_DB: u32 = 62;
pub const VGA_STEP_DB: u32 = 2;
/// How often `read` asks the firmware for its shortfall count.
const HEALTH_POLL: Duration = Duration::from_secs(1);
/// Transfers libhackrf keeps queued on the USB bus (`TRANSFER_COUNT`), plus
/// one completing as the retune's control request returns: what can still
/// carry the old frequency's samples once the radio has retuned.
const IN_FLIGHT_TRANSFERS: u64 = 5;
/// The skip count while the retune's control request runs: every transfer
/// that completes before it returns holds the old frequency, however many.
const SKIP_ALL: u64 = u64::MAX;

/// libhackrf's version and release strings (linkage smoke test; works
/// without hardware).
pub fn lib_version() -> (String, String) {
    unsafe {
        let v = CStr::from_ptr(ffi::hackrf_library_version()).to_string_lossy().into_owned();
        let r = CStr::from_ptr(ffi::hackrf_library_release()).to_string_lossy().into_owned();
        (v, r)
    }
}

/// `hackrf_init` once per process (it sets up the libusb context every
/// device shares; it is never torn down, so a reopen needs no init).
fn init() -> Result<(), SdrError> {
    static INIT: OnceLock<c_int> = OnceLock::new();
    check("hackrf_init", *INIT.get_or_init(|| unsafe { ffi::hackrf_init() }))
}

fn error_name(ret: c_int) -> String {
    unsafe { CStr::from_ptr(ffi::hackrf_error_name(ret)).to_string_lossy().into_owned() }
}

fn check(what: &str, ret: c_int) -> Result<(), SdrError> {
    if ret == ffi::HACKRF_SUCCESS {
        Ok(())
    } else {
        Err(SdrError::Device(format!("{what}: {} ({ret})", error_name(ret))))
    }
}

/// Serial numbers of the attached HackRFs.
pub fn enumerate() -> Result<Vec<String>, SdrError> {
    init()?;
    let list = unsafe { ffi::hackrf_device_list() };
    if list.is_null() {
        return Err(SdrError::Device("hackrf_device_list failed".into()));
    }
    let l = unsafe { &*list };
    let serials = (0..l.devicecount.max(0) as usize)
        .map(|k| unsafe {
            let p = *l.serial_numbers.add(k);
            if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
        })
        .collect();
    unsafe { ffi::hackrf_device_list_free(list) };
    Ok(serials)
}

/// The analog front end, as the hardware takes it.
#[derive(Clone, Debug, PartialEq)]
pub struct HackrfGain {
    /// RF amplifier: off or [`AMP_DB`].
    pub amp: bool,
    /// LNA (IF) gain, dB, a multiple of [`LNA_STEP_DB`] up to [`LNA_MAX_DB`].
    pub lna_db: u32,
    /// VGA (baseband) gain, dB, a multiple of [`VGA_STEP_DB`] up to [`VGA_MAX_DB`].
    pub vga_db: u32,
}

impl HackrfGain {
    /// The nearest setting the hardware can do to these stage gains (dB),
    /// rounding each down to its step and clamping it to its range.
    pub fn from_stages(amp_db: f64, lna_db: f64, vga_db: f64) -> Self {
        let step = |db: f64, step: u32, max: u32| {
            let v = (db.max(0.0) as u32).min(max);
            v - v % step
        };
        Self {
            amp: amp_db >= AMP_DB as f64 / 2.0,
            lna_db: step(lna_db, LNA_STEP_DB, LNA_MAX_DB),
            vga_db: step(vga_db, VGA_STEP_DB, VGA_MAX_DB),
        }
    }

    /// An overall gain, spread as SoapyHackRF spreads it: the amplifier
    /// first (when at least its 14 dB is asked for), then the LNA, then
    /// the VGA.
    pub fn from_total(total_db: f64) -> Self {
        let mut left = total_db.max(0.0);
        let amp = left >= AMP_DB as f64;
        if amp {
            left -= AMP_DB as f64;
        }
        let lna = (left as u32).min(LNA_MAX_DB);
        let lna = lna - lna % LNA_STEP_DB;
        left -= lna as f64;
        Self::from_stages(if amp { AMP_DB as f64 } else { 0.0 }, lna as f64, left)
    }
}

impl std::fmt::Display for HackrfGain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AMP {} dB, LNA {} dB, VGA {} dB", if self.amp { AMP_DB } else { 0 }, self.lna_db, self.vga_db)
    }
}

/// How to open a HackRF.
#[derive(Clone, Debug)]
pub struct HackrfConfig {
    /// Serial number (or its tail; libhackrf matches the end of the string).
    pub serial: Option<String>,
    pub sample_rate: f64,
    /// The frequency to receive, before `ppm` correction.
    pub center_freq_hz: u64,
    pub gain: HackrfGain,
    /// Baseband filter width; `None` picks the widest no wider than 3/4 of
    /// the sample rate (what hackrf_transfer does).
    pub baseband_filter_hz: Option<f64>,
    /// Antenna port power (bias tee).
    pub bias: bool,
    /// The radio's clock error in ppm: positive when its clock runs fast,
    /// so that carriers read low. A carrier that reads N ppm high needs
    /// `ppm = -N`. Corrects the tuning and the sample rate.
    pub ppm: f64,
}

#[derive(Default)]
struct StreamStats {
    transfers: AtomicU64,
    /// Samples dropped this side: transfers that found the channel full.
    chan_dropped: AtomicU64,
    /// Transfers still to throw away after a retune (old-frequency samples).
    skip: AtomicU64,
    /// Held by the callback from its skip check through its send, and by a
    /// retune around each change to `skip`: a transfer that saw the count
    /// before a retune is queued (and dropped with the queue) by the time the
    /// retune moves on.
    gate: std::sync::Mutex<()>,
    /// Firmware shortfalls since the stream started and the longest one
    /// (bytes), kept by the poll thread.
    shortfalls: AtomicU64,
    longest_shortfall: AtomicU64,
}

struct StreamCtx {
    tx: SyncSender<Vec<Complex<f32>>>,
    stats: Arc<StreamStats>,
}

/// Whether a finished transfer is one a retune left to drop, counting it
/// off. [`SKIP_ALL`] drops every transfer until the retune sets a count.
fn take_skip(skip: &AtomicU64) -> bool {
    let mut k = skip.load(Ordering::Relaxed);
    while k > 0 {
        let next = if k == SKIP_ALL { k } else { k - 1 };
        match skip.compare_exchange_weak(k, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(now) => k = now,
        }
    }
    false
}

unsafe extern "C" fn rx_callback(transfer: *mut ffi::Transfer) -> c_int {
    let t = &*transfer;
    let ctx = &*(t.rx_ctx as *const StreamCtx);
    let n = (t.valid_length.max(0) as usize) / 2;
    if n == 0 {
        return 0;
    }
    let _gate = ctx.stats.gate.lock().unwrap_or_else(|e| e.into_inner());
    // A transfer captured before a retune: discard it, not a loss.
    if take_skip(&ctx.stats.skip) {
        return 0;
    }
    let raw = std::slice::from_raw_parts(t.buffer as *const i8, n * 2);
    let mut out = Vec::with_capacity(n);
    convert(raw, &mut out);
    ctx.stats.transfers.fetch_add(1, Ordering::Relaxed);
    // Never block the USB thread: a slow consumer would only move the
    // overflow into the device. Count what is dropped instead.
    if ctx.tx.try_send(out).is_err() {
        ctx.stats.chan_dropped.fetch_add(n as u64, Ordering::Relaxed);
    }
    0
}

/// 8-bit signed interleaved IQ to `Complex<f32>` in [-1, 1).
fn convert(raw: &[i8], out: &mut Vec<Complex<f32>>) {
    const SCALE: f32 = 1.0 / 128.0;
    out.extend(raw.as_chunks::<2>().0.iter().map(|&[i, q]| Complex::new(i as f32 * SCALE, q as f32 * SCALE)));
}

/// The frequency to ask a radio with this clock error for, to receive `hz`.
fn corrected(hz: f64, ppm: f64) -> f64 {
    hz / (1.0 + ppm * 1e-6)
}

/// A single-channel RX capture from a HackRF One or Pro.
pub struct HackrfIqSource {
    dev: *mut ffi::Device,
    // Referenced by the USB callback until hackrf_stop_rx returns.
    _ctx: Box<StreamCtx>,
    pump: SamplePump,
    sample_rate: f64,
    center_freq_hz: u64,
    ppm: f64,
    stats: Arc<StreamStats>,
    /// The firmware poll thread (see [`poll_thread`]); stopped and joined in
    /// Drop, before the device closes.
    poller: Option<(Arc<std::sync::atomic::AtomicBool>, std::thread::JoinHandle<()>)>,
    last_check: Instant,
    /// Loss counters `[shortfalls, chan_dropped]` at the last warning check.
    warned: [u64; 2],
}

// The device handle is used by the owning thread (`retune`, teardown in
// Drop) and by the poll thread for its status requests, which libusb
// serialises; samples arrive via the channel.
unsafe impl Send for HackrfIqSource {}

/// Device handle for the poll thread.
struct DevPtr(*mut ffi::Device);
unsafe impl Send for DevPtr {}

/// Once a second, read the firmware's shortfall counter (USB buffer found
/// full, samples discarded on the device) into `stats`, until `stop`. On its
/// own thread: libhackrf's status request has no timeout, so a device that
/// stops answering must not hold up `read`, whose own 2 s timeout reports
/// the stall. A failed request is skipped until the next second.
fn poll_thread(dev: DevPtr, stats: Arc<StreamStats>, stop: Arc<std::sync::atomic::AtomicBool>) {
    let mut base: Option<u32> = None;
    while !stop.load(Ordering::Relaxed) {
        let mut st = ffi::M0State::default();
        if unsafe { ffi::hackrf_get_m0_state(dev.0, &mut st) } == ffi::HACKRF_SUCCESS {
            // The counter is not reset by a new stream: count from the first read.
            let b = *base.get_or_insert(st.num_shortfalls);
            stats.shortfalls.store(st.num_shortfalls.wrapping_sub(b) as u64, Ordering::Relaxed);
            stats.longest_shortfall.fetch_max(st.longest_shortfall as u64, Ordering::Relaxed);
        }
        // Sleep in short steps so Drop needn't wait out a whole second.
        let until = Instant::now() + HEALTH_POLL;
        while !stop.load(Ordering::Relaxed) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl HackrfIqSource {
    /// Open (optionally by serial), configure, tune and start streaming.
    pub fn open(cfg: &HackrfConfig) -> Result<Self, SdrError> {
        if !(FREQ_MIN_HZ..=FREQ_MAX_HZ).contains(&cfg.center_freq_hz) {
            return Err(SdrError::Config(format!(
                "hackrf tunes 1 MHz .. 7.25 GHz; {} Hz is outside",
                cfg.center_freq_hz
            )));
        }
        if !cfg.sample_rate.is_finite() || cfg.sample_rate <= 0.0 {
            return Err(SdrError::Config(format!("hackrf sample rate {} is not a rate", cfg.sample_rate)));
        }
        if !cfg.ppm.is_finite() || cfg.ppm.abs() > 200.0 {
            return Err(SdrError::Config(format!("hackrf ppm {} is out of range (+/-200)", cfg.ppm)));
        }
        init()?;
        let mut dev: *mut ffi::Device = std::ptr::null_mut();
        let ret = match &cfg.serial {
            Some(sn) => {
                let c = CString::new(sn.as_str()).map_err(|_| SdrError::Config("hackrf serial has a NUL".into()))?;
                unsafe { ffi::hackrf_open_by_serial(c.as_ptr(), &mut dev) }
            }
            None => unsafe { ffi::hackrf_open(&mut dev) },
        };
        if ret != ffi::HACKRF_SUCCESS {
            return Err(SdrError::Device(format!(
                "hackrf_open: {} (no HackRF connected{}, or it is in use?)",
                error_name(ret),
                if cfg.serial.is_some() { " with that serial" } else { "" }
            )));
        }
        let guard = scopeguard(dev);

        let rate = corrected(cfg.sample_rate, cfg.ppm);
        check("set_sample_rate", unsafe { ffi::hackrf_set_sample_rate(dev, rate) })?;
        let filter = cfg.baseband_filter_hz.unwrap_or(cfg.sample_rate * 0.75).max(0.0) as u32;
        let filter = unsafe { ffi::hackrf_compute_baseband_filter_bw(filter) };
        check("set_baseband_filter_bandwidth", unsafe { ffi::hackrf_set_baseband_filter_bandwidth(dev, filter) })?;
        check("set_amp_enable", unsafe { ffi::hackrf_set_amp_enable(dev, cfg.gain.amp as u8) })?;
        check("set_lna_gain", unsafe { ffi::hackrf_set_lna_gain(dev, cfg.gain.lna_db) })?;
        check("set_vga_gain", unsafe { ffi::hackrf_set_vga_gain(dev, cfg.gain.vga_db) })?;
        check("set_antenna_enable", unsafe { ffi::hackrf_set_antenna_enable(dev, cfg.bias as u8) })?;
        let tuned = corrected(cfg.center_freq_hz as f64, cfg.ppm).round() as u64;
        check("set_freq", unsafe { ffi::hackrf_set_freq(dev, tuned) })?;

        let (tx, pump) = sample_channel();
        let stats = Arc::new(StreamStats::default());
        let ctx = Box::new(StreamCtx { tx, stats: stats.clone() });
        check("start_rx", unsafe {
            ffi::hackrf_start_rx(dev, rx_callback, &*ctx as *const StreamCtx as *mut c_void)
        })?;
        std::mem::forget(guard);

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let poller = {
            let (d, st, sp) = (DevPtr(dev), stats.clone(), stop.clone());
            std::thread::Builder::new()
                .name("hackrf-health".into())
                .spawn(move || poll_thread(d, st, sp))
                .ok()
                .map(|h| (stop, h))
        };
        Ok(Self {
            dev,
            _ctx: ctx,
            pump,
            sample_rate: cfg.sample_rate,
            center_freq_hz: cfg.center_freq_hz,
            ppm: cfg.ppm,
            stats,
            poller,
            last_check: Instant::now(),
            warned: [0; 2],
        })
    }

    /// The baseband filter libhackrf will pick for a requested width.
    pub fn filter_for(bandwidth_hz: f64) -> u32 {
        unsafe { ffi::hackrf_compute_baseband_filter_bw(bandwidth_hz.max(0.0) as u32) }
    }

}

fn scopeguard(dev: *mut ffi::Device) -> impl Drop {
    struct G(*mut ffi::Device);
    impl Drop for G {
        fn drop(&mut self) {
            unsafe { ffi::hackrf_close(self.0) };
        }
    }
    G(dev)
}

/// The stream-health warning, when a loss counter grew since `last`:
/// running totals, then what is new since the last check.
fn new_losses(last: [u64; 2], now: [u64; 2], transfers: u64, longest: u32) -> Option<String> {
    if now.iter().zip(&last).all(|(n, l)| n <= l) {
        return None;
    }
    let [short, chan] = now;
    Some(format!(
        "hackrf stream WARNING: firmware_shortfalls={short} (longest {longest} bytes), chan_dropped={chan} samples \
         over {transfers} transfers (new: +{}, +{})",
        short.saturating_sub(last[0]),
        chan.saturating_sub(last[1])
    ))
}

impl Drop for HackrfIqSource {
    fn drop(&mut self) {
        if let Some((stop, h)) = self.poller.take() {
            stop.store(true, Ordering::Relaxed);
            let _ = h.join();
        }
        unsafe {
            ffi::hackrf_stop_rx(self.dev);
            ffi::hackrf_close(self.dev);
        }
    }
}

impl IqSource for HackrfIqSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn center_freq_hz(&self) -> u64 {
        self.center_freq_hz
    }

    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        if !(FREQ_MIN_HZ..=FREQ_MAX_HZ).contains(&center_hz) {
            return Err(SdrError::Config(format!("hackrf tunes 1 MHz .. 7.25 GHz; {center_hz} Hz is outside")));
        }
        let tuned = corrected(center_hz as f64, self.ppm).round() as u64;
        // Samples from before the retune must not pass as the new
        // frequency's: skip every transfer that completes while the control
        // request runs (as many as it takes), then the ones still on the bus
        // once it returns, and drop what is already queued. (The radio's PLL
        // settling is the caller's to allow.)
        // The gate orders this against a callback between its check and its
        // send; the control request itself runs outside it.
        let gate = || self.stats.gate.lock().unwrap_or_else(|e| e.into_inner());
        {
            let _g = gate();
            self.stats.skip.store(SKIP_ALL, Ordering::Relaxed);
        }
        if let Err(e) = check("set_freq", unsafe { ffi::hackrf_set_freq(self.dev, tuned) }) {
            self.stats.skip.store(0, Ordering::Relaxed);
            return Err(e);
        }
        let _g = gate();
        self.stats.skip.store(IN_FLIGHT_TRANSFERS, Ordering::Relaxed);
        self.pump.discard_queued();
        self.center_freq_hz = center_hz;
        Ok(())
    }

    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        // Stream-health watchdog, once a second from the poll thread's
        // counters: warn only when the device or the pipeline lost samples
        // since the last check, silent when healthy.
        if self.last_check.elapsed() >= HEALTH_POLL {
            self.last_check = Instant::now();
            let s = &self.stats;
            let now = [s.shortfalls.load(Ordering::Relaxed), s.chan_dropped.load(Ordering::Relaxed)];
            let longest = s.longest_shortfall.load(Ordering::Relaxed) as u32;
            if let Some(msg) = new_losses(self.warned, now, s.transfers.load(Ordering::Relaxed), longest) {
                eprintln!("{msg}");
            }
            self.warned = now;
        }
        self.pump.read(buf)
    }

    /// Samples in transfers dropped because the reader fell behind, and the
    /// firmware's shortfalls (USB buffer found full; their size is unknown,
    /// so they count as overruns).
    fn stream_health(&self) -> Option<StreamHealth> {
        Some(health(&self.stats))
    }
}

fn health(s: &StreamStats) -> StreamHealth {
    let shortfalls = s.shortfalls.load(Ordering::Relaxed);
    StreamHealth {
        dropped_samples: s.chan_dropped.load(Ordering::Relaxed),
        overruns: shortfalls,
        detail: Some(format!(
            "hackrf transfers={}, firmware_shortfalls={shortfalls} (longest {} bytes)",
            s.transfers.load(Ordering::Relaxed),
            s.longest_shortfall.load(Ordering::Relaxed)
        )),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn health_reports_dropped_samples_and_firmware_shortfalls() {
        let s = super::StreamStats::default();
        assert_eq!(super::health(&s).dropped_samples, 0);
        s.transfers.store(200, Ordering::Relaxed);
        s.chan_dropped.store(131_072, Ordering::Relaxed);
        s.shortfalls.store(3, Ordering::Relaxed);
        s.longest_shortfall.store(16_384, Ordering::Relaxed);
        let h = super::health(&s);
        assert_eq!((h.dropped_samples, h.overruns), (131_072, 3));
        let d = h.detail.unwrap();
        assert!(d.contains("transfers=200") && d.contains("firmware_shortfalls=3 (longest 16384 bytes)"), "{d}");
    }

    #[test]
    fn a_retune_skips_every_transfer_until_it_returns_then_those_in_flight() {
        let skip = std::sync::atomic::AtomicU64::new(0);
        assert!(!super::take_skip(&skip), "nothing to skip outside a retune");
        // A slow control request: however many transfers finish meanwhile.
        skip.store(super::SKIP_ALL, Ordering::Relaxed);
        assert!((0..1_000).all(|_| super::take_skip(&skip)));
        // The request returned: exactly the transfers still in flight.
        skip.store(super::IN_FLIGHT_TRANSFERS, Ordering::Relaxed);
        let skipped = (0..20).filter(|_| super::take_skip(&skip)).count() as u64;
        assert_eq!(skipped, super::IN_FLIGHT_TRANSFERS);
    }

    use super::*;

    #[test]
    fn linkage_and_enumeration_work_without_hardware() {
        let (v, _) = lib_version();
        assert!(!v.is_empty());
        enumerate().expect("enumerate");
    }

    #[test]
    fn gains_snap_to_the_hardware_steps() {
        assert_eq!(
            HackrfGain::from_stages(14.0, 40.0, 32.0),
            HackrfGain { amp: true, lna_db: 40, vga_db: 32 }
        );
        assert_eq!(
            HackrfGain::from_stages(0.0, 39.0, 33.0),
            HackrfGain { amp: false, lna_db: 32, vga_db: 32 }
        );
        assert_eq!(
            HackrfGain::from_stages(14.0, 99.0, 99.0),
            HackrfGain { amp: true, lna_db: 40, vga_db: 62 }
        );
        assert_eq!(HackrfGain::from_stages(-5.0, -5.0, -5.0), HackrfGain { amp: false, lna_db: 0, vga_db: 0 });
    }

    #[test]
    fn total_gain_fills_amp_then_lna_then_vga() {
        assert_eq!(HackrfGain::from_total(10.0), HackrfGain { amp: false, lna_db: 8, vga_db: 2 });
        assert_eq!(HackrfGain::from_total(86.0), HackrfGain { amp: true, lna_db: 40, vga_db: 32 });
        assert_eq!(HackrfGain::from_total(200.0), HackrfGain { amp: true, lna_db: 40, vga_db: 62 });
    }

    #[test]
    fn ppm_moves_the_tuning_against_the_clock_error() {
        // A clock 0.51 ppm slow (carriers read high): ask for a little more.
        let want = 1_545_550_000.0;
        let ask = corrected(want, -0.51);
        assert!((ask - want - 788.2).abs() < 1.0, "{}", ask - want);
        assert_eq!(corrected(want, 0.0), want);
    }

    #[test]
    fn a_loss_warns_once_not_forever() {
        assert_eq!(new_losses([0; 2], [0; 2], 100, 0), None);
        let w = new_losses([0; 2], [3, 0], 200, 16384).expect("new shortfalls warn");
        assert!(w.contains("firmware_shortfalls=3 (longest 16384 bytes)") && w.contains("(new: +3, +0)"), "{w}");
        assert_eq!(new_losses([3, 0], [3, 0], 300, 16384), None);
        let w = new_losses([3, 0], [3, 131072], 400, 16384).expect("pipeline drops warn");
        assert!(w.contains("chan_dropped=131072") && w.contains("(new: +0, +131072)"), "{w}");
    }

    #[test]
    fn samples_scale_to_unit_range() {
        let mut out = Vec::new();
        convert(&[127, -128, 0, 64], &mut out);
        assert_eq!(out, vec![Complex::new(127.0 / 128.0, -1.0), Complex::new(0.0, 0.5)]);
    }
}
