//! Native bladeRF capture via libbladeRF (LGPL-2.1-or-later library, linked
//! dynamically; the FFI declarations below are transcribed from libbladeRF.h
//! and bladeRF2.h).
//!
//! Direct FFI, so a bladeRF (x40/x115, 2.0 micro xA4/xA5/xA9) works without
//! SoapySDR and SoapyBladeRF. What this gives a long-running station that the
//! SoapySDR route does not:
//! - **Exact loss counts.** The stream is read with libbladeRF's metadata
//!   format, where every block carries the FPGA's sample counter: a gap
//!   between one block's end and the next one's start is the number of
//!   samples lost, to the sample. Those, and blocks this side drops because
//!   the decoder fell behind, reach the radio stats through
//!   [`crate::IqSource::stream_health`] and a warning when they grow.
//! - **Retunes that don't leak the old frequency**: see [`crate::reader`].
//!
//! libbladeRF's synchronous interface blocks for samples (12-bit, as SC16
//! Q11), so a reader thread calls it and feeds [`crate::IqSource::read`].

use crate::reader::{Reader, ReaderStats};
use crate::{IqSource, SdrError, StreamHealth};
use num_complex::Complex;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_uint};
use std::sync::atomic::Ordering;

mod ffi {
    use std::os::raw::{c_char, c_int, c_uint};

    pub enum Device {}

    pub const SERIAL_LENGTH: usize = 33;
    pub const DESCRIPTION_LENGTH: usize = 33;

    #[repr(C)]
    pub struct DevInfo {
        pub backend: c_int,
        pub serial: [c_char; SERIAL_LENGTH],
        pub usb_bus: u8,
        pub usb_addr: u8,
        pub instance: c_uint,
        pub manufacturer: [c_char; DESCRIPTION_LENGTH],
        pub product: [c_char; DESCRIPTION_LENGTH],
    }

    #[repr(C)]
    pub struct Range {
        pub min: i64,
        pub max: i64,
        pub step: i64,
        pub scale: f32,
    }

    #[repr(C)]
    pub struct Version {
        pub major: u16,
        pub minor: u16,
        pub patch: u16,
        pub describe: *const c_char,
    }

    #[repr(C)]
    pub struct Metadata {
        pub timestamp: u64,
        pub flags: u32,
        pub status: u32,
        pub actual_count: c_uint,
        pub reserved: [u8; 32],
    }

    /// `BLADERF_CHANNEL_RX(0)`.
    pub const CHANNEL_RX0: c_int = 0;
    /// `bladerf_channel_layout`: one RX channel.
    pub const RX_X1: c_int = 0;
    /// `bladerf_format`: SC16 Q11 with a metadata header on every message.
    pub const FORMAT_SC16_Q11_META: c_int = 1;
    /// `bladerf_gain_mode`: the board's default (AGC where it has one), manual.
    pub const GAIN_DEFAULT: c_int = 0;
    pub const GAIN_MGC: c_int = 1;
    pub const META_FLAG_RX_NOW: u32 = 1 << 31;
    pub const META_STATUS_OVERRUN: u32 = 1 << 0;
    pub const ERR_RANGE: c_int = -2;
    pub const ERR_TIMEOUT: c_int = -6;
    pub const ERR_NODEV: c_int = -7;
    pub const ERR_UNSUPPORTED: c_int = -8;
    pub const ERR_NOT_INIT: c_int = -19;

