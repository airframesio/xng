//! Native ADALM-Pluto (PlutoSDR) capture via libiio (LGPL-2.1-or-later
//! library, linked dynamically; the FFI declarations below are transcribed
//! from iio.h of libiio 0.x).
//!
//! Direct FFI, so a Pluto works without SoapySDR and SoapyPlutoSDR, over USB
//! or the network (`uri=usb:1.2.5`, `uri=ip:192.168.2.1`). What this gives a
//! long-running station that the SoapySDR route does not:
//! - **Overflow counts.** Once a second the reader thread reads the receive
//!   core's status register, where the FPGA latches "samples were lost", and
//!   counts each one it finds (the way libiio's own `iio_adi_xflow_check`
//!   does). Those, and blocks this side drops because the decoder fell
//!   behind, reach the radio stats through
//!   [`crate::IqSource::stream_health`] and a warning when they grow.
//! - **Low sample rates without extra setup.** Below 2.083 MS/s the AD9361
//!   needs help; the backend switches in the FPGA's divide-by-8 stage, so
//!   rates down to 260.417 kS/s work as they are.
//!
//! libiio blocks for each buffer (12-bit samples in 16-bit words), so a
//! reader thread refills it and feeds [`crate::IqSource::read`].

use crate::reader::{Reader, ReaderStats};
use crate::{IqSource, SdrError, StreamHealth};
use num_complex::Complex;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_longlong};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

mod ffi {
    use std::os::raw::{c_char, c_int, c_longlong, c_uint, c_void};

    pub enum Context {}
    pub enum Device {}
    pub enum Channel {}
    pub enum Buffer {}
    pub enum ScanContext {}
    pub enum ContextInfo {}

    extern "C" {
        pub fn iio_library_get_version(major: *mut c_uint, minor: *mut c_uint, git_tag: *mut c_char);
        pub fn iio_strerror(err: c_int, dst: *mut c_char, len: usize);
        pub fn iio_create_scan_context(backend: *const c_char, flags: c_uint) -> *mut ScanContext;
        pub fn iio_scan_context_destroy(ctx: *mut ScanContext);
        pub fn iio_scan_context_get_info_list(ctx: *mut ScanContext, info: *mut *mut *mut ContextInfo) -> isize;
        pub fn iio_context_info_list_free(info: *mut *mut ContextInfo);
        pub fn iio_context_info_get_description(info: *const ContextInfo) -> *const c_char;
        pub fn iio_context_info_get_uri(info: *const ContextInfo) -> *const c_char;
        pub fn iio_create_context_from_uri(uri: *const c_char) -> *mut Context;
        pub fn iio_context_destroy(ctx: *mut Context);
        pub fn iio_context_find_device(ctx: *const Context, name: *const c_char) -> *mut Device;
        pub fn iio_device_find_channel(dev: *const Device, name: *const c_char, output: bool) -> *mut Channel;
        pub fn iio_channel_attr_write(chn: *const Channel, attr: *const c_char, src: *const c_char) -> isize;
        pub fn iio_channel_attr_write_longlong(chn: *const Channel, attr: *const c_char, val: c_longlong) -> c_int;
        pub fn iio_channel_attr_read_longlong(chn: *const Channel, attr: *const c_char, val: *mut c_longlong) -> c_int;
        pub fn iio_channel_enable(chn: *mut Channel);
        pub fn iio_device_create_buffer(dev: *const Device, samples_count: usize, cyclic: bool) -> *mut Buffer;
        pub fn iio_buffer_destroy(buf: *mut Buffer);
        pub fn iio_buffer_refill(buf: *mut Buffer) -> isize;
        pub fn iio_buffer_cancel(buf: *mut Buffer);
        pub fn iio_buffer_start(buf: *const Buffer) -> *mut c_void;
        pub fn iio_buffer_end(buf: *const Buffer) -> *mut c_void;
        pub fn iio_buffer_step(buf: *const Buffer) -> isize;
        pub fn iio_device_reg_read(dev: *mut Device, address: u32, value: *mut u32) -> c_int;
        pub fn iio_device_reg_write(dev: *mut Device, address: u32, value: u32) -> c_int;
    }
}

