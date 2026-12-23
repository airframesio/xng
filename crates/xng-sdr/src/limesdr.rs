//! Native LimeSDR capture via LimeSuite (Apache-2.0 library, linked
//! dynamically; the FFI declarations below are transcribed from
//! `lime/LimeSuite.h`).
//!
//! The `limesdr-ng` feature links LimeSuiteNG's `limesuiteng-legacyapi`
//! instead, which offers the same C API over the newer library and so adds
//! the boards only LimeSuiteNG opens (the LimeSDR XTRX among them).
//!
//! Direct FFI against LimeSuite's C API, so a LimeSDR-USB or LimeSDR Mini
//! works without SoapySDR and its SoapyLMS7 module. What this gives over the
//! SoapySDR route:
//! - **Real loss counts.** Every block LimeSuite hands out carries the
//!   hardware sample counter of its first sample, so a jump in that counter
//!   is an exact count of samples lost (the FIFO overflowed because the
//!   decoder fell behind, or USB packets were dropped). Those, and the
//!   library's own overrun and dropped-packet counts, reach the radio stats
//!   through [`crate::IqSource::stream_health`].
//! - **Frequency correction.** `ppm` scales the tuned frequency and the
//!   sample rate, as on the native HackRF backend.
//! - **The receive port by name** (`LNAH`, `LNAL`, `LNAW`). A LimeSDR Mini
//!   has one antenna connector and switches behind it by frequency; a
//!   LimeSDR-USB has a connector per port, so the port says where the
//!   antenna is and is never changed on a retune.
//!
//! LimeSuite runs its own USB thread and FIFO; [`crate::IqSource::read`]
//! pulls normalised `f32` IQ straight out of that FIFO with
//! `LMS_RecvStream`, so there is no callback and no second queue here.

use crate::{IqSource, SdrError, StreamHealth};
use num_complex::Complex;
use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

mod ffi {
    use std::os::raw::{c_char, c_int, c_uint, c_void};

    /// `lms_device_t` is `void`.
    pub type Device = c_void;
    /// `lms_info_str_t`.
    pub type InfoStr = [c_char; 256];
    /// `lms_name_t`: 16 characters in LimeSuite, 64 in LimeSuiteNG's copy
    /// of the header.
    #[cfg(not(feature = "limesdr-ng"))]
    pub const NAME_LEN: usize = 16;
    #[cfg(feature = "limesdr-ng")]
    pub const NAME_LEN: usize = 64;
    pub type Name = [c_char; NAME_LEN];

    /// `lms_range_t`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Range {
        pub min: f64,
        pub max: f64,
        pub step: f64,
    }

    /// `lms_stream_meta_t`.
    #[repr(C)]
    #[derive(Default)]
    pub struct StreamMeta {
        pub timestamp: u64,
        pub wait_for_timestamp: bool,
        pub flush_partial_packet: bool,
    }

    /// `lms_stream_t`. `link_fmt` is the last field and was added after the
    /// others; an older library reads only the fields before it.
    #[repr(C)]
    pub struct Stream {
        pub handle: usize,
        pub is_tx: bool,
        pub channel: u32,
        pub fifo_size: u32,
        pub throughput_vs_latency: f32,
        pub data_fmt: c_uint,
        pub link_fmt: c_uint,
    }

    /// `lms_stream_status_t`. The three counters are "since the last call".
    #[repr(C)]
    #[derive(Default)]
    pub struct StreamStatus {
        pub active: bool,
        pub fifo_filled_count: u32,
        pub fifo_size: u32,
        pub underrun: u32,
        pub overrun: u32,
        pub dropped_packets: u32,
        pub sample_rate: f64,
        pub link_rate: f64,
        pub timestamp: u64,
    }

    pub const LMS_FMT_F32: c_uint = 0;
    pub const LMS_LINK_FMT_DEFAULT: c_uint = 0;
    pub const LMS_CH_RX: bool = false;
    pub const LMS_LOG_WARNING: c_int = 2;

    pub type LogHandler = unsafe extern "C" fn(c_int, *const c_char);

    extern "C" {
        pub fn LMS_GetLibraryVersion() -> *const c_char;
        pub fn LMS_RegisterLogHandler(handler: LogHandler);
        pub fn LMS_GetDeviceList(dev_list: *mut InfoStr) -> c_int;
        pub fn LMS_Open(device: *mut *mut Device, info: *const c_char, args: *mut c_void) -> c_int;
        pub fn LMS_Close(device: *mut Device) -> c_int;
        pub fn LMS_Init(device: *mut Device) -> c_int;
        pub fn LMS_GetNumChannels(device: *mut Device, dir_tx: bool) -> c_int;
        pub fn LMS_EnableChannel(device: *mut Device, dir_tx: bool, chan: usize, enabled: bool) -> c_int;
        pub fn LMS_SetSampleRate(device: *mut Device, rate: f64, oversample: usize) -> c_int;
        pub fn LMS_GetSampleRate(
            device: *mut Device,
            dir_tx: bool,
            chan: usize,
            host_hz: *mut f64,
            rf_hz: *mut f64,
        ) -> c_int;
        pub fn LMS_GetSampleRateRange(device: *mut Device, dir_tx: bool, range: *mut Range) -> c_int;
        pub fn LMS_SetLOFrequency(device: *mut Device, dir_tx: bool, chan: usize, frequency: f64) -> c_int;
        pub fn LMS_GetLOFrequencyRange(device: *mut Device, dir_tx: bool, range: *mut Range) -> c_int;
        pub fn LMS_GetAntennaList(device: *mut Device, dir_tx: bool, chan: usize, list: *mut Name) -> c_int;
        pub fn LMS_SetAntenna(device: *mut Device, dir_tx: bool, chan: usize, index: usize) -> c_int;
        pub fn LMS_SetGaindB(device: *mut Device, dir_tx: bool, chan: usize, gain: c_uint) -> c_int;
        pub fn LMS_SetLPFBW(device: *mut Device, dir_tx: bool, chan: usize, bandwidth: f64) -> c_int;
        pub fn LMS_GetLPFBWRange(device: *mut Device, dir_tx: bool, range: *mut Range) -> c_int;
        pub fn LMS_Calibrate(device: *mut Device, dir_tx: bool, chan: usize, bw: f64, flags: c_uint) -> c_int;
        pub fn LMS_SetupStream(device: *mut Device, stream: *mut Stream) -> c_int;
        pub fn LMS_DestroyStream(device: *mut Device, stream: *mut Stream) -> c_int;
        pub fn LMS_StartStream(stream: *mut Stream) -> c_int;
        pub fn LMS_StopStream(stream: *mut Stream) -> c_int;
        pub fn LMS_RecvStream(
            stream: *mut Stream,
            samples: *mut c_void,
            sample_count: usize,
            meta: *mut StreamMeta,
            timeout_ms: c_uint,
        ) -> c_int;
        pub fn LMS_GetStreamStatus(stream: *mut Stream, status: *mut StreamStatus) -> c_int;
    }
}

