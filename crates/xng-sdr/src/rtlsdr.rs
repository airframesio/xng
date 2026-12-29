//! Native RTL-SDR capture via librtlsdr (GPL-2.0-or-later library, linked
//! dynamically; the FFI declarations below are transcribed from rtl-sdr.h).
//!
//! Direct FFI, so an RTL-SDR works without SoapySDR and its SoapyRTLSDR
//! module. What this route adds over the SoapySDR one:
//! - **Fractional frequency correction.** librtlsdr takes whole ppm; here the
//!   whole part goes to the device (which corrects the tuning and the sample
//!   rate) and the rest is applied to the tuned frequency, so `ppm=-0.4`
//!   means what it says.
//! - **The tuner's own gain steps.** A gain in dB snaps to the nearest step
//!   the tuner reports, and the log names the step used.
//! - **Honest loss reports.** A transfer dropped because the decoder fell
//!   behind is counted and named in a warning. (The device itself has no
//!   loss counter, so [`crate::IqSource::stream_health`] stays `None` and the
//!   radio stats keep estimating USB loss from the delivered rate.)
//! - **A device that is unplugged is an error**, not a silent end of stream.
//!
//! librtlsdr delivers 8-bit unsigned IQ from `rtlsdr_read_async`, which
//! blocks; a reader thread runs it, the callback scales each transfer to
//! `Complex<f32>` and hands it to [`crate::IqSource::read`] through
//! [`crate::pump::SamplePump`], as the other native backends do.

use crate::pump::{SamplePump, sample_channel};
use crate::rtlsdr_model::{self, BlogModel};
use crate::{IqSource, SdrError};
use num_complex::Complex;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod ffi {
    use std::os::raw::{c_char, c_int, c_uchar, c_void};

    pub enum Device {}

    pub type ReadAsyncCb = unsafe extern "C" fn(buf: *mut c_uchar, len: u32, ctx: *mut c_void);

    extern "C" {
        pub fn rtlsdr_get_device_count() -> u32;
        pub fn rtlsdr_get_device_name(index: u32) -> *const c_char;
        pub fn rtlsdr_get_device_usb_strings(
            index: u32,
            manufact: *mut c_char,
            product: *mut c_char,
            serial: *mut c_char,
        ) -> c_int;
        pub fn rtlsdr_open(dev: *mut *mut Device, index: u32) -> c_int;
        pub fn rtlsdr_close(dev: *mut Device) -> c_int;
        pub fn rtlsdr_set_center_freq(dev: *mut Device, freq: u32) -> c_int;
        pub fn rtlsdr_set_freq_correction(dev: *mut Device, ppm: c_int) -> c_int;
        pub fn rtlsdr_get_tuner_type(dev: *mut Device) -> c_int;
        pub fn rtlsdr_get_tuner_gains(dev: *mut Device, gains: *mut c_int) -> c_int;
        pub fn rtlsdr_set_tuner_gain(dev: *mut Device, gain: c_int) -> c_int;
        pub fn rtlsdr_set_tuner_bandwidth(dev: *mut Device, bw: u32) -> c_int;
        pub fn rtlsdr_set_tuner_gain_mode(dev: *mut Device, manual: c_int) -> c_int;
        pub fn rtlsdr_set_sample_rate(dev: *mut Device, rate: u32) -> c_int;
        pub fn rtlsdr_set_agc_mode(dev: *mut Device, on: c_int) -> c_int;
        pub fn rtlsdr_set_direct_sampling(dev: *mut Device, on: c_int) -> c_int;
        pub fn rtlsdr_set_offset_tuning(dev: *mut Device, on: c_int) -> c_int;
        pub fn rtlsdr_reset_buffer(dev: *mut Device) -> c_int;
        pub fn rtlsdr_read_async(
            dev: *mut Device,
            cb: ReadAsyncCb,
            ctx: *mut c_void,
            buf_num: u32,
            buf_len: u32,
        ) -> c_int;
        pub fn rtlsdr_cancel_async(dev: *mut Device) -> c_int;
        pub fn rtlsdr_set_bias_tee(dev: *mut Device, on: c_int) -> c_int;
        pub fn rtlsdr_get_xtal_freq(dev: *mut Device, rtl_freq: *mut u32, tuner_freq: *mut u32) -> c_int;
    }
}

/// The sample rates the RTL2832U resamples to, `(min, max, step)` Hz
/// (librtlsdr's `rtlsdr_set_sample_rate` refuses anything else).
pub const RATE_RANGES: [(f64, f64, f64); 2] = [(225_001.0, 300_000.0, 0.0), (900_001.0, 3_200_000.0, 0.0)];
/// Transfers librtlsdr keeps submitted (its default).
const TRANSFERS: u32 = 15;
/// What can still hold the old frequency's samples once a retune's control
/// requests have returned: the transfer being filled and one finished but
/// not yet handed over. (The others are submitted but empty.)
const IN_FLIGHT_TRANSFERS: u64 = 2;
/// The skip count while the retune's control requests run: every transfer
/// that completes before they return holds the old frequency.
const SKIP_ALL: u64 = u64::MAX;
/// How often `read` looks for new drops to warn about.
const HEALTH_POLL: Duration = Duration::from_secs(1);