/// The AD9361's lowest rate without a FIR filter loaded: 25 MHz / 12.
pub const DIRECT_MIN_RATE: f64 = 25e6 / 12.0;
/// The lowest rate with the FPGA's divide-by-8 stage: 25 MHz / 96.
pub const MIN_RATE: f64 = 25e6 / 96.0;
pub const MAX_RATE: f64 = 61_440_000.0;
/// The Pluto's address on its own USB network interface.
const DEFAULT_IP_URI: &str = "ip:192.168.2.1";
/// The receive core's status register (through the debug interface) and its
/// "samples were lost" bit; writing the bits back clears them.
const STATUS_REG: u32 = 0x8000_0088;
const STATUS_OVERFLOW: u32 = 1 << 2;
/// Buffers the kernel driver queues behind the one being read (libiio's
/// default), plus that one: what a retune can leave holding the old frequency.
const KERNEL_BUFFERS: u64 = 4;
/// `EINVAL`, the same number on Linux, macOS and Windows.
const EINVAL: c_int = 22;

fn c(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}

fn iio_error(code: isize) -> String {
    let mut buf = [0 as c_char; 160];
    unsafe {
        ffi::iio_strerror(code.unsigned_abs() as c_int, buf.as_mut_ptr(), buf.len());
        CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
    }
}

/// libiio's version (linkage smoke test; works without hardware).
pub fn lib_version() -> String {
    let (mut major, mut minor) = (0, 0);
    let mut tag = [0 as c_char; 8];
    unsafe { ffi::iio_library_get_version(&mut major, &mut minor, tag.as_mut_ptr()) };
    tag[7] = 0;
    let tag = unsafe { CStr::from_ptr(tag.as_ptr()) }.to_string_lossy();
    format!("{major}.{minor} ({tag})")
}

/// Whether a scan description names a Pluto.
fn is_pluto(description: &str) -> bool {
    let d = description.to_ascii_lowercase();
    d.contains("pluto")
}

/// `(uri, description)` of the Plutos on USB. One on the network is opened
/// by its address (`uri=ip:...`): libiio's network scan needs a running
/// service-discovery daemon and fails the whole scan without one.
pub fn enumerate() -> Result<Vec<(String, String)>, SdrError> {
    let scan = unsafe { ffi::iio_create_scan_context(c("usb").as_ptr(), 0) };
    if scan.is_null() {
        return Err(SdrError::Device("iio_create_scan_context failed".into()));
    }
    let mut list: *mut *mut ffi::ContextInfo = std::ptr::null_mut();
    let n = unsafe { ffi::iio_scan_context_get_info_list(scan, &mut list) };
    let mut found = Vec::new();
    if n > 0 {
        for k in 0..n as usize {
            let (uri, desc) = unsafe {
                let info = *list.add(k);
                (
                    CStr::from_ptr(ffi::iio_context_info_get_uri(info)).to_string_lossy().into_owned(),
                    CStr::from_ptr(ffi::iio_context_info_get_description(info)).to_string_lossy().into_owned(),
                )
            };
            if is_pluto(&desc) {
                found.push((uri, desc));
            }
        }
    }
    unsafe {
        if n >= 0 && !list.is_null() {
            ffi::iio_context_info_list_free(list);
        }
        ffi::iio_scan_context_destroy(scan);
    }
    if n < 0 {
        return Err(SdrError::Device(format!("iio scan: {}", iio_error(n))));
    }
    Ok(found)
}

/// How to open a Pluto.
#[derive(Clone, Debug)]
pub struct PlutoConfig {
    /// A libiio URI (`usb:1.2.5`, `ip:192.168.2.1`, `ip:pluto.local`).
    /// `None` takes the first Pluto a scan finds (matching `serial` when
    /// given), else the Pluto's own USB network address.
    pub uri: Option<String>,
    /// Part of the serial number, to choose among Plutos a scan finds.
    pub serial: Option<String>,
    pub sample_rate: f64,
    /// The frequency to receive, before `ppm` correction.
    pub center_freq_hz: u64,
    /// Manual gain in dB (the AD9361 takes about -3 .. 71 dB, less at high
    /// frequencies); `None` uses its slow-attack automatic gain control.
    pub gain_db: Option<f64>,
    /// Analog filter width; `None` asks for the sample rate.
    pub bandwidth_hz: Option<f64>,
    /// The radio's clock error in ppm: positive when its clock runs fast, so
    /// that carriers read low. Corrects the tuning.
    pub ppm: f64,
}