/// The combined receive gain `LMS_SetGaindB` takes, dB.
pub const GAIN_MAX_DB: u32 = 73;
/// How often `read` asks the library for its overrun counters.
const HEALTH_POLL: Duration = Duration::from_secs(1);
/// How long `read` waits for samples before calling the stream stalled.
const READ_TIMEOUT_MS: u32 = 2000;
/// The smallest calibration bandwidth LimeSuite accepts.
const CAL_MIN_BW_HZ: f64 = 2.5e6;
/// After a retune, samples this long past the last one seen may still be on
/// their way from the old frequency (USB transfers in flight).
const RETUNE_IN_FLIGHT_S: f64 = 0.05;
/// A jump in the hardware sample counter longer than this is a counter
/// reset, not a loss.
const MAX_GAP_S: f64 = 30.0;

/// The last warning or error LimeSuite logged, for error messages.
static LAST_ERROR: Mutex<String> = Mutex::new(String::new());

/// LimeSuite's default handler prints every message, progress chatter
/// included, to stderr. This one keeps the warnings and errors, and
/// remembers the last for error messages.
unsafe extern "C" fn log_handler(level: c_int, msg: *const c_char) {
    if msg.is_null() || level > ffi::LMS_LOG_WARNING {
        return;
    }
    let text = CStr::from_ptr(msg).to_string_lossy().into_owned();
    eprintln!("limesuite: {text}");
    *LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = text;
}

fn init_logging() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe { ffi::LMS_RegisterLogHandler(log_handler) });
}

fn last_error() -> String {
    std::mem::take(&mut *LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()))
}

fn check(what: &str, ret: c_int) -> Result<(), SdrError> {
    if ret >= 0 {
        return Ok(());
    }
    let why = last_error();
    Err(SdrError::Device(if why.is_empty() { format!("{what} failed") } else { format!("{what}: {why}") }))
}

fn cstr(chars: &[c_char]) -> String {
    let bytes: Vec<u8> = chars.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// LimeSuite's version string (linkage smoke test; works without hardware).
pub fn lib_version() -> String {
    unsafe { CStr::from_ptr(ffi::LMS_GetLibraryVersion()).to_string_lossy().into_owned() }
}

/// One attached LimeSDR, from LimeSuite's device string
/// (`LimeSDR Mini, media=USB 3.0, module=FT601, addr=24607:1027, serial=1D3AC940C7E517`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LimeDevice {
    /// Board name, e.g. `LimeSDR-USB` or `LimeSDR Mini`.
    pub name: String,
    pub serial: String,
    /// The whole string, which `LMS_Open` takes.
    pub info: String,
}

impl LimeDevice {
    fn parse(info: &str) -> Self {
        let mut parts = info.split(',').map(str::trim);
        let name = parts.next().unwrap_or("").to_owned();
        let serial = parts.find_map(|p| p.strip_prefix("serial=")).unwrap_or("").to_owned();
        Self { name, serial, info: info.to_owned() }
    }