/// Whether librtlsdr will accept this sample rate.
pub fn rate_supported(rate: f64) -> bool {
    RATE_RANGES.iter().any(|&(lo, hi, _)| rate >= lo && rate <= hi)
}

/// Bytes per USB transfer for a sample rate: about 50 ms of samples, a
/// multiple of the 16384-byte URB, at most librtlsdr's default of 262144.
/// (The default is 55 ms at 2.4 MS/s but half a second at 250 kS/s.)
fn transfer_bytes(rate: f64) -> u32 {
    const URB: f64 = 16_384.0;
    let want = rate * 2.0 * 0.05;
    ((want / URB).ceil().clamp(1.0, 16.0) * URB) as u32
}

/// One attached RTL-SDR.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RtlDevice {
    /// librtlsdr's index (the `rtl=N` of a device string).
    pub index: u32,
    /// The dongle's name from librtlsdr's table, e.g. "Generic RTL2832U OEM".
    pub name: String,
    pub manufacturer: String,
    pub product: String,
    /// The serial in the EEPROM (`rtl_eeprom -s` sets it); often `00000001`
    /// on every dongle until changed. Empty when it could not be read.
    pub serial: String,
}

impl RtlDevice {
    /// The RTL-SDR Blog model that needs a library which knows it (V4, V4L).
    pub fn model(&self) -> Option<BlogModel> {
        BlogModel::from_usb_strings(&self.manufacturer, &self.product)
    }
}

fn c_string(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The attached RTL-SDRs (works without hardware: an empty list).
pub fn enumerate() -> Vec<RtlDevice> {
    let n = unsafe { ffi::rtlsdr_get_device_count() };
    (0..n)
        .map(|index| {
            let name = unsafe {
                let p = ffi::rtlsdr_get_device_name(index);
                if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
            };
            // librtlsdr writes up to 256 bytes into each.
            let (mut m, mut p, mut s) = ([0 as c_char; 256], [0 as c_char; 256], [0 as c_char; 256]);
            let ok = unsafe {
                ffi::rtlsdr_get_device_usb_strings(index, m.as_mut_ptr(), p.as_mut_ptr(), s.as_mut_ptr())
            } == 0;
            let text = |b: &[c_char]| if ok { c_string(b) } else { String::new() };
            RtlDevice { index, name, manufacturer: text(&m), product: text(&p), serial: text(&s) }
        })
        .collect()
}

/// The device a serial or an index selects. A serial matches exactly, else
/// as the tail or head of exactly one device's serial (as `rtl_sdr -d`
/// does); with neither given, the first device.
pub fn select(devices: &[RtlDevice], serial: Option<&str>, index: Option<u32>) -> Result<u32, SdrError> {
    if devices.is_empty() {
        return Err(SdrError::Device("no RTL-SDR found (is it plugged in?)".into()));
    }
    let listed = || devices.iter().map(|d| format!("{} ({})", d.serial, d.name)).collect::<Vec<_>>().join(", ");
    if let Some(sn) = serial {
        let exact: Vec<&RtlDevice> = devices.iter().filter(|d| d.serial == sn).collect();
        let found = if exact.is_empty() {
            devices.iter().filter(|d| d.serial.ends_with(sn) || d.serial.starts_with(sn)).collect()
        } else {
            exact
        };
        return match found.as_slice() {
            [d] => Ok(d.index),
            [] => Err(SdrError::Device(format!("no RTL-SDR with serial {sn}; found: {}", listed()))),
            // Dongles ship with the same serial: the index tells them apart.
            many => match index.filter(|i| many.iter().any(|d| d.index == *i)) {
                Some(i) => Ok(i),
                None => Err(SdrError::Device(format!(
                    "{} RTL-SDRs have the serial {sn}: give each its own (rtl_eeprom -s), or pick one with rtl=N",
                    many.len()
                ))),
            },
        };
    }
    match index {
        Some(i) if devices.iter().any(|d| d.index == i) => Ok(i),
        Some(i) => Err(SdrError::Device(format!("no RTL-SDR at index {i} ({} found)", devices.len()))),
        None => Ok(devices[0].index),
    }
}

/// Direct sampling: the RTL2832U's ADC without the tuner, for HF on dongles
/// wired for it (the Q branch on the RTL-SDR Blog V3). The V4 and V4L have
/// an upconverter instead: tune the HF frequency itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DirectSampling {
    #[default]
    Off,
    I,
    Q,
}