    extern "C" {
        pub fn bladerf_version(version: *mut Version);
        pub fn bladerf_strerror(error: c_int) -> *const c_char;
        pub fn bladerf_get_device_list(devices: *mut *mut DevInfo) -> c_int;
        pub fn bladerf_free_device_list(devices: *mut DevInfo);
        pub fn bladerf_open(device: *mut *mut Device, device_identifier: *const c_char) -> c_int;
        pub fn bladerf_close(device: *mut Device);
        pub fn bladerf_get_board_name(device: *mut Device) -> *const c_char;
        pub fn bladerf_get_serial(device: *mut Device, serial: *mut c_char) -> c_int;
        pub fn bladerf_set_sample_rate(device: *mut Device, ch: c_int, rate: c_uint, actual: *mut c_uint) -> c_int;
        pub fn bladerf_get_sample_rate_range(device: *mut Device, ch: c_int, range: *mut *const Range) -> c_int;
        pub fn bladerf_set_bandwidth(device: *mut Device, ch: c_int, bandwidth: c_uint, actual: *mut c_uint) -> c_int;
        pub fn bladerf_set_frequency(device: *mut Device, ch: c_int, frequency: u64) -> c_int;
        pub fn bladerf_get_frequency_range(device: *mut Device, ch: c_int, range: *mut *const Range) -> c_int;
        pub fn bladerf_set_gain_mode(device: *mut Device, ch: c_int, mode: c_int) -> c_int;
        pub fn bladerf_set_gain(device: *mut Device, ch: c_int, gain: c_int) -> c_int;
        pub fn bladerf_get_gain_range(device: *mut Device, ch: c_int, range: *mut *const Range) -> c_int;
        pub fn bladerf_set_bias_tee(device: *mut Device, ch: c_int, enable: bool) -> c_int;
        pub fn bladerf_sync_config(
            device: *mut Device,
            layout: c_int,
            format: c_int,
            num_buffers: c_uint,
            buffer_size: c_uint,
            num_transfers: c_uint,
            stream_timeout: c_uint,
        ) -> c_int;
        pub fn bladerf_enable_module(device: *mut Device, ch: c_int, enable: bool) -> c_int;
        pub fn bladerf_sync_rx(
            device: *mut Device,
            samples: *mut i16,
            num_samples: c_uint,
            metadata: *mut Metadata,
            timeout_ms: c_uint,
        ) -> c_int;
    }
}

const CH: c_int = ffi::CHANNEL_RX0;
/// Buffers libbladeRF keeps between the USB transfers and `bladerf_sync_rx`.
const NUM_BUFFERS: c_uint = 16;
const NUM_TRANSFERS: c_uint = 8;
/// How long one `bladerf_sync_rx` waits, so the reader thread sees a stop.
const RX_TIMEOUT_MS: c_uint = 500;

fn strerror(ret: c_int) -> String {
    unsafe { CStr::from_ptr(ffi::bladerf_strerror(ret)).to_string_lossy().into_owned() }
}

fn check(what: &str, ret: c_int) -> Result<(), SdrError> {
    if ret == 0 { Ok(()) } else { Err(SdrError::Device(format!("bladerf {what}: {} ({ret})", strerror(ret)))) }
}

/// libbladeRF's version (linkage smoke test; works without hardware).
pub fn lib_version() -> String {
    let mut v = ffi::Version { major: 0, minor: 0, patch: 0, describe: std::ptr::null() };
    unsafe { ffi::bladerf_version(&mut v) };
    if v.describe.is_null() {
        format!("{}.{}.{}", v.major, v.minor, v.patch)
    } else {
        unsafe { CStr::from_ptr(v.describe).to_string_lossy().into_owned() }
    }
}

/// Serial numbers of the attached bladeRFs.
pub fn enumerate() -> Result<Vec<String>, SdrError> {
    let mut list: *mut ffi::DevInfo = std::ptr::null_mut();
    let n = unsafe { ffi::bladerf_get_device_list(&mut list) };
    if n == ffi::ERR_NODEV || n == 0 {
        return Ok(Vec::new());
    }
    if n < 0 {
        return Err(SdrError::Device(format!("bladerf_get_device_list: {} ({n})", strerror(n))));
    }
    let serials = (0..n as usize)
        .map(|k| unsafe { CStr::from_ptr((*list.add(k)).serial.as_ptr()).to_string_lossy().into_owned() })
        .collect();
    unsafe { ffi::bladerf_free_device_list(list) };
    Ok(serials)
}

/// A `bladerf_range` in its units (Hz or dB).
fn range(
    dev: *mut ffi::Device,
    get: unsafe extern "C" fn(*mut ffi::Device, c_int, *mut *const ffi::Range) -> c_int,
) -> Option<(f64, f64)> {
    let mut r: *const ffi::Range = std::ptr::null();
    if unsafe { get(dev, CH, &mut r) } != 0 || r.is_null() {
        return None;
    }
    let r = unsafe { &*r };
    let scale = if r.scale == 0.0 { 1.0 } else { r.scale as f64 };
    Some((r.min as f64 * scale, r.max as f64 * scale))
}

/// The sample rates `(min, max)` a connected bladeRF offers (briefly opens it).
pub fn device_rates(serial: Option<&str>) -> Result<(f64, f64), SdrError> {
    let dev = open_device(serial)?;
    let r = range(dev, ffi::bladerf_get_sample_rate_range);
    unsafe { ffi::bladerf_close(dev) };
    r.ok_or_else(|| SdrError::Device("bladerf: could not read the sample rate range".into()))
}