    /// Whether a `serial=` from the device string selects this board: the
    /// whole serial or its tail, in either case.
    fn matches(&self, serial: &str) -> bool {
        let (have, want) = (self.serial.to_ascii_lowercase(), serial.trim().to_ascii_lowercase());
        !want.is_empty() && have.ends_with(&want)
    }
}

/// The attached LimeSDRs.
pub fn enumerate() -> Result<Vec<LimeDevice>, SdrError> {
    init_logging();
    // The list call has no length argument: ask for the count first, then
    // give it room for a few more in case one was plugged in between.
    let n = unsafe { ffi::LMS_GetDeviceList(std::ptr::null_mut()) };
    check("LMS_GetDeviceList", n)?;
    if n == 0 {
        return Ok(Vec::new());
    }
    let mut list: Vec<ffi::InfoStr> = vec![[0; 256]; n as usize + 8];
    let n = unsafe { ffi::LMS_GetDeviceList(list.as_mut_ptr()) };
    check("LMS_GetDeviceList", n)?;
    Ok(list.iter().take((n as usize).min(list.len())).map(|s| LimeDevice::parse(&cstr(s))).collect())
}

/// How to open a LimeSDR.
#[derive(Clone, Debug)]
pub struct LimeConfig {
    /// Serial number, or its tail. `None` opens the first board found.
    pub serial: Option<String>,
    /// Receive channel: 0, or 1 for the second receiver of a LimeSDR-USB.
    pub channel: usize,
    pub sample_rate: f64,
    /// The frequency to receive, before `ppm` correction.
    pub center_freq_hz: u64,
    /// Combined receive gain, dB, up to [`GAIN_MAX_DB`]. LimeSuite spreads
    /// it over the LNA, TIA and PGA.
    pub gain_db: u32,
    /// Analog low-pass filter width; `None` uses the sample rate. Clamped
    /// to what the chip's filter can do.
    pub lpf_hz: Option<f64>,
    /// Receive port by name (`LNAH`, `LNAL`, `LNAW`); `None` is the board's
    /// automatic choice where it has one (LimeSDR Mini), else `LNAL`, the
    /// port LimeSuite itself starts on.
    pub antenna: Option<String>,
    /// The radio's clock error in ppm: positive when its clock runs fast,
    /// so that carriers read low. A carrier that reads N ppm high needs
    /// `ppm = -N`. Corrects the tuning and the sample rate.
    pub ppm: f64,
    /// Run the chip's DC offset and IQ imbalance calibration after setup.
    /// It takes about a second; a failure is reported and the capture goes
    /// on uncalibrated.
    pub calibrate: bool,
}

/// One receive port as the library names it.
#[derive(Clone, Debug, PartialEq)]
struct Port {
    index: usize,
    name: String,
}

/// Where a board with one antenna connector switches from its wideband
/// port to its high-band one (LimeSuite's own rule for the LimeSDR Mini).
const HIGH_BAND_HZ: f64 = 1.7e9;

/// The port when none was named, and whether it has to be chosen again on
/// a retune:
/// - the board's own "Auto" when it has one (a LimeSDR Mini under
///   LimeSuite, which then follows the frequency by itself);
/// - else `LNAL`, which the library's own setup selects. A LimeSDR-USB has
///   one antenna connector per port, so the frequency can't choose for it;
/// - else, on a board whose `LNAL` is not connected (a LimeSDR Mini under
///   LimeSuiteNG, which has no "Auto"), `LNAW` below [`HIGH_BAND_HZ`] and
///   `LNAH` from there up, chosen again on every retune.
fn default_port(ports: &[Port], freq_hz: f64) -> Option<(&Port, bool)> {
    let named = |want: &str| ports.iter().find(|p| p.name.eq_ignore_ascii_case(want));
    if let Some(p) = named("auto").or_else(|| named("LNAL")) {
        return Some((p, false));
    }
    match (named("LNAW"), named("LNAH")) {
        (Some(wide), Some(high)) => Some((if freq_hz >= HIGH_BAND_HZ { high } else { wide }, true)),
        (wide, high) => wide.or(high).map(|p| (p, false)),
    }
}

/// What was set on the radio, for the log.
#[derive(Clone, Debug, Default)]
pub struct LimeSetup {
    pub device: String,
    pub antenna: Option<String>,
    pub lpf_hz: f64,
    pub gain_db: u32,
    pub calibrated: bool,
}

/// Loss counters, kept by `read`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Losses {
    /// Samples missing from the hardware sample counter.
    gap_samples: u64,
    /// FIFO overruns the library counted.
    overruns: u64,
    /// Packets the library counted as dropped.
    dropped_packets: u64,
}

/// Where the hardware sample counter says the stream is.
#[derive(Debug, Default)]
struct Timeline {
    /// The counter value the next block should start at.
    next: Option<u64>,
    /// After a retune: blocks that start before this are from the old
    /// frequency.
    discard_before: Option<u64>,
    max_gap: u64,
}