/// How to open an RTL-SDR.
#[derive(Clone, Debug, Default)]
pub struct RtlsdrConfig {
    pub serial: Option<String>,
    /// librtlsdr device index, when no serial is given (or several match).
    pub index: Option<u32>,
    pub sample_rate: f64,
    /// The frequency to receive, before `ppm` correction.
    pub center_freq_hz: u64,
    /// Tuner gain in dB, snapped to the nearest step the tuner has; `None`
    /// leaves the tuner's AGC on.
    pub gain_db: Option<f64>,
    /// Tuner IF filter width; `None` lets the tuner pick for the rate.
    pub bandwidth_hz: Option<f64>,
    /// Bias tee (GPIO 0, as on the RTL-SDR Blog V3/V4): `Some(false)`
    /// switches it off (the dongle keeps the last setting across opens);
    /// `None` leaves the GPIO alone, which on dongles without a bias tee is
    /// wired to something else.
    pub bias: Option<bool>,
    /// The radio's clock error in ppm: positive when its clock runs fast,
    /// so that carriers read low. A carrier that reads N ppm high needs
    /// `ppm = -N`. Fractions are honoured.
    pub ppm: f64,
    pub direct_sampling: DirectSampling,
    /// Offset tuning (E4000 and FC001x tuners; the R820T/R828D have none
    /// and refuse it).
    pub offset_tuning: bool,
    /// The RTL2832U's own digital AGC, after the tuner.
    pub digital_agc: bool,
    /// Swap I and Q (mirrors the spectrum).
    pub iq_swap: bool,
}

/// The whole-ppm correction for the device and what is left for the tuning.
fn split_ppm(ppm: f64) -> (c_int, f64) {
    let whole = ppm.round();
    (whole as c_int, ppm - whole)
}

/// The tuner gain step (tenths of a dB) nearest to `db`.
fn nearest_gain(steps: &[c_int], db: f64) -> Option<c_int> {
    let want = db * 10.0;
    steps.iter().copied().min_by(|a, b| (*a as f64 - want).abs().total_cmp(&(*b as f64 - want).abs()))
}

fn tuner_name(t: c_int) -> &'static str {
    match t {
        1 => "E4000",
        2 => "FC0012",
        3 => "FC0013",
        4 => "FC2580",
        5 => "R820T",
        6 => "R828D",
        _ => "unknown tuner",
    }
}

/// librtlsdr returns libusb's error codes from open.
fn open_error(code: c_int) -> String {
    match code {
        -3 => "access denied: install the rtl-sdr udev rules or add your user to the plugdev group".into(),
        -4 => "no such device (unplugged?)".into(),
        -5 => "device not found".into(),
        -6 => "device busy: another program has it open, or the kernel's DVB driver \
               (dvb_usb_rtl28xxu) claimed it; close the program or blacklist the driver"
            .into(),
        c => format!("error {c}"),
    }
}

fn check(what: &str, ret: c_int) -> Result<(), SdrError> {
    if ret == 0 { Ok(()) } else { Err(SdrError::Device(format!("rtlsdr {what} failed ({ret})"))) }
}

#[derive(Default)]
struct StreamStats {
    transfers: AtomicU64,
    /// Samples dropped this side: transfers that found the channel full.
    chan_dropped: AtomicU64,
    /// Transfers still to throw away after a retune (old-frequency samples).
    skip: AtomicU64,
    /// Held by the callback from its skip check through its send, and by a
    /// retune around each change to `skip` (see the HackRF backend).
    gate: std::sync::Mutex<()>,
    /// The reader thread has left `rtlsdr_read_async`.
    ended: AtomicBool,
    /// What `rtlsdr_read_async` returned.
    exit_code: AtomicI32,
}