fn open_device(serial: Option<&str>) -> Result<*mut ffi::Device, SdrError> {
    let id = serial
        .map(|s| CString::new(format!("*:serial={s}")))
        .transpose()
        .map_err(|_| SdrError::Config("bladerf serial has a NUL".into()))?;
    let mut dev: *mut ffi::Device = std::ptr::null_mut();
    let ret = unsafe { ffi::bladerf_open(&mut dev, id.as_ref().map_or(std::ptr::null(), |c| c.as_ptr())) };
    if ret != 0 {
        return Err(SdrError::Device(format!(
            "bladerf_open: {} (no bladeRF connected{}, or it is in use?)",
            strerror(ret),
            if serial.is_some() { " with that serial" } else { "" }
        )));
    }
    Ok(dev)
}

/// How to open a bladeRF.
#[derive(Clone, Debug)]
pub struct BladerfConfig {
    /// Serial number, or the start of it (libbladeRF matches a prefix).
    pub serial: Option<String>,
    pub sample_rate: f64,
    /// The frequency to receive, before `ppm` correction.
    pub center_freq_hz: u64,
    /// Overall gain in dB, clamped to the board's range; `None` uses the
    /// board's automatic gain control.
    pub gain_db: Option<f64>,
    /// Analog filter width; `None` asks for the sample rate.
    pub bandwidth_hz: Option<f64>,
    /// Antenna port power (bladeRF 2.0 micro only).
    pub bias: bool,
    /// The radio's clock error in ppm: positive when its clock runs fast, so
    /// that carriers read low. Corrects the tuning.
    pub ppm: f64,
}

/// Samples per libbladeRF buffer (one USB transfer): about 10 ms, a multiple
/// of 1024 as the library requires.
fn buffer_samples(rate: f64) -> u32 {
    let want = (rate / 100.0).ceil() as u32;
    (want.div_ceil(1024) * 1024).clamp(4096, 131_072)
}

/// SC16 Q11 interleaved IQ to `Complex<f32>` in [-1, 1).
fn convert(raw: &[i16], out: &mut Vec<Complex<f32>>) {
    const SCALE: f32 = 1.0 / 2048.0;
    out.extend(raw.as_chunks::<2>().0.iter().map(|&[i, q]| Complex::new(i as f32 * SCALE, q as f32 * SCALE)));
}

/// Samples lost between a block that ended at `expected` (FPGA sample
/// counter) and one that starts at `timestamp`.
fn gap(expected: Option<u64>, timestamp: u64) -> u64 {
    expected.map_or(0, |e| timestamp.saturating_sub(e))
}

struct DevPtr(*mut ffi::Device);
// libbladeRF locks the device around every call, so the reader thread's
// bladerf_sync_rx and the owner's control calls may overlap.
unsafe impl Send for DevPtr {}

/// A single-channel RX capture from a bladeRF.
pub struct BladerfIqSource {
    dev: *mut ffi::Device,
    reader: Reader,
    sample_rate: f64,
    center_freq_hz: u64,
    ppm: f64,
    in_flight: u64,
    /// What was opened and how it was set up, for the log.
    pub summary: String,
}

// The device handle is used by the owning thread (`retune`, teardown in Drop)
// and by the reader thread, which libbladeRF serialises.
unsafe impl Send for BladerfIqSource {}