impl Timeline {
    /// Account for a block of `n` samples starting at counter `ts`. Returns
    /// the samples lost before it and whether the block is to be thrown
    /// away (it predates a retune).
    fn block(&mut self, ts: u64, n: u64) -> (u64, bool) {
        let lost = match self.next {
            Some(want) if ts > want && ts - want <= self.max_gap => ts - want,
            _ => 0,
        };
        self.next = Some(ts + n);
        let discard = match self.discard_before {
            Some(until) if ts < until => true,
            _ => {
                self.discard_before = None;
                false
            }
        };
        // A discarded block's gap is the retune's doing, not a loss.
        (if discard { 0 } else { lost }, discard)
    }

    /// A retune happened: drop what follows up to `in_flight` samples past
    /// the newest the library holds. That is the counter value it reports
    /// as newest (`newest`, 0 when it reports none), or the last sample
    /// read plus the `queued` ones in its FIFO, whichever is later.
    fn retuned(&mut self, newest: u64, queued: u64, in_flight: u64) {
        let read = self.next.map(|n| n + queued);
        let held = read.unwrap_or(0).max(newest);
        self.discard_before = (held > 0).then_some(held + in_flight);
    }
}

/// A single-channel RX capture from a LimeSDR.
pub struct LimeIqSource {
    dev: *mut ffi::Device,
    stream: Box<ffi::Stream>,
    channel: usize,
    sample_rate: f64,
    center_freq_hz: u64,
    ppm: f64,
    /// The ports to choose from on a retune, for a board whose port follows
    /// the frequency and that does not switch by itself; empty otherwise.
    follow_ports: Vec<Port>,
    port: Option<usize>,
    setup: LimeSetup,
    timeline: Timeline,
    losses: Losses,
    blocks: u64,
    last_check: Instant,
    warned: Losses,
}

// The device and stream handles are only used from the thread that owns the
// source; LimeSuite's own USB thread is internal to the library.
unsafe impl Send for LimeIqSource {}

/// Closes the device (and tears the stream down) unless disarmed.
struct OpenGuard {
    dev: *mut ffi::Device,
    stream: Option<*mut ffi::Stream>,
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        unsafe {
            if let Some(s) = self.stream {
                ffi::LMS_StopStream(s);
                ffi::LMS_DestroyStream(self.dev, s);
            }
            ffi::LMS_Close(self.dev);
        }
    }
}

/// Open the board `serial` selects, without configuring it.
fn open_device(serial: Option<&str>) -> Result<(*mut ffi::Device, LimeDevice), SdrError> {
    let found = enumerate()?;
    let pick = match serial {
        Some(sn) => found.iter().find(|d| d.matches(sn)).ok_or_else(|| {
            SdrError::Device(format!(
                "no LimeSDR with serial {sn} ({} connected{})",
                found.len(),
                found.iter().map(|d| format!(", {}", d.serial)).collect::<String>()
            ))
        })?,
        None => found.first().ok_or_else(|| SdrError::Device("no LimeSDR connected".into()))?,
    };
    let info = std::ffi::CString::new(pick.info.as_str())
        .map_err(|_| SdrError::Device("LimeSDR device string has a NUL".into()))?;
    let mut dev: *mut ffi::Device = std::ptr::null_mut();
    let ret = unsafe { ffi::LMS_Open(&mut dev, info.as_ptr(), std::ptr::null_mut()) };
    if ret < 0 || dev.is_null() {
        let why = last_error();
        return Err(SdrError::Device(format!(
            "LMS_Open {}: {} (is it in use?)",
            pick.name,
            if why.is_empty() { "failed" } else { &why }
        )));
    }
    Ok((dev, pick.clone()))
}

fn range(what: &str, ret: c_int, r: ffi::Range) -> Result<(f64, f64), SdrError> {
    check(what, ret)?;
    Ok((r.min, r.max))
}

/// The sample rates the board `serial` selects can do, `(min, max)` Hz.
pub fn device_rate_range(serial: Option<&str>) -> Result<(f64, f64), SdrError> {
    let (dev, _) = open_device(serial)?;
    let _guard = OpenGuard { dev, stream: None };
    let mut r = ffi::Range::default();
    let ret = unsafe { ffi::LMS_GetSampleRateRange(dev, ffi::LMS_CH_RX, &mut r) };
    range("LMS_GetSampleRateRange", ret, r)
}

fn ports(dev: *mut ffi::Device, channel: usize) -> Result<Vec<Port>, SdrError> {
    let n = unsafe { ffi::LMS_GetAntennaList(dev, ffi::LMS_CH_RX, channel, std::ptr::null_mut()) };
    check("LMS_GetAntennaList", n)?;
    let mut names: Vec<ffi::Name> = vec![[0; ffi::NAME_LEN]; n as usize];
    let n = unsafe { ffi::LMS_GetAntennaList(dev, ffi::LMS_CH_RX, channel, names.as_mut_ptr()) };
    check("LMS_GetAntennaList", n)?;
    Ok(names
        .iter()
        .take(n as usize)
        .enumerate()
        .map(|(index, name)| Port { index, name: cstr(name) })
        .collect())
}