/// The rate to ask the AD9361 for and whether the FPGA then divides it by 8.
pub fn rate_plan(sample_rate: f64) -> Result<(i64, bool), SdrError> {
    if !sample_rate.is_finite() || !(MIN_RATE..=MAX_RATE).contains(&sample_rate) {
        return Err(SdrError::Config(format!(
            "pluto does {:.0} S/s .. {:.2} MS/s; {sample_rate} S/s is outside",
            MIN_RATE.ceil(),
            MAX_RATE / 1e6
        )));
    }
    let rate = sample_rate.round() as i64;
    // 25e6/12 reads back as 2083333 but only 2083334 can be written.
    Ok(if sample_rate < DIRECT_MIN_RATE.ceil() { (rate * 8, true) } else { (rate, false) })
}

/// Samples per libiio buffer: a power of two near 1/60 s (1/40 s above
/// 10 MS/s, where small buffers lose samples over the network).
fn buffer_samples(rate: f64) -> usize {
    let per = if rate > 10e6 { 40.0 } else { 60.0 };
    ((rate / per) as usize).next_power_of_two().clamp(4096, 1 << 19)
}

/// One libiio buffer of interleaved 16-bit I and Q (12 bits, sign extended,
/// little endian), `step` bytes a sample, to `Complex<f32>` in [-1, 1).
fn convert(bytes: &[u8], step: usize, out: &mut Vec<Complex<f32>>) {
    const SCALE: f32 = 1.0 / 2048.0;
    out.extend(bytes.chunks_exact(step).map(|s| {
        Complex::new(
            i16::from_le_bytes([s[0], s[1]]) as f32 * SCALE,
            i16::from_le_bytes([s[2], s[3]]) as f32 * SCALE,
        )
    }));
}

struct Handles {
    ctx: *mut ffi::Context,
    /// The RX local oscillator channel of `ad9361-phy`.
    lo: *mut ffi::Channel,
    buf: *mut ffi::Buffer,
}
// libiio serialises a context's requests, and SoapyPlutoSDR tunes from one
// thread while another refills the buffer in the same way.
unsafe impl Send for Handles {}

/// The receive core (`cf-ad9361-lpc`, for its status register) and its
/// sample buffer, for the reader thread.
struct RxPtrs {
    rx: *mut ffi::Device,
    buf: *mut ffi::Buffer,
}
unsafe impl Send for RxPtrs {}

/// A single-channel RX capture from a Pluto.
pub struct PlutoIqSource {
    h: Handles,
    reader: Reader,
    sample_rate: f64,
    center_freq_hz: u64,
    ppm: f64,
    in_flight: u64,
    /// Whether the receive core's overflow flag could be read: without it
    /// the device's own losses are unknown.
    overflow_seen: bool,
    /// What was opened and how it was set up, for the log.
    pub summary: String,
}

fn open_context(cfg: &PlutoConfig) -> Result<(*mut ffi::Context, String), SdrError> {
    let uri = match &cfg.uri {
        Some(u) => u.clone(),
        None => {
            let found = enumerate().unwrap_or_default();
            let want = cfg.serial.as_deref().map(str::to_ascii_lowercase);
            let pick = found.iter().find(|(_, d)| want.as_ref().is_none_or(|w| d.to_ascii_lowercase().contains(w)));
            match (pick, &want) {
                (Some((uri, _)), _) => uri.clone(),
                (None, Some(w)) => {
                    return Err(SdrError::Device(format!(
                        "no Pluto with serial {w} found ({} seen); or give uri=usb:... / uri=ip:...",
                        found.len()
                    )));
                }
                (None, None) => DEFAULT_IP_URI.to_owned(),
            }
        }
    };
    let ctx = unsafe { ffi::iio_create_context_from_uri(c(&uri).as_ptr()) };
    if ctx.is_null() {
        let why = std::io::Error::last_os_error();
        return Err(SdrError::Device(format!(
            "could not open a Pluto at {uri}: {why} (is it connected, and not in use? give uri=usb:... or uri=ip:ADDRESS to choose one)"
        )));
    }
    Ok((ctx, uri))
}