impl BladerfIqSource {
    /// Open (optionally by serial), configure, tune and start streaming.
    pub fn open(cfg: &BladerfConfig) -> Result<Self, SdrError> {
        if !cfg.sample_rate.is_finite() || cfg.sample_rate < 1.0 || cfg.sample_rate > u32::MAX as f64 {
            return Err(SdrError::Config(format!("bladerf sample rate {} is not a rate", cfg.sample_rate)));
        }
        crate::check_ppm("bladerf", cfg.ppm)?;
        let dev = open_device(cfg.serial.as_deref())?;
        let guard = scopeguard(dev);

        let rate = cfg.sample_rate.round() as c_uint;
        let mut actual: c_uint = 0;
        let ret = unsafe { ffi::bladerf_set_sample_rate(dev, CH, rate, &mut actual) };
        if ret != 0 || actual != rate {
            let offers = range(dev, ffi::bladerf_get_sample_rate_range)
                .map(|(lo, hi)| format!("; this board does {lo:.0} .. {hi:.0} S/s"))
                .unwrap_or_default();
            if ret == ffi::ERR_NOT_INIT {
                return Err(SdrError::Device(
                    "bladerf: the FPGA is not loaded (put the FPGA image where libbladeRF looks for it, or flash it for autoloading: see nuand.com/fpga)".into(),
                ));
            }
            let why = if ret != 0 { strerror(ret) } else { format!("it would run at {actual} S/s") };
            return Err(SdrError::Config(format!("bladerf refused {rate} S/s: {why}{offers}")));
        }
        let want_bw = cfg.bandwidth_hz.unwrap_or(cfg.sample_rate).clamp(1.0, u32::MAX as f64) as c_uint;
        let mut bandwidth: c_uint = 0;
        check("set_bandwidth", unsafe { ffi::bladerf_set_bandwidth(dev, CH, want_bw, &mut bandwidth) })?;

        let gain = set_gain(dev, cfg.gain_db)?;
        if cfg.bias {
            let ret = unsafe { ffi::bladerf_set_bias_tee(dev, CH, true) };
            if ret == ffi::ERR_UNSUPPORTED {
                return Err(SdrError::Config("this bladeRF has no bias tee (the 2.0 micro has one)".into()));
            }
            check("set_bias_tee", ret)?;
        }
        tune(dev, cfg.center_freq_hz, cfg.ppm)?;

        let buffer = buffer_samples(cfg.sample_rate);
        check("sync_config", unsafe {
            ffi::bladerf_sync_config(dev, ffi::RX_X1, ffi::FORMAT_SC16_Q11_META, NUM_BUFFERS, buffer, NUM_TRANSFERS, 3500)
        })?;
        check("enable_module", unsafe { ffi::bladerf_enable_module(dev, CH, true) })?;

        let board = unsafe { CStr::from_ptr(ffi::bladerf_get_board_name(dev)).to_string_lossy().into_owned() };
        let mut serial = [0 as c_char; ffi::SERIAL_LENGTH];
        let serial = if unsafe { ffi::bladerf_get_serial(dev, serial.as_mut_ptr()) } == 0 {
            unsafe { CStr::from_ptr(serial.as_ptr()).to_string_lossy().into_owned() }
        } else {
            String::new()
        };

        let ptr = DevPtr(dev);
        let mut raw = vec![0i16; buffer as usize * 2];
        let mut expected: Option<u64> = None;
        let reader = Reader::spawn("bladerf-rx", buffer as usize, move |out, stats: &ReaderStats| {
            let ptr = &ptr;
            let mut meta = ffi::Metadata {
                timestamp: 0,
                flags: ffi::META_FLAG_RX_NOW,
                status: 0,
                actual_count: 0,
                reserved: [0; 32],
            };
            let ret = unsafe { ffi::bladerf_sync_rx(ptr.0, raw.as_mut_ptr(), buffer, &mut meta, RX_TIMEOUT_MS) };
            if ret == ffi::ERR_TIMEOUT {
                return Ok(());
            }
            if ret != 0 {
                return Err(format!("bladerf_sync_rx: {} ({ret})", strerror(ret)));
            }
            let n = (meta.actual_count as usize).min(buffer as usize);
            // The FPGA counts every sample: what is missing between blocks
            // is what was lost, exactly.
            let lost = gap(expected, meta.timestamp);
            if lost > 0 {
                stats.dev_dropped.fetch_add(lost, Ordering::Relaxed);
            } else if meta.status & ffi::META_STATUS_OVERRUN != 0 {
                // Flagged, with no gap to measure it by.
                stats.overruns.fetch_add(1, Ordering::Relaxed);
            }
            expected = Some(meta.timestamp + n as u64);
            convert(&raw[..n * 2], out);
            Ok(())
        })?;
        std::mem::forget(guard);

        let summary = format!(
            "{board}{}, libbladeRF {}: {gain}, filter {:.2} MHz{}{}",
            if serial.is_empty() { String::new() } else { format!(" {serial}") },
            lib_version(),
            bandwidth as f64 / 1e6,
            if cfg.ppm != 0.0 { format!(", tuning corrected {:+.3} ppm", cfg.ppm) } else { String::new() },
            if cfg.bias { ", bias tee on" } else { "" }
        );
        Ok(Self {
            dev,
            reader,
            sample_rate: cfg.sample_rate,
            center_freq_hz: cfg.center_freq_hz,
            ppm: cfg.ppm,
            in_flight: (NUM_BUFFERS as u64 + 1) * buffer as u64,
            summary,
        })
    }
}