impl LimeIqSource {
    /// Open (optionally by serial), configure, tune, calibrate and start
    /// streaming.
    pub fn open(cfg: &LimeConfig) -> Result<Self, SdrError> {
        if !cfg.sample_rate.is_finite() || cfg.sample_rate <= 0.0 {
            return Err(SdrError::Config(format!("limesdr sample rate {} is not a rate", cfg.sample_rate)));
        }
        if cfg.gain_db > GAIN_MAX_DB {
            return Err(SdrError::Config(format!("limesdr gain {} dB is out of range (0..{GAIN_MAX_DB})", cfg.gain_db)));
        }
        crate::check_ppm("limesdr", cfg.ppm)?;
        let (dev, which) = open_device(cfg.serial.as_deref())?;
        let rx = ffi::LMS_CH_RX;
        let ch = cfg.channel;
        // Declared before the guard, so that on an error the guard tears the
        // stream down while this allocation is still alive.
        let mut stream = Box::new(ffi::Stream {
            handle: 0,
            is_tx: false,
            channel: ch as u32,
            fifo_size: fifo_samples(cfg.sample_rate),
            throughput_vs_latency: 0.5,
            data_fmt: ffi::LMS_FMT_F32,
            link_fmt: ffi::LMS_LINK_FMT_DEFAULT,
        });
        let mut guard = OpenGuard { dev, stream: None };

        check("LMS_Init", unsafe { ffi::LMS_Init(dev) })?;
        let channels = unsafe { ffi::LMS_GetNumChannels(dev, rx) };
        check("LMS_GetNumChannels", channels)?;
        if ch >= channels as usize {
            return Err(SdrError::Config(format!("{} has {channels} receive channel(s); channel {ch} is not one", which.name)));
        }
        check("LMS_EnableChannel", unsafe { ffi::LMS_EnableChannel(dev, rx, ch, true) })?;

        let mut r = ffi::Range::default();
        let ret = unsafe { ffi::LMS_GetLOFrequencyRange(dev, rx, &mut r) };
        let (fmin, fmax) = range("LMS_GetLOFrequencyRange", ret, r)?;
        let tuned = crate::clock_corrected(cfg.center_freq_hz as f64, cfg.ppm).round();
        if !(fmin..=fmax).contains(&tuned) {
            return Err(SdrError::Config(format!(
                "{} tunes {:.3} MHz .. {:.1} MHz; {} Hz is outside",
                which.name,
                fmin / 1e6,
                fmax / 1e6,
                cfg.center_freq_hz
            )));
        }
        let ret = unsafe { ffi::LMS_GetSampleRateRange(dev, rx, &mut r) };
        let (rmin, rmax) = range("LMS_GetSampleRateRange", ret, r)?;
        let rate = crate::clock_corrected(cfg.sample_rate, cfg.ppm);
        if !(rmin..=rmax).contains(&rate) {
            return Err(SdrError::Config(format!(
                "{} samples at {:.0} kS/s .. {:.2} MS/s; {} S/s is outside",
                which.name,
                rmin / 1e3,
                rmax / 1e6,
                cfg.sample_rate
            )));
        }

        check("LMS_SetLOFrequency", unsafe { ffi::LMS_SetLOFrequency(dev, rx, ch, tuned) })?;

        // The receive port: the one named, else the board's default.
        let all_ports = ports(dev, ch)?;
        let mut follow_ports = Vec::new();
        let port = match &cfg.antenna {
            Some(name) => Some(all_ports.iter().find(|p| p.name.eq_ignore_ascii_case(name)).cloned().ok_or_else(
                || {
                    SdrError::Config(format!(
                        "{} has no antenna port {name} (it has {})",
                        which.name,
                        all_ports.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")
                    ))
                },
            )?),
            None => {
                let pick = default_port(&all_ports, tuned).map(|(p, follows)| (p.clone(), follows));
                follow_ports = if pick.as_ref().is_some_and(|(_, follows)| *follows) { all_ports } else { Vec::new() };
                pick.map(|(p, _)| p)
            }
        };
        if let Some(p) = &port {
            check("LMS_SetAntenna", unsafe { ffi::LMS_SetAntenna(dev, rx, ch, p.index) })?;
        }

        // Oversampling 0: the board's own choice for the rate.
        check("LMS_SetSampleRate", unsafe { ffi::LMS_SetSampleRate(dev, rate, 0) })?;
        let (mut host, mut rf) = (0.0f64, 0.0f64);
        check("LMS_GetSampleRate", unsafe { ffi::LMS_GetSampleRate(dev, rx, ch, &mut host, &mut rf) })?;
        if (host - rate).abs() > rate * 1e-6 {
            return Err(SdrError::Config(format!(
                "{} can't sample at {} S/s (nearest {host:.1} S/s)",
                which.name, cfg.sample_rate
            )));
        }

        let ret = unsafe { ffi::LMS_GetLPFBWRange(dev, rx, &mut r) };
        let (lmin, lmax) = range("LMS_GetLPFBWRange", ret, r)?;
        let lpf = cfg.lpf_hz.unwrap_or(cfg.sample_rate).clamp(lmin, lmax);
        check("LMS_SetLPFBW", unsafe { ffi::LMS_SetLPFBW(dev, rx, ch, lpf) })?;
        check("LMS_SetGaindB", unsafe { ffi::LMS_SetGaindB(dev, rx, ch, cfg.gain_db) })?;

        // Calibration is worth having, not worth failing the capture for:
        // LimeSuite has logged why when it fails.
        let calibrated = cfg.calibrate
            && unsafe { ffi::LMS_Calibrate(dev, rx, ch, lpf.max(CAL_MIN_BW_HZ), 0) } >= 0;
        if cfg.calibrate && !calibrated {
            last_error();
        }

        check("LMS_SetupStream", unsafe { ffi::LMS_SetupStream(dev, &mut *stream) })?;
        guard.stream = Some(&mut *stream);
        check("LMS_StartStream", unsafe { ffi::LMS_StartStream(&mut *stream) })?;
        std::mem::forget(guard);

        Ok(Self {
            dev,
            stream,
            channel: ch,
            sample_rate: cfg.sample_rate,
            center_freq_hz: cfg.center_freq_hz,
            ppm: cfg.ppm,
            follow_ports,
            port: port.as_ref().map(|p| p.index),
            setup: LimeSetup {
                device: format!("{} {}", which.name, which.serial).trim().to_owned(),
                antenna: port.map(|p| p.name),
                lpf_hz: lpf,
                gain_db: cfg.gain_db,
                calibrated,
            },
            timeline: Timeline { max_gap: (cfg.sample_rate * MAX_GAP_S) as u64, ..Timeline::default() },
            losses: Losses::default(),
            blocks: 0,
            last_check: Instant::now(),
            warned: Losses::default(),
        })
    }