/// Write a whole-number attribute; the error is libiio's negative errno.
fn try_write_ll(ch: *mut ffi::Channel, attr: &str, val: i64) -> Result<(), c_int> {
    let ret = unsafe { ffi::iio_channel_attr_write_longlong(ch, c(attr).as_ptr(), val as c_longlong) };
    if ret < 0 { Err(ret) } else { Ok(()) }
}

fn write_ll(ch: *mut ffi::Channel, attr: &str, val: i64, what: &str) -> Result<(), SdrError> {
    try_write_ll(ch, attr, val)
        .map_err(|ret| SdrError::Device(format!("pluto {what} = {val}: {}", iio_error(ret as isize))))
}

fn write_str(ch: *mut ffi::Channel, attr: &str, val: &str, what: &str) -> Result<(), SdrError> {
    let ret = unsafe { ffi::iio_channel_attr_write(ch, c(attr).as_ptr(), c(val).as_ptr()) };
    if ret < 0 {
        return Err(SdrError::Device(format!("pluto {what} = {val}: {}", iio_error(ret))));
    }
    Ok(())
}

fn tune(lo: *mut ffi::Channel, center_hz: u64, ppm: f64) -> Result<(), SdrError> {
    let tuned = crate::clock_corrected(center_hz as f64, ppm).round() as i64;
    try_write_ll(lo, "frequency", tuned).map_err(|ret| {
        // The driver's "invalid argument" is a frequency out of its range.
        if ret == -EINVAL {
            SdrError::Config(format!(
                "pluto can't tune {center_hz} Hz (a stock Pluto tunes 325 .. 3800 MHz; 70 .. 6000 MHz once its firmware is set to AD9364)"
            ))
        } else {
            SdrError::Device(format!("pluto frequency = {tuned}: {}", iio_error(ret as isize)))
        }
    })
}