/// Manual gain clamped to the board's range, or its automatic gain control.
/// Returns what was set, for the log.
fn set_gain(dev: *mut ffi::Device, gain_db: Option<f64>) -> Result<String, SdrError> {
    let (lo, hi) = range(dev, ffi::bladerf_get_gain_range).unwrap_or((0.0, 60.0));
    let manual = |db: f64| -> Result<String, SdrError> {
        let db = db.clamp(lo, hi).round() as c_int;
        check("set_gain_mode", unsafe { ffi::bladerf_set_gain_mode(dev, CH, ffi::GAIN_MGC) })?;
        check("set_gain", unsafe { ffi::bladerf_set_gain(dev, CH, db) })?;
        Ok(format!("gain {db} dB"))
    };
    match gain_db {
        Some(db) => manual(db),
        None => {
            if unsafe { ffi::bladerf_set_gain_mode(dev, CH, ffi::GAIN_DEFAULT) } == 0 {
                Ok("automatic gain".into())
            } else {
                // An x40/x115 whose FPGA has no AGC: a middling manual gain.
                manual(lo + (hi - lo) * 0.6).map(|g| format!("{g} (no automatic gain on this board)"))
            }
        }
    }
}

fn tune(dev: *mut ffi::Device, center_hz: u64, ppm: f64) -> Result<(), SdrError> {
    let tuned = crate::clock_corrected(center_hz as f64, ppm).round() as u64;
    let ret = unsafe { ffi::bladerf_set_frequency(dev, CH, tuned) };
    if ret == ffi::ERR_RANGE {
        let offers = range(dev, ffi::bladerf_get_frequency_range)
            .map(|(lo, hi)| format!("; this board tunes {:.1} .. {:.1} MHz", lo / 1e6, hi / 1e6))
            .unwrap_or_default();
        return Err(SdrError::Config(format!("bladerf can't tune {center_hz} Hz{offers}")));
    }
    check("set_frequency", ret)
}

fn scopeguard(dev: *mut ffi::Device) -> impl Drop {
    struct G(*mut ffi::Device);
    impl Drop for G {
        fn drop(&mut self) {
            unsafe { ffi::bladerf_close(self.0) };
        }
    }
    G(dev)
}

impl Drop for BladerfIqSource {
    fn drop(&mut self) {
        // The reader thread must be out of bladerf_sync_rx before the stream
        // and the device go away.
        self.reader.stop();
        unsafe {
            ffi::bladerf_enable_module(self.dev, CH, false);
            ffi::bladerf_close(self.dev);
        }
    }
}

impl IqSource for BladerfIqSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn center_freq_hz(&self) -> u64 {
        self.center_freq_hz
    }

    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        let (dev, ppm) = (self.dev, self.ppm);
        self.reader.retune(self.in_flight, || tune(dev, center_hz, ppm))?;
        self.center_freq_hz = center_hz;
        Ok(())
    }

    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        self.reader.read("bladerf", buf)
    }

    fn stream_health(&self) -> Option<StreamHealth> {
        Some(self.reader.health("bladerf"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linkage_and_enumeration_work_without_hardware() {
        assert!(!lib_version().is_empty());
        enumerate().expect("enumerate");
    }

    #[test]
    fn the_ffi_structs_match_the_header() {
        // libbladeRF.h: uint64, 2 x uint32, unsigned int, 32 reserved bytes.
        assert_eq!(std::mem::size_of::<ffi::Metadata>(), 56);
        // backend, serial[33], bus, addr, instance, manufacturer[33], product[33].
        assert_eq!(std::mem::size_of::<ffi::DevInfo>(), 112);
        assert_eq!(std::mem::offset_of!(ffi::DevInfo, serial), 4);
    }

    #[test]
    fn buffers_are_about_ten_ms_in_whole_kilosamples() {
        assert_eq!(buffer_samples(2_400_000.0), 24_576);
        assert_eq!(buffer_samples(100_000.0), 4096);
        assert_eq!(buffer_samples(61_440_000.0), 131_072);
        assert!((1..=40).all(|m| buffer_samples(m as f64 * 1e6).is_multiple_of(1024)));
    }

    #[test]
    fn a_gap_in_the_sample_counter_is_the_loss() {
        assert_eq!(gap(None, 5_000), 0, "the first block has nothing before it");
        assert_eq!(gap(Some(5_000), 5_000), 0);
        assert_eq!(gap(Some(5_000), 9_096), 4_096);
        assert_eq!(gap(Some(5_000), 4_000), 0, "a counter that went back is not a loss");
    }

    #[test]
    fn samples_scale_to_unit_range() {
        let mut out = Vec::new();
        convert(&[2047, -2048, 0, 1024], &mut out);
        assert_eq!(out, vec![Complex::new(2047.0 / 2048.0, -1.0), Complex::new(0.0, 0.5)]);
    }
}