struct StreamCtx {
    tx: SyncSender<Vec<Complex<f32>>>,
    stats: Arc<StreamStats>,
    iq_swap: bool,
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

unsafe extern "C" fn rx_callback(buf: *mut u8, len: u32, ctx: *mut c_void) {
    let ctx = &*(ctx as *const StreamCtx);
    let n = len as usize / 2;
    if n == 0 || buf.is_null() {
        return;
    }
    let _gate = ctx.stats.gate.lock().unwrap_or_else(|e| e.into_inner());
    // A transfer captured before a retune: discard it, not a loss.
    if take_skip(&ctx.stats.skip) {
        return;
    }
    let raw = std::slice::from_raw_parts(buf as *const u8, n * 2);
    let mut out = Vec::with_capacity(n);
    convert(raw, ctx.iq_swap, &mut out);
    ctx.stats.transfers.fetch_add(1, Ordering::Relaxed);
    // Never block the USB thread: the dongle has no buffer to speak of, so
    // waiting here loses samples anyway. Count what is dropped instead.
    if ctx.tx.try_send(out).is_err() {
        ctx.stats.chan_dropped.fetch_add(n as u64, Ordering::Relaxed);
    }
}

/// 8-bit unsigned (offset binary) interleaved IQ to `Complex<f32>` in
/// [-1, 1]: the ADC's 0..255 is centred on 127.5, scaled as the `.cu8` file
/// reader scales it, so a recording replays as the same numbers.
fn convert(raw: &[u8], iq_swap: bool, out: &mut Vec<Complex<f32>>) {
    static LUT: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    let lut = LUT.get_or_init(|| std::array::from_fn(|v| (v as f32 - 127.5) / 127.5));
    let pairs = raw.as_chunks::<2>().0.iter();
    if iq_swap {
        out.extend(pairs.map(|&[i, q]| Complex::new(lut[q as usize], lut[i as usize])));
    } else {
        out.extend(pairs.map(|&[i, q]| Complex::new(lut[i as usize], lut[q as usize])));
    }
}

/// Device handle shared with the reader thread. librtlsdr's control requests
/// (retune, cancel) are made from the owning thread while the reader thread
/// sits in `rtlsdr_read_async`, as rtl_tcp and SoapyRTLSDR do; libusb
/// serialises them.
#[derive(Clone, Copy)]
struct DevPtr(*mut ffi::Device);
unsafe impl Send for DevPtr {}

/// A single-channel RX capture from an RTL-SDR.
pub struct RtlsdrIqSource {
    dev: DevPtr,
    pump: SamplePump,
    sample_rate: f64,
    center_freq_hz: u64,
    /// The part of `ppm` the device could not take (see [`split_ppm`]).
    residual_ppm: f64,
    stats: Arc<StreamStats>,
    reader: Option<std::thread::JoinHandle<()>>,
    /// What the open settled on, for the log.
    summary: String,
    /// Something the owner of this model should know about the settings.
    note: Option<String>,
    last_check: Instant,
    warned: u64,
}

// The device handle is used by the owning thread and the reader thread as
// described at [`DevPtr`]; samples arrive via the channel.
unsafe impl Send for RtlsdrIqSource {}

impl RtlsdrIqSource {
    /// Open (by serial or index), configure, tune and start streaming.
    pub fn open(cfg: &RtlsdrConfig) -> Result<Self, SdrError> {
        if !rate_supported(cfg.sample_rate) {
            return Err(SdrError::Config(format!(
                "rtlsdr sample rate {} S/s is not one the RTL2832U does (225001-300000 or 900001-3200000 S/s)",
                cfg.sample_rate
            )));
        }
        crate::check_ppm("rtlsdr", cfg.ppm)?;
        let (dev_ppm, residual_ppm) = split_ppm(cfg.ppm);
        let tuned = tuned_hz(cfg.center_freq_hz, residual_ppm)?;
        if let Some(sn) = &cfg.serial {
            CString::new(sn.as_str()).map_err(|_| SdrError::Config("rtlsdr serial has a NUL".into()))?;
        }
        let devices = enumerate();
        let index = select(&devices, cfg.serial.as_deref(), cfg.index)?;
        let model = devices.iter().find(|d| d.index == index).and_then(RtlDevice::model);

        let mut dev: *mut ffi::Device = std::ptr::null_mut();
        let ret = unsafe { ffi::rtlsdr_open(&mut dev, index) };
        if ret != 0 || dev.is_null() {
            return Err(SdrError::Device(format!("rtlsdr_open (device {index}): {}", open_error(ret))));
        }
        let guard = scopeguard(dev);

        // A V4 on a librtlsdr without V4 support opens fine and then tunes
        // every frequency wrong: say so here instead.
        if model == Some(BlogModel::V4) {
            let mut tuner_xtal = 0u32;
            let got = unsafe { ffi::rtlsdr_get_xtal_freq(dev, std::ptr::null_mut(), &mut tuner_xtal) };
            if got == 0 && !rtlsdr_model::v4_tuner_clock_ok(tuner_xtal) {
                let why = rtlsdr_model::v4_unsupported(tuner_xtal, None);
                if rtlsdr_model::v4_check_enabled() {
                    return Err(SdrError::Device(format!("rtlsdr: {why}")));
                }
                eprintln!("rtlsdr WARNING: {why}");
            }
        }
        check("set_sample_rate", unsafe { ffi::rtlsdr_set_sample_rate(dev, cfg.sample_rate.round() as u32) })?;
        if dev_ppm != 0 {
            // -2: the correction is already that value.
            let r = unsafe { ffi::rtlsdr_set_freq_correction(dev, dev_ppm) };
            if r != 0 && r != -2 {
                check("set_freq_correction", r)?;
            }
        }
        let direct = match cfg.direct_sampling {
            DirectSampling::Off => 0,
            DirectSampling::I => 1,
            DirectSampling::Q => 2,
        };
        if direct != 0 {
            check("set_direct_sampling", unsafe { ffi::rtlsdr_set_direct_sampling(dev, direct) })?;
        }
        if cfg.offset_tuning {
            let r = unsafe { ffi::rtlsdr_set_offset_tuning(dev, 1) };
            if r != 0 {
                return Err(SdrError::Config(format!(
                    "rtlsdr offset tuning is not available on this dongle's tuner ({r}); the R820T/R828D have none"
                )));
            }
        }
        let tuner = tuner_name(unsafe { ffi::rtlsdr_get_tuner_type(dev) });
        let gain = match cfg.gain_db {
            // Direct sampling bypasses the tuner: its gain does nothing.
            _ if direct != 0 => "tuner bypassed".to_owned(),
            Some(db) => {
                let n = unsafe { ffi::rtlsdr_get_tuner_gains(dev, std::ptr::null_mut()) };
                let mut steps = vec![0 as c_int; n.max(0) as usize];
                if n > 0 {
                    let got = unsafe { ffi::rtlsdr_get_tuner_gains(dev, steps.as_mut_ptr()) };
                    steps.truncate(got.max(0) as usize);
                }
                let step = nearest_gain(&steps, db)
                    .ok_or_else(|| SdrError::Device("rtlsdr tuner reports no gain steps".into()))?;
                check("set_tuner_gain_mode", unsafe { ffi::rtlsdr_set_tuner_gain_mode(dev, 1) })?;
                check("set_tuner_gain", unsafe { ffi::rtlsdr_set_tuner_gain(dev, step) })?;
                format!("gain {:.1} dB", step as f64 / 10.0)
            }
            None => {
                check("set_tuner_gain_mode", unsafe { ffi::rtlsdr_set_tuner_gain_mode(dev, 0) })?;
                "tuner AGC".to_owned()
            }
        };
        check("set_agc_mode", unsafe { ffi::rtlsdr_set_agc_mode(dev, cfg.digital_agc as c_int) })?;
        if let Some(bw) = cfg.bandwidth_hz {
            check("set_tuner_bandwidth", unsafe { ffi::rtlsdr_set_tuner_bandwidth(dev, bw.max(0.0) as u32) })?;
        }
        // Only touch the GPIO when asked, on or off: librtlsdr does not
        // reset it, so a bias tee left on by an earlier session stays on.
        if let Some(on) = cfg.bias {
            check("set_bias_tee", unsafe { ffi::rtlsdr_set_bias_tee(dev, on as c_int) })?;
        }
        check("set_center_freq", unsafe { ffi::rtlsdr_set_center_freq(dev, tuned) })?;
        check("reset_buffer", unsafe { ffi::rtlsdr_reset_buffer(dev) })?;

        let (tx, pump) = sample_channel();
        let stats = Arc::new(StreamStats::default());
        let ctx = StreamCtx { tx, stats: stats.clone(), iq_swap: cfg.iq_swap };
        let dev = DevPtr(dev);
        let buf_len = transfer_bytes(cfg.sample_rate);
        let reader = std::thread::Builder::new()
            .name("rtlsdr-usb".into())
            .spawn(move || {
                let d = dev;
                // Blocks until cancelled or the device is lost. `ctx` lives
                // on this stack for as long as the callback can run; dropping
                // it afterwards closes the channel.
                let ret = unsafe {
                    ffi::rtlsdr_read_async(d.0, rx_callback, &ctx as *const StreamCtx as *mut c_void, TRANSFERS, buf_len)
                };
                ctx.stats.exit_code.store(ret, Ordering::Relaxed);
                ctx.stats.ended.store(true, Ordering::Release);
            })
            .map_err(|e| SdrError::Device(format!("rtlsdr reader thread: {e}")))?;
        std::mem::forget(guard);

        let mut summary = match model {
            Some(m) => format!("{}, {tuner}, {gain}", m.name()),
            None => format!("{tuner}, {gain}"),
        };
        let note = model.and_then(|m| rtlsdr_model::hf_note(m, cfg.center_freq_hz, direct != 0));
        if cfg.digital_agc {
            summary.push_str(", digital AGC");
        }
        match cfg.direct_sampling {
            DirectSampling::Off => {}
            DirectSampling::I => summary.push_str(", direct sampling (I)"),
            DirectSampling::Q => summary.push_str(", direct sampling (Q)"),
        }
        if cfg.ppm != 0.0 {
            summary.push_str(&format!(", clock corrected {:+.3} ppm", cfg.ppm));
        }
        match cfg.bias {
            Some(true) => summary.push_str(", bias tee on"),
            Some(false) => summary.push_str(", bias tee off"),
            None => {}
        }
        Ok(Self {
            dev,
            pump,
            sample_rate: cfg.sample_rate,
            center_freq_hz: cfg.center_freq_hz,
            residual_ppm,
            stats,
            reader: Some(reader),
            summary,
            note,
            last_check: Instant::now(),
            warned: 0,
        })
    }