impl PlutoIqSource {
    /// Open (by URI, by serial, or the first found), configure, tune and
    /// start streaming.
    pub fn open(cfg: &PlutoConfig) -> Result<Self, SdrError> {
        let (phy_rate, decimate) = rate_plan(cfg.sample_rate)?;
        crate::check_ppm("pluto", cfg.ppm)?;
        let (ctx, uri) = open_context(cfg)?;
        let guard = scopeguard(ctx);

        let find = |name: &str| unsafe { ffi::iio_context_find_device(ctx, c(name).as_ptr()) };
        let (phy, rx) = (find("ad9361-phy"), find("cf-ad9361-lpc"));
        if phy.is_null() || rx.is_null() {
            return Err(SdrError::Device(format!("{uri} has no AD9361 receiver: not a Pluto?")));
        }
        let chan = |dev: *mut ffi::Device, name: &str, output: bool| {
            let ch = unsafe { ffi::iio_device_find_channel(dev, c(name).as_ptr(), output) };
            if ch.is_null() { Err(SdrError::Device(format!("pluto: no {name} channel"))) } else { Ok(ch) }
        };
        let front = chan(phy, "voltage0", false)?;
        let lo = chan(phy, "altvoltage0", true)?;
        let (rx_i, rx_q) = (chan(rx, "voltage0", false)?, chan(rx, "voltage1", false)?);

        // The balanced port every Pluto has its RX connector on.
        let _ = write_str(front, "rf_port_select", "A_BALANCED", "antenna port");
        write_ll(front, "sampling_frequency", phy_rate, "sample rate")?;
        // The FPGA's divide-by-8 stage, on or back off after an earlier use.
        let core_rate = if decimate { phy_rate / 8 } else { phy_rate };
        if let Err(e) = write_ll(rx_i, "sampling_frequency", core_rate, "sample rate") {
            if decimate {
                return Err(SdrError::Config(format!(
                    "{e} (rates below {:.0} S/s need the FPGA's divide-by-8 stage: update the Pluto's firmware)",
                    DIRECT_MIN_RATE.ceil()
                )));
            }
        }
        let mut got: c_longlong = 0;
        if unsafe { ffi::iio_channel_attr_read_longlong(rx_i, c("sampling_frequency").as_ptr(), &mut got) } == 0
            && (got as f64 - cfg.sample_rate).abs() > 1.0
        {
            return Err(SdrError::Config(format!(
                "pluto would run at {got} S/s, not the {} S/s asked for",
                cfg.sample_rate
            )));
        }
        let want_bw = cfg.bandwidth_hz.unwrap_or(cfg.sample_rate).clamp(200_000.0, 56_000_000.0).round() as i64;
        write_ll(front, "rf_bandwidth", want_bw, "bandwidth")?;
        let gain = match cfg.gain_db {
            Some(db) => {
                write_str(front, "gain_control_mode", "manual", "gain mode")?;
                // Whole dB, as SoapyPlutoSDR writes it.
                let db = db.round() as i64;
                write_ll(front, "hardwaregain", db, "gain")?;
                format!("gain {db} dB")
            }
            None => {
                write_str(front, "gain_control_mode", "slow_attack", "gain mode")?;
                "automatic gain (slow attack)".to_owned()
            }
        };
        tune(lo, cfg.center_freq_hz, cfg.ppm)?;

        unsafe {
            ffi::iio_channel_enable(rx_i);
            ffi::iio_channel_enable(rx_q);
        }
        let samples = buffer_samples(cfg.sample_rate);
        let buf = unsafe { ffi::iio_device_create_buffer(rx, samples, false) };
        if buf.is_null() {
            let why = std::io::Error::last_os_error();
            return Err(SdrError::Device(format!("pluto: could not start the sample stream: {why}")));
        }
        let step = unsafe { ffi::iio_buffer_step(buf) };
        if step < 4 {
            unsafe { ffi::iio_buffer_destroy(buf) };
            return Err(SdrError::Device(format!("pluto: unexpected sample layout ({step} bytes a sample)")));
        }
        let step = step as usize;

        let p = RxPtrs { rx, buf };
        // Clear what an earlier stream left latched, and find out now
        // whether the flag can be read: the radio stats must know from the
        // first block whether this source counts its own losses.
        let mut probe = 0u32;
        let mut readable = unsafe {
            ffi::iio_device_reg_write(p.rx, STATUS_REG, 0x6) == 0
                && ffi::iio_device_reg_read(p.rx, STATUS_REG, &mut probe) == 0
        };
        let overflow_seen = readable;
        let mut last_poll = Instant::now();
        let spawned = Reader::spawn("pluto-rx", samples, move |out, stats: &ReaderStats| {
            let p = &p;
            let n = unsafe { ffi::iio_buffer_refill(p.buf) };
            if n < 0 {
                return Err(format!("iio_buffer_refill: {}", iio_error(n)));
            }
            let bytes = unsafe {
                let (start, end) = (ffi::iio_buffer_start(p.buf) as *const u8, ffi::iio_buffer_end(p.buf) as *const u8);
                std::slice::from_raw_parts(start, (end as usize).saturating_sub(start as usize).min(n as usize))
            };
            convert(bytes, step, out);
            if readable && last_poll.elapsed() >= Duration::from_secs(1) {
                last_poll = Instant::now();
                let mut status = 0u32;
                if unsafe { ffi::iio_device_reg_read(p.rx, STATUS_REG, &mut status) } != 0 {
                    readable = false;
                } else {
                    if status & STATUS_OVERFLOW != 0 {
                        stats.overruns.fetch_add(1, Ordering::Relaxed);
                    }
                    if status != 0 {
                        unsafe { ffi::iio_device_reg_write(p.rx, STATUS_REG, status) };
                    }
                }
            }
            Ok(())
        });
        let reader = match spawned {
            Ok(r) => r,
            Err(e) => {
                unsafe { ffi::iio_buffer_destroy(buf) };
                return Err(e);
            }
        };
        std::mem::forget(guard);

        let summary = format!(
            "{uri}, libiio {}: {gain}, filter {:.2} MHz{}{}",
            lib_version(),
            want_bw as f64 / 1e6,
            if decimate { ", FPGA divide-by-8" } else { "" },
            if cfg.ppm != 0.0 { format!(", tuning corrected {:+.3} ppm", cfg.ppm) } else { String::new() },
        );
        Ok(Self {
            h: Handles { ctx, lo, buf },
            reader,
            sample_rate: cfg.sample_rate,
            center_freq_hz: cfg.center_freq_hz,
            ppm: cfg.ppm,
            in_flight: (KERNEL_BUFFERS + 1) * samples as u64,
            overflow_seen,
            summary,
        })
    }
}