    /// What `open` set on the radio.
    pub fn setup(&self) -> &LimeSetup {
        &self.setup
    }

    /// Add the library's "since the last call" counters to the totals.
    fn poll_status(&mut self) {
        let mut st = ffi::StreamStatus::default();
        if unsafe { ffi::LMS_GetStreamStatus(&mut *self.stream, &mut st) } >= 0 {
            self.losses.overruns += st.overrun as u64;
            self.losses.dropped_packets += st.dropped_packets as u64;
        }
    }

    /// One `LMS_RecvStream`, waiting up to `timeout_ms`. Returns the number
    /// of samples and the hardware counter of the first.
    fn recv(&mut self, buf: &mut [Complex<f32>], timeout_ms: u32) -> Result<(usize, u64), SdrError> {
        let mut meta = ffi::StreamMeta::default();
        // `Complex<f32>` is two `f32`s, the layout LMS_FMT_F32 writes.
        let n = unsafe {
            ffi::LMS_RecvStream(&mut *self.stream, buf.as_mut_ptr() as *mut c_void, buf.len(), &mut meta, timeout_ms)
        };
        check("LMS_RecvStream", n)?;
        Ok((n as usize, meta.timestamp))
    }
}

/// The library's FIFO, in samples: half a second of the stream, within
/// bounds that keep slow rates responsive and fast ones affordable (the
/// FIFO holds 4 bytes a sample).
fn fifo_samples(rate: f64) -> u32 {
    ((rate * 0.5) as u32).clamp(1 << 18, 1 << 23)
}

/// The most samples one `read` asks the library for: about 50 ms, so a
/// reader with a large buffer is not held until it fills at a slow rate.
fn read_chunk(rate: f64) -> usize {
    ((rate * 0.05) as usize).clamp(4096, 1 << 20)
}

/// The stream-health warning, when a loss counter grew since `last`.
fn new_losses(last: Losses, now: Losses, blocks: u64) -> Option<String> {
    if now == last {
        return None;
    }
    Some(format!(
        "limesdr stream WARNING: lost_samples={}, fifo_overruns={}, dropped_packets={} over {blocks} reads \
         (new: +{}, +{}, +{})",
        now.gap_samples,
        now.overruns,
        now.dropped_packets,
        now.gap_samples.saturating_sub(last.gap_samples),
        now.overruns.saturating_sub(last.overruns),
        now.dropped_packets.saturating_sub(last.dropped_packets)
    ))
}

fn health(l: &Losses, blocks: u64) -> StreamHealth {
    StreamHealth {
        dropped_samples: l.gap_samples,
        overruns: l.overruns + l.dropped_packets,
        detail: Some(format!(
            "limesdr reads={blocks}, lost_samples={}, fifo_overruns={}, dropped_packets={}",
            l.gap_samples, l.overruns, l.dropped_packets
        )),
    }
}

impl Drop for LimeIqSource {
    fn drop(&mut self) {
        unsafe {
            ffi::LMS_StopStream(&mut *self.stream);
            ffi::LMS_DestroyStream(self.dev, &mut *self.stream);
            ffi::LMS_EnableChannel(self.dev, ffi::LMS_CH_RX, self.channel, false);
            ffi::LMS_Close(self.dev);
        }
    }
}