    /// The tuner, gain and options the open settled on, for the log.
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// A caution about this dongle model and the settings given (how an
    /// RTL-SDR Blog V4 or V4L receives HF), for the log.
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }
}

/// The frequency to give librtlsdr (32-bit Hz) for a wanted one.
fn tuned_hz(center_hz: u64, residual_ppm: f64) -> Result<u32, SdrError> {
    let f = crate::clock_corrected(center_hz as f64, residual_ppm).round();
    if f < 1.0 || f > u32::MAX as f64 {
        return Err(SdrError::Config(format!("rtlsdr can't tune {center_hz} Hz")));
    }
    Ok(f as u32)
}

fn scopeguard(dev: *mut ffi::Device) -> impl Drop {
    struct G(*mut ffi::Device);
    impl Drop for G {
        fn drop(&mut self) {
            unsafe { ffi::rtlsdr_close(self.0) };
        }
    }
    G(dev)
}

/// The warning for transfers dropped since the last check.
fn new_drops(last: u64, now: u64, transfers: u64) -> Option<String> {
    (now > last).then(|| {
        format!(
            "rtlsdr stream WARNING: chan_dropped={now} samples over {transfers} transfers (new: +{}): \
             the decoder is not keeping up",
            now - last
        )
    })
}

impl Drop for RtlsdrIqSource {
    fn drop(&mut self) {
        if let Some(h) = self.reader.take() {
            // A cancel that arrives before rtlsdr_read_async has started is
            // ignored, so ask until the thread has left it.
            while !self.stats.ended.load(Ordering::Acquire) && !h.is_finished() {
                unsafe { ffi::rtlsdr_cancel_async(self.dev.0) };
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = h.join();
        }
        unsafe { ffi::rtlsdr_close(self.dev.0) };
    }
}

impl IqSource for RtlsdrIqSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn center_freq_hz(&self) -> u64 {
        self.center_freq_hz
    }

    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        let tuned = tuned_hz(center_hz, self.residual_ppm)?;
        // Samples from before the retune must not pass as the new
        // frequency's: skip every transfer that completes while the control
        // requests run, then the ones still in flight once they return, and
        // drop what is already queued. (The tuner's PLL settling is the
        // caller's to allow.)
        let gate = || self.stats.gate.lock().unwrap_or_else(|e| e.into_inner());
        {
            let _g = gate();
            self.stats.skip.store(SKIP_ALL, Ordering::Relaxed);
        }
        if let Err(e) = check("set_center_freq", unsafe { ffi::rtlsdr_set_center_freq(self.dev.0, tuned) }) {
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
        if self.last_check.elapsed() >= HEALTH_POLL {
            self.last_check = Instant::now();
            let now = self.stats.chan_dropped.load(Ordering::Relaxed);
            if let Some(msg) = new_drops(self.warned, now, self.stats.transfers.load(Ordering::Relaxed)) {
                eprintln!("{msg}");
            }
            self.warned = now;
        }
        match self.pump.read(buf) {
            // The reader thread left rtlsdr_read_async on its own: librtlsdr
            // cancels the stream when a transfer fails (the dongle was
            // unplugged, or the bus reset).
            Err(SdrError::EndOfStream) => Err(SdrError::Device(format!(
                "rtlsdr stream stopped (device unplugged or USB error; librtlsdr returned {})",
                self.stats.exit_code.load(Ordering::Relaxed)
            ))),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(index: u32, serial: &str) -> RtlDevice {
        RtlDevice {
            index,
            name: "Generic RTL2832U OEM".into(),
            manufacturer: "Realtek".into(),
            product: "RTL2838UHIDIR".into(),
            serial: serial.into(),
        }
    }

    #[test]
    fn linkage_and_enumeration_work_without_hardware() {
        // Whatever is attached, each device has the index it was listed at.
        for (k, d) in enumerate().iter().enumerate() {
            assert_eq!(d.index, k as u32);
        }
    }

    #[test]
    fn opening_with_no_dongle_says_so() {
        if !enumerate().is_empty() {
            return; // a real dongle is attached: don't grab it from a unit test
        }
        let cfg = RtlsdrConfig { sample_rate: 2_400_000.0, center_freq_hz: 131_550_000, ..Default::default() };
        match RtlsdrIqSource::open(&cfg) {
            Err(SdrError::Device(m)) => assert!(m.contains("no RTL-SDR found"), "{m}"),
            other => panic!("expected a device error, got {:?}", other.err()),
        }
    }

    #[test]
    fn bad_settings_are_refused_before_the_device_is_touched() {
        let ok = RtlsdrConfig { sample_rate: 2_400_000.0, center_freq_hz: 131_550_000, ..Default::default() };
        for cfg in [
            RtlsdrConfig { sample_rate: 500_000.0, ..ok.clone() },
            RtlsdrConfig { sample_rate: 6_000_000.0, ..ok.clone() },
            RtlsdrConfig { sample_rate: f64::NAN, ..ok.clone() },
            RtlsdrConfig { ppm: 558.0, ..ok.clone() },
            RtlsdrConfig { center_freq_hz: 5_800_000_000, ..ok.clone() },
            RtlsdrConfig { center_freq_hz: 0, ..ok.clone() },
        ] {
            assert!(matches!(RtlsdrIqSource::open(&cfg), Err(SdrError::Config(_))), "{cfg:?}");
        }
    }

    #[test]
    fn the_rtl2832_rate_ranges() {
        for ok in [225_001.0, 250_000.0, 300_000.0, 900_001.0, 1_024_000.0, 2_400_000.0, 3_200_000.0] {
            assert!(rate_supported(ok), "{ok}");
        }
        for bad in [0.0, 225_000.0, 300_001.0, 900_000.0, 3_200_001.0, f64::NAN] {
            assert!(!rate_supported(bad), "{bad}");
        }
    }

    #[test]
    fn transfers_are_about_50_ms_and_whole_urbs() {
        assert_eq!(transfer_bytes(2_400_000.0), 15 * 16_384);
        assert_eq!(transfer_bytes(3_200_000.0), 16 * 16_384);
        assert_eq!(transfer_bytes(250_000.0), 2 * 16_384);
        assert_eq!(transfer_bytes(1_024_000.0), 7 * 16_384);
        for r in [225_001.0, 1e6, 2.4e6, 3.2e6] {
            let b = transfer_bytes(r);
            assert!(b % 16_384 == 0 && (16_384..=262_144).contains(&b));
        }
    }

    #[test]
    fn a_serial_selects_one_device_or_explains_why_not() {
        let two = [dev(0, "00000001"), dev(1, "978uat")];
        assert_eq!(select(&two, None, None).unwrap(), 0);
        assert_eq!(select(&two, Some("978uat"), None).unwrap(), 1);
        assert_eq!(select(&two, Some("00000001"), None).unwrap(), 0);
        // A tail or a head of the serial, as rtl_sdr -d takes it.
        assert_eq!(select(&two, Some("1"), None).unwrap(), 0);
        assert_eq!(select(&two, Some("978"), None).unwrap(), 1);
        assert_eq!(select(&two, None, Some(1)).unwrap(), 1);
        let e = select(&two, Some("1090"), None).unwrap_err().to_string();
        assert!(e.contains("no RTL-SDR with serial 1090") && e.contains("978uat"), "{e}");
        assert!(select(&two, None, Some(2)).is_err());
        assert!(select(&[], None, None).unwrap_err().to_string().contains("no RTL-SDR found"));
    }

    #[test]
    fn an_exact_serial_wins_over_one_it_is_part_of() {
        let devs = [dev(0, "10000001"), dev(1, "00000001"), dev(2, "1")];
        assert_eq!(select(&devs, Some("1"), None).unwrap(), 2);
        assert_eq!(select(&devs, Some("00000001"), None).unwrap(), 1);
    }

    #[test]
    fn dongles_sharing_a_serial_need_an_index() {
        let twins = [dev(0, "00000001"), dev(1, "00000001")];
        let e = select(&twins, Some("00000001"), None).unwrap_err().to_string();
        assert!(e.contains("2 RTL-SDRs have the serial 00000001") && e.contains("rtl_eeprom"), "{e}");
        assert_eq!(select(&twins, Some("00000001"), Some(1)).unwrap(), 1);
    }

    #[test]
    fn whole_ppm_goes_to_the_device_and_the_rest_to_the_tuning() {
        assert_eq!(split_ppm(0.0), (0, 0.0));
        let (d, r) = split_ppm(-0.4);
        assert_eq!(d, 0);
        assert!((r + 0.4).abs() < 1e-12);
        let (d, r) = split_ppm(52.3);
        assert_eq!(d, 52);
        assert!((r - 0.3).abs() < 1e-9);
        let (d, r) = split_ppm(-1.7);
        assert_eq!(d, -2);
        assert!((r - 0.3).abs() < 1e-9);
        // A clock 0.4 ppm slow reads carriers high: tune a little higher.
        let f = tuned_hz(1_090_000_000, -0.4).unwrap();
        assert_eq!(f, 1_090_000_436);
        assert_eq!(tuned_hz(131_550_000, 0.0).unwrap(), 131_550_000);
    }

    #[test]
    fn a_gain_snaps_to_the_nearest_tuner_step() {
        // The R820T's table, tenths of a dB.
        let r820t = [
            0, 9, 14, 27, 37, 77, 87, 125, 144, 157, 166, 197, 207, 229, 254, 280, 297, 328, 338, 364, 372, 386, 402,
            421, 434, 439, 445, 480, 496,
        ];
        assert_eq!(nearest_gain(&r820t, 28.0), Some(280));
        assert_eq!(nearest_gain(&r820t, 40.0), Some(402));
        assert_eq!(nearest_gain(&r820t, 49.6), Some(496));
        assert_eq!(nearest_gain(&r820t, 99.0), Some(496));
        assert_eq!(nearest_gain(&r820t, -3.0), Some(0));
        assert_eq!(nearest_gain(&[], 28.0), None);
    }

    #[test]
    fn samples_centre_on_the_adc_midpoint() {
        let mut out = Vec::new();
        convert(&[0, 255, 127, 128], false, &mut out);
        assert_eq!(out[0], Complex::new(-1.0, 1.0));
        assert_eq!(out[1], Complex::new(-0.5 / 127.5, 0.5 / 127.5));
        // An odd trailing byte is not a sample.
        out.clear();
        convert(&[10, 20, 30], false, &mut out);
        assert_eq!(out.len(), 1);
        out.clear();
        convert(&[0, 255], true, &mut out);
        assert_eq!(out[0], Complex::new(1.0, -1.0));
    }

    #[test]
    fn the_callback_converts_counts_and_drops_when_the_reader_lags() {
        let (tx, mut pump) = sample_channel();
        let stats = Arc::new(StreamStats::default());
        let ctx = StreamCtx { tx, stats: stats.clone(), iq_swap: false };
        let p = &ctx as *const StreamCtx as *mut c_void;
        let mut raw = [255u8, 0, 255, 0];
        unsafe { rx_callback(raw.as_mut_ptr(), 4, p) };
        let mut buf = [Complex::new(0.0f32, 0.0); 8];
        assert_eq!(pump.read(&mut buf).unwrap(), 2);
        assert!(buf[0].re > 0.99 && buf[0].im < -0.99);
        // After a retune the in-flight transfers are thrown away, uncounted.
        stats.skip.store(IN_FLIGHT_TRANSFERS, Ordering::Relaxed);
        for _ in 0..IN_FLIGHT_TRANSFERS {
            unsafe { rx_callback(raw.as_mut_ptr(), 4, p) };
        }
        assert_eq!(stats.transfers.load(Ordering::Relaxed), 1);
        // Nobody reading: the channel fills, then transfers are dropped and counted.
        for _ in 0..200 {
            unsafe { rx_callback(raw.as_mut_ptr(), 4, p) };
        }
        let dropped = stats.chan_dropped.load(Ordering::Relaxed);
        assert!(dropped > 0 && dropped % 2 == 0, "{dropped}");
        assert_eq!(stats.transfers.load(Ordering::Relaxed), 201);
        // An empty or null transfer is ignored.
        unsafe { rx_callback(raw.as_mut_ptr(), 0, p) };
        unsafe { rx_callback(std::ptr::null_mut(), 4, p) };
        assert_eq!(stats.transfers.load(Ordering::Relaxed), 201);
    }

    #[test]
    fn a_retune_skips_every_transfer_until_it_returns_then_those_in_flight() {
        let skip = AtomicU64::new(0);
        assert!(!take_skip(&skip));
        skip.store(SKIP_ALL, Ordering::Relaxed);
        assert!((0..1_000).all(|_| take_skip(&skip)));
        skip.store(IN_FLIGHT_TRANSFERS, Ordering::Relaxed);
        assert_eq!((0..20).filter(|_| take_skip(&skip)).count() as u64, IN_FLIGHT_TRANSFERS);
    }

    #[test]
    fn drops_warn_once_not_forever() {
        assert_eq!(new_drops(0, 0, 100), None);
        let w = new_drops(0, 122_880, 200).unwrap();
        assert!(w.contains("chan_dropped=122880") && w.contains("(new: +122880)"), "{w}");
        assert_eq!(new_drops(122_880, 122_880, 300), None);
    }

    #[test]
    fn open_errors_say_what_to_do() {
        assert!(open_error(-3).contains("udev"));
        assert!(open_error(-6).contains("dvb_usb_rtl28xxu"));
        assert_eq!(open_error(-99), "error -99");
    }

    #[test]
    fn usb_strings_stop_at_the_nul() {
        let mut b = [0 as c_char; 256];
        for (k, c) in b"00000001".iter().enumerate() {
            b[k] = *c as c_char;
        }
        assert_eq!(c_string(&b), "00000001");
        assert_eq!(c_string(&[0; 4]), "");
    }
}