fn scopeguard(ctx: *mut ffi::Context) -> impl Drop {
    struct G(*mut ffi::Context);
    impl Drop for G {
        fn drop(&mut self) {
            unsafe { ffi::iio_context_destroy(self.0) };
        }
    }
    G(ctx)
}

impl Drop for PlutoIqSource {
    fn drop(&mut self) {
        // Wake the reader thread out of iio_buffer_refill (cancel is the one
        // call libiio allows from another thread for that), and have it gone
        // before the buffer and the context are.
        self.reader.request_stop();
        unsafe { ffi::iio_buffer_cancel(self.h.buf) };
        self.reader.stop();
        unsafe {
            ffi::iio_buffer_destroy(self.h.buf);
            ffi::iio_context_destroy(self.h.ctx);
        }
    }
}

impl IqSource for PlutoIqSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn center_freq_hz(&self) -> u64 {
        self.center_freq_hz
    }

    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        let (lo, ppm) = (self.h.lo, self.ppm);
        self.reader.retune(self.in_flight, || tune(lo, center_hz, ppm))?;
        self.center_freq_hz = center_hz;
        Ok(())
    }

    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        self.reader.read("pluto", buf)
    }

    /// `None` when the overflow flag can't be read (the radio stats then
    /// estimate loss from the delivered rate).
    fn stream_health(&self) -> Option<StreamHealth> {
        self.overflow_seen.then(|| self.reader.health("pluto"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linkage_and_enumeration_work_without_hardware() {
        assert!(lib_version().starts_with(|c: char| c.is_ascii_digit()));
        enumerate().expect("scan");
    }

    #[test]
    fn low_rates_use_the_fpga_divider() {
        assert_eq!(rate_plan(2_400_000.0).unwrap(), (2_400_000, false));
        assert_eq!(rate_plan(2_083_334.0).unwrap(), (2_083_334, false));
        assert_eq!(rate_plan(2_083_333.0).unwrap(), (16_666_664, true));
        assert_eq!(rate_plan(1_000_000.0).unwrap(), (8_000_000, true));
        assert_eq!(rate_plan(61_440_000.0).unwrap(), (61_440_000, false));
        assert!(rate_plan(260_000.0).is_err());
        assert!(rate_plan(61_440_001.0).is_err());
        assert!(rate_plan(f64::NAN).is_err());
    }

    #[test]
    fn buffers_are_powers_of_two_of_a_few_tens_of_ms() {
        assert_eq!(buffer_samples(2_400_000.0), 65_536);
        assert_eq!(buffer_samples(300_000.0), 8192);
        assert_eq!(buffer_samples(20_000_000.0), 524_288);
        assert_eq!(buffer_samples(61_440_000.0), 524_288);
    }

    #[test]
    fn samples_scale_to_unit_range() {
        let raw: Vec<u8> = [2047i16, -2048, 0, 1024].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut out = Vec::new();
        convert(&raw, 4, &mut out);
        assert_eq!(out, vec![Complex::new(2047.0 / 2048.0, -1.0), Complex::new(0.0, 0.5)]);
    }

    #[test]
    fn scan_results_are_filtered_to_plutos() {
        assert!(is_pluto("0456:b673 (Analog Devices Inc. PlutoSDR (ADALM-PLUTO)), serial=1044730a"));
        assert!(!is_pluto("Linux raspberrypi 6.1 (local)"));
    }
}