impl IqSource for LimeIqSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn center_freq_hz(&self) -> u64 {
        self.center_freq_hz
    }

    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        let tuned = crate::clock_corrected(center_hz as f64, self.ppm).round();
        // Losses up to here are real: count them before the retune's own
        // status call clears the library's counters.
        self.poll_status();
        check("LMS_SetLOFrequency", unsafe {
            ffi::LMS_SetLOFrequency(self.dev, ffi::LMS_CH_RX, self.channel, tuned)
        })?;
        // The radio has moved. Samples from before must not pass as the new
        // frequency's: `read` drops every block that starts before the
        // newest sample the library holds now, plus what may still be on its
        // way. (The PLL's settling is the caller's to allow.) The FIFO may
        // have overflowed while the retune ran; that is not a loss, so the
        // counters this status call returns are dropped with it.
        let mut st = ffi::StreamStatus::default();
        unsafe { ffi::LMS_GetStreamStatus(&mut *self.stream, &mut st) };
        self.timeline.retuned(st.timestamp, st.fifo_filled_count as u64, (self.sample_rate * RETUNE_IN_FLIGHT_S) as u64);
        self.center_freq_hz = center_hz;
        // Last, the port, on a board where it follows the frequency: a
        // failure here is reported with the rest of the retune in place.
        if let Some((p, _)) = default_port(&self.follow_ports, tuned) {
            if self.port != Some(p.index) {
                let (index, name) = (p.index, p.name.clone());
                check("LMS_SetAntenna", unsafe { ffi::LMS_SetAntenna(self.dev, ffi::LMS_CH_RX, self.channel, index) })?;
                self.port = Some(index);
                self.setup.antenna = Some(name);
            }
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        // Stream-health watchdog, once a second: warn only when samples were
        // lost since the last check, silent when healthy.
        if self.last_check.elapsed() >= HEALTH_POLL {
            self.last_check = Instant::now();
            self.poll_status();
            if let Some(msg) = new_losses(self.warned, self.losses, self.blocks) {
                eprintln!("{msg}");
            }
            self.warned = self.losses;
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let want = buf.len().min(read_chunk(self.sample_rate));
        let deadline = Instant::now() + Duration::from_millis(READ_TIMEOUT_MS as u64);
        loop {
            let (n, ts) = self.recv(&mut buf[..want], READ_TIMEOUT_MS)?;
            if n == 0 {
                return Err(SdrError::Device("no samples from device for 2 s".into()));
            }
            let (lost, discard) = self.timeline.block(ts, n as u64);
            if discard {
                if Instant::now() >= deadline {
                    return Err(SdrError::Device("no samples from device for 2 s after a retune".into()));
                }
                continue;
            }
            self.losses.gap_samples += lost;
            self.blocks += 1;
            return Ok(n);
        }
    }

    /// Samples missing from the hardware sample counter, and the library's
    /// FIFO overruns and dropped packets (events, counted as overruns).
    fn stream_health(&self) -> Option<StreamHealth> {
        Some(health(&self.losses, self.blocks))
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
    fn opening_without_a_board_says_so() {
        if !enumerate().unwrap().is_empty() {
            return; // a real board is attached; leave it alone
        }
        let e = device_rate_range(None).unwrap_err().to_string();
        assert!(e.contains("no LimeSDR connected"), "{e}");
    }

    #[test]
    fn device_strings_give_name_and_serial() {
        let d = LimeDevice::parse("LimeSDR Mini, media=USB 3.0, module=FT601, addr=24607:1027, serial=1D3AC940C7E517");
        assert_eq!((d.name.as_str(), d.serial.as_str()), ("LimeSDR Mini", "1D3AC940C7E517"));
        assert!(d.matches("1D3AC940C7E517") && d.matches("c7e517"));
        assert!(!d.matches("1D3AC940C7E518") && !d.matches(""));
        let d = LimeDevice::parse("LimeSDR-USB, media=USB 3.0, module=FX3, addr=1d50:6108, serial=0009060B00471B22");
        assert_eq!((d.name.as_str(), d.serial.as_str()), ("LimeSDR-USB", "0009060B00471B22"));
        assert_eq!(LimeDevice::parse("odd").serial, "");
    }

    #[test]
    fn the_default_port_is_the_boards_own_choice_or_lnal() {
        let ports = |names: &[&str]| -> Vec<Port> {
            names.iter().enumerate().map(|(index, n)| Port { index, name: n.to_string() }).collect()
        };
        let pick = |p: &[Port], f: f64| default_port(p, f).map(|(p, follows)| (p.index, follows));
        // LimeSuite's lists for a LimeSDR-USB and a LimeSDR Mini.
        let usb = ports(&["NONE", "LNAH", "LNAL", "LNAW", "LB1", "LB2"]);
        assert_eq!(pick(&usb, 131e6), Some((2, false)));
        assert_eq!(pick(&usb, 2.4e9), Some((2, false)), "its antenna is on one connector");
        let mini = ports(&["NONE", "LNAH", "LNAL_NC", "LNAW", "Auto"]);
        assert_eq!(pick(&mini, 1e9), Some((4, false)));
        // LimeSuiteNG's lists: a Mini has no "Auto", so the port follows
        // the frequency here; a LimeNET-Micro and an XTRX have LNAL.
        let mini_ng = ports(&["NONE", "LNAH", "LNAL_NC", "LNAW"]);
        assert_eq!(pick(&mini_ng, 131e6), Some((3, true)));
        assert_eq!(pick(&mini_ng, 2.4e9), Some((1, true)));
        assert_eq!(pick(&ports(&["NONE", "LNAH", "LNAL", "LNAW_NC"]), 2.4e9), Some((2, false)));
        assert_eq!(pick(&ports(&["None", "LNAH", "LNAL", "LNAW", "LB1", "LB2"]), 1e9), Some((2, false)));
        assert_eq!(pick(&ports(&["NONE"]), 1e9), None);
    }

    #[test]
    fn a_jump_in_the_sample_counter_is_an_exact_loss() {
        let mut t = Timeline { max_gap: 1_000_000, ..Timeline::default() };
        assert_eq!(t.block(5_000, 1_000), (0, false), "the first block sets the origin");
        assert_eq!(t.block(6_000, 1_000), (0, false));
        assert_eq!(t.block(9_000, 1_000), (2_000, false), "two blocks went missing");
        assert_eq!(t.block(10_000, 1_000), (0, false));
        // A counter that restarts or leaps is not a loss.
        assert_eq!(t.block(0, 1_000), (0, false));
        assert_eq!(t.block(50_000_000, 1_000), (0, false));
    }

    #[test]
    fn a_retune_drops_what_was_in_flight_and_counts_no_loss() {
        let mut t = Timeline { max_gap: 1_000_000, ..Timeline::default() };
        t.block(0, 1_000);
        t.retuned(0, 0, 2_500);
        // The FIFO overflowed during the retune: a gap, then old samples.
        assert_eq!(t.block(1_500, 1_000), (0, true));
        assert_eq!(t.block(2_500, 1_000), (0, true));
        assert_eq!(t.block(3_500, 1_000), (0, false), "past the in-flight window");
        assert_eq!(t.block(5_500, 1_000), (1_000, false), "losses count again");
        // What the library still holds is dropped too: by its own count of
        // the newest sample, or by the size of its queue.
        let mut t = Timeline { max_gap: 1_000_000, ..Timeline::default() };
        t.block(0, 1_000);
        t.retuned(9_000, 0, 500);
        assert_eq!(t.block(8_600, 1_000), (0, true));
        assert_eq!(t.block(9_600, 1_000), (0, false));
        let mut t = Timeline { max_gap: 1_000_000, ..Timeline::default() };
        t.block(0, 1_000);
        t.retuned(0, 4_000, 500);
        assert_eq!(t.block(5_000, 1_000), (0, true));
        assert_eq!(t.block(6_000, 1_000), (0, false));
        // Before any block was seen there is nothing to measure from.
        let mut t = Timeline::default();
        t.retuned(0, 0, 2_500);
        assert_eq!(t.block(0, 1_000), (0, false));
    }

    #[test]
    fn a_loss_warns_once_not_forever() {
        let none = Losses::default();
        assert_eq!(new_losses(none, none, 10), None);
        let some = Losses { gap_samples: 4_080, overruns: 1, dropped_packets: 0 };
        let w = new_losses(none, some, 200).expect("new losses warn");
        assert!(w.contains("lost_samples=4080") && w.contains("(new: +4080, +1, +0)"), "{w}");
        assert_eq!(new_losses(some, some, 300), None);
    }

    #[test]
    fn health_reports_lost_samples_and_overrun_events() {
        let h = health(&Losses { gap_samples: 4_080, overruns: 2, dropped_packets: 3 }, 200);
        assert_eq!((h.dropped_samples, h.overruns), (4_080, 5));
        let d = h.detail.unwrap();
        assert!(d.contains("reads=200") && d.contains("fifo_overruns=2") && d.contains("dropped_packets=3"), "{d}");
    }

    #[test]
    fn buffers_scale_with_the_rate_within_bounds() {
        assert_eq!(fifo_samples(100e3), 1 << 18);
        assert_eq!(fifo_samples(10e6), 5_000_000);
        assert_eq!(fifo_samples(61.44e6), 1 << 23);
        assert_eq!(read_chunk(100e3), 5_000);
        assert_eq!(read_chunk(48e3), 4096);
        assert_eq!(read_chunk(20e6), 1_000_000);
    }

    #[test]
    fn the_ffi_structs_match_the_header_layout() {
        // lime/LimeSuite.h on a 64-bit target.
        assert_eq!(std::mem::size_of::<ffi::StreamMeta>(), 16);
        assert_eq!(std::mem::size_of::<ffi::Stream>(), 32);
        assert_eq!(std::mem::size_of::<ffi::StreamStatus>(), 48);
        assert_eq!(std::mem::size_of::<Complex<f32>>(), 8);
    }
}
