//! Native USRP capture via UHD's C interface (UHD is GPL-3.0-or-later,
//! linked dynamically; the FFI declarations below are transcribed from
//! uhd/usrp/usrp.h and uhd/types/*.h).
//!
//! Direct FFI, so a USRP (B200/B210 and minis, N2xx, X3xx, E3xx, anything
//! UHD opens) works without SoapySDR and SoapyUHD. What this gives a
//! long-running station that the SoapySDR route does not:
//! - **Overflow counts.** UHD marks a receive call that lost samples (its
//!   console `O`); each one is counted. Those, and blocks this side drops
//!   because the decoder fell behind, reach the radio stats through
//!   [`crate::IqSource::stream_health`] and a warning when they grow.
//! - **A wrong sample rate is refused.** A USRP divides its master clock by
//!   a whole number, and UHD quietly runs at the nearest rate it can do;
//!   decoding at a rate the radio is not running at fails with no error, so
//!   the open says which rate the radio offered instead.
//!
//! UHD blocks in `recv` (delivering `Complex<f32>` as it is), so a reader
//! thread calls it and feeds [`crate::IqSource::read`].

use crate::reader::{Reader, ReaderStats};
use crate::{IqSource, SdrError, StreamHealth};
use num_complex::Complex;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::Ordering;

mod ffi {
    use std::os::raw::{c_char, c_int, c_void};

    pub enum Usrp {}
    pub enum RxStreamer {}
    pub enum RxMetadata {}
    pub enum StringVector {}
    pub enum SubdevSpec {}

    #[repr(C)]
    pub struct StreamArgs {
        pub cpu_format: *mut c_char,
        pub otw_format: *mut c_char,
        pub args: *mut c_char,
        pub channel_list: *mut usize,
        pub n_channels: c_int,
    }

    #[repr(C)]
    pub struct StreamCmd {
        pub stream_mode: c_int,
        pub num_samps: usize,
        pub stream_now: bool,
        pub time_spec_full_secs: i64,
        pub time_spec_frac_secs: f64,
    }

    #[repr(C)]
    pub struct TuneRequest {
        pub target_freq: f64,
        pub rf_freq_policy: c_int,
        pub rf_freq: f64,
        pub dsp_freq_policy: c_int,
        pub dsp_freq: f64,
        pub args: *mut c_char,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct TuneResult {
        pub clipped_rf_freq: f64,
        pub target_rf_freq: f64,
        pub actual_rf_freq: f64,
        pub target_dsp_freq: f64,
        pub actual_dsp_freq: f64,
    }

    /// `uhd_stream_mode_t` ('a', 'o').
    pub const STREAM_MODE_START_CONTINUOUS: c_int = 97;
    pub const STREAM_MODE_STOP_CONTINUOUS: c_int = 111;
    /// `uhd_tune_request_policy_t`: let UHD place the LO and the DSP shift.
    pub const TUNE_POLICY_AUTO: c_int = 65;
    /// `uhd_rx_metadata_error_code_t`.
    pub const RX_ERROR_NONE: c_int = 0x0;
    pub const RX_ERROR_TIMEOUT: c_int = 0x1;
    pub const RX_ERROR_OVERFLOW: c_int = 0x8;
    pub const RX_ERROR_ALIGNMENT: c_int = 0xC;
    pub const RX_ERROR_BAD_PACKET: c_int = 0xF;

    extern "C" {
        pub fn uhd_get_version_string(version_out: *mut c_char, buffer_len: usize) -> c_int;
        pub fn uhd_get_last_error(error_out: *mut c_char, strbuffer_len: usize) -> c_int;
        pub fn uhd_string_vector_make(h: *mut *mut StringVector) -> c_int;
        pub fn uhd_string_vector_free(h: *mut *mut StringVector) -> c_int;
        pub fn uhd_string_vector_size(h: *mut StringVector, size_out: *mut usize) -> c_int;
        pub fn uhd_string_vector_at(h: *mut StringVector, index: usize, value_out: *mut c_char, len: usize) -> c_int;
        pub fn uhd_usrp_find(args: *const c_char, strings_out: *mut *mut StringVector) -> c_int;
        pub fn uhd_usrp_make(h: *mut *mut Usrp, args: *const c_char) -> c_int;
        pub fn uhd_usrp_free(h: *mut *mut Usrp) -> c_int;
        pub fn uhd_usrp_get_mboard_name(h: *mut Usrp, mboard: usize, name_out: *mut c_char, len: usize) -> c_int;
        pub fn uhd_usrp_set_clock_source(h: *mut Usrp, clock_source: *const c_char, mboard: usize) -> c_int;
        pub fn uhd_subdev_spec_make(h: *mut *mut SubdevSpec, markup: *const c_char) -> c_int;
        pub fn uhd_subdev_spec_free(h: *mut *mut SubdevSpec) -> c_int;
        pub fn uhd_usrp_set_rx_subdev_spec(h: *mut Usrp, subdev_spec: *mut SubdevSpec, mboard: usize) -> c_int;
        pub fn uhd_usrp_set_rx_rate(h: *mut Usrp, rate: f64, chan: usize) -> c_int;
        pub fn uhd_usrp_get_rx_rate(h: *mut Usrp, chan: usize, rate_out: *mut f64) -> c_int;
        pub fn uhd_usrp_set_rx_freq(
            h: *mut Usrp,
            tune_request: *mut TuneRequest,
            chan: usize,
            tune_result: *mut TuneResult,
        ) -> c_int;
        pub fn uhd_usrp_get_rx_freq(h: *mut Usrp, chan: usize, freq_out: *mut f64) -> c_int;
        pub fn uhd_usrp_set_rx_gain(h: *mut Usrp, gain: f64, chan: usize, gain_name: *const c_char) -> c_int;
        pub fn uhd_usrp_set_normalized_rx_gain(h: *mut Usrp, gain: f64, chan: usize) -> c_int;
        pub fn uhd_usrp_get_rx_gain(h: *mut Usrp, chan: usize, gain_name: *const c_char, gain_out: *mut f64) -> c_int;
        pub fn uhd_usrp_set_rx_agc(h: *mut Usrp, enable: bool, chan: usize) -> c_int;
        pub fn uhd_usrp_set_rx_antenna(h: *mut Usrp, ant: *const c_char, chan: usize) -> c_int;
        pub fn uhd_usrp_get_rx_antenna(h: *mut Usrp, chan: usize, ant_out: *mut c_char, len: usize) -> c_int;
        pub fn uhd_usrp_set_rx_bandwidth(h: *mut Usrp, bandwidth: f64, chan: usize) -> c_int;
        pub fn uhd_usrp_get_rx_stream(h: *mut Usrp, stream_args: *mut StreamArgs, h_out: *mut RxStreamer) -> c_int;
        pub fn uhd_rx_streamer_make(h: *mut *mut RxStreamer) -> c_int;
        pub fn uhd_rx_streamer_free(h: *mut *mut RxStreamer) -> c_int;
        pub fn uhd_rx_streamer_max_num_samps(h: *mut RxStreamer, max_num_samps_out: *mut usize) -> c_int;
        pub fn uhd_rx_streamer_recv(
            h: *mut RxStreamer,
            buffs: *mut *mut c_void,
            samps_per_buff: usize,
            md: *mut *mut RxMetadata,
            timeout: f64,
            one_packet: bool,
            items_recvd: *mut usize,
        ) -> c_int;
        pub fn uhd_rx_streamer_issue_stream_cmd(h: *mut RxStreamer, stream_cmd: *const StreamCmd) -> c_int;
        pub fn uhd_rx_metadata_make(handle: *mut *mut RxMetadata) -> c_int;
        pub fn uhd_rx_metadata_free(handle: *mut *mut RxMetadata) -> c_int;
        pub fn uhd_rx_metadata_error_code(h: *mut RxMetadata, error_code_out: *mut c_int) -> c_int;
    }
}

/// How long one `recv` waits, so the reader thread sees a stop.
const RECV_TIMEOUT_S: f64 = 0.5;
/// What a retune may leave carrying the old frequency, as a time: the
/// packets in the radio, on the wire and in the host's socket buffer. UHD
/// does not say how many, so this is an allowance, not a bound.
const IN_FLIGHT_S: f64 = 0.05;

fn c(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}

/// A string a UHD getter writes into a caller's buffer.
fn string_from(get: impl FnOnce(*mut c_char, usize) -> c_int) -> Option<String> {
    let mut buf = vec![0 as c_char; 512];
    (get(buf.as_mut_ptr(), buf.len()) == 0)
        .then(|| unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned())
}

fn last_error() -> String {
    string_from(|p, n| unsafe { ffi::uhd_get_last_error(p, n) })
        .map(|s| s.trim().replace('\n', " "))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown error".into())
}

fn check(what: &str, ret: c_int) -> Result<(), SdrError> {
    if ret == 0 { Ok(()) } else { Err(SdrError::Device(format!("usrp {what}: {} ({ret})", last_error()))) }
}

/// UHD's version (linkage smoke test; works without hardware).
pub fn lib_version() -> String {
    string_from(|p, n| unsafe { ffi::uhd_get_version_string(p, n) }).unwrap_or_default()
}

/// The USRPs UHD finds for `args` (empty for all): one device-argument
/// string each, e.g. `type=b200,serial=31A6F9B,product=B200mini`. This
/// searches USB and broadcasts on the network, so it takes a moment.
pub fn enumerate(args: &str) -> Result<Vec<String>, SdrError> {
    let mut list: *mut ffi::StringVector = std::ptr::null_mut();
    check("string_vector_make", unsafe { ffi::uhd_string_vector_make(&mut list) })?;
    let ret = unsafe { ffi::uhd_usrp_find(c(args).as_ptr(), &mut list) };
    let mut found = Vec::new();
    if ret == 0 {
        let mut n = 0usize;
        unsafe { ffi::uhd_string_vector_size(list, &mut n) };
        for k in 0..n {
            if let Some(s) = string_from(|p, len| unsafe { ffi::uhd_string_vector_at(list, k, p, len) }) {
                found.push(s);
            }
        }
    }
    let why = (ret != 0).then(last_error);
    unsafe { ffi::uhd_string_vector_free(&mut list) };
    match why {
        Some(e) => Err(SdrError::Device(format!("uhd_usrp_find: {e}"))),
        None => Ok(found),
    }
}

/// How to open a USRP.
#[derive(Clone, Debug, Default)]
pub struct UsrpConfig {
    /// UHD device arguments (`type=b200`, `serial=...`, `addr=192.168.10.2`,
    /// `master_clock_rate=...`); empty takes the first USRP found.
    pub device_args: String,
    pub sample_rate: f64,
    /// The frequency to receive, before `ppm` correction.
    pub center_freq_hz: u64,
    /// Overall gain in dB. `None` uses automatic gain control where the
    /// radio has it (B2xx, E3xx), else 60% of its gain range.
    pub gain_db: Option<f64>,
    /// Named gain stages in dB (e.g. `PGA`), set after the overall gain.
    pub gain_elements: Vec<(String, f64)>,
    /// RX antenna port (`RX2`, `TX/RX`); `None` keeps the radio's default.
    pub antenna: Option<String>,
    /// Analog filter width; `None` keeps the radio's default.
    pub bandwidth_hz: Option<f64>,
    /// Reference clock: `internal`, `external` or `gpsdo`.
    pub clock_source: Option<String>,
    /// RX front end selection (`A:0`, `A:A`), for a radio with several.
    pub subdev: Option<String>,
    /// The radio's clock error in ppm: positive when its clock runs fast, so
    /// that carriers read low. Corrects the tuning.
    pub ppm: f64,
}

/// Samples asked of each `recv`: about 20 ms.
fn block_samples(rate: f64) -> usize {
    ((rate / 50.0) as usize).clamp(4096, 1 << 18)
}

/// Whether the rate a USRP settled on is the one asked for (to 1 Hz: UHD
/// reports rates it rounds through floating point).
fn rate_matches(asked: f64, actual: f64) -> bool {
    (asked - actual).abs() <= 1.0
}

/// What the reader thread does about a `recv` that reported `code`.
#[derive(Debug, PartialEq, Eq)]
enum RxEvent {
    Good,
    /// Nothing arrived in time: look for a stop request and try again.
    Idle,
    /// Samples were lost; the stream goes on.
    Overrun,
    Fatal,
}

fn classify(code: c_int) -> RxEvent {
    match code {
        ffi::RX_ERROR_NONE => RxEvent::Good,
        ffi::RX_ERROR_TIMEOUT => RxEvent::Idle,
        ffi::RX_ERROR_OVERFLOW | ffi::RX_ERROR_ALIGNMENT | ffi::RX_ERROR_BAD_PACKET => RxEvent::Overrun,
        _ => RxEvent::Fatal,
    }
}

/// The streamer and its metadata object, for the reader thread.
struct RxPtrs {
    streamer: *mut ffi::RxStreamer,
    md: *mut ffi::RxMetadata,
}
// UHD allows one thread in recv while another makes control calls.
unsafe impl Send for RxPtrs {}

impl Drop for RxPtrs {
    fn drop(&mut self) {
        // The metadata object is the reader thread's alone; the streamer is
        // freed by the source, once the thread is gone.
        unsafe { ffi::uhd_rx_metadata_free(&mut self.md) };
    }
}

/// A single-channel RX capture from a USRP.
pub struct UsrpIqSource {
    usrp: *mut ffi::Usrp,
    streamer: *mut ffi::RxStreamer,
    reader: Reader,
    sample_rate: f64,
    center_freq_hz: u64,
    ppm: f64,
    /// What was opened and how it was set up, for the log.
    pub summary: String,
}

// The handles are used by the owning thread (`retune`, teardown in Drop) and
// the streamer by the reader thread, which UHD allows.
unsafe impl Send for UsrpIqSource {}

fn tune(usrp: *mut ffi::Usrp, center_hz: u64, ppm: f64) -> Result<f64, SdrError> {
    let target = crate::clock_corrected(center_hz as f64, ppm);
    let args = c("");
    let mut req = ffi::TuneRequest {
        target_freq: target,
        rf_freq_policy: ffi::TUNE_POLICY_AUTO,
        rf_freq: 0.0,
        dsp_freq_policy: ffi::TUNE_POLICY_AUTO,
        dsp_freq: 0.0,
        args: args.as_ptr() as *mut c_char,
    };
    let mut res = ffi::TuneResult::default();
    check("set_rx_freq", unsafe { ffi::uhd_usrp_set_rx_freq(usrp, &mut req, 0, &mut res) })?;
    // UHD clips a frequency the front end can't reach rather than refuse it:
    // ask where the radio ended up (the LO less the DSP shift, by UHD's sign).
    let mut got = res.actual_rf_freq - res.actual_dsp_freq;
    check("get_rx_freq", unsafe { ffi::uhd_usrp_get_rx_freq(usrp, 0, &mut got) })?;
    if (got - target).abs() > 1_000.0 {
        return Err(SdrError::Config(format!(
            "usrp can't tune {center_hz} Hz: this front end got {:.6} MHz",
            got / 1e6
        )));
    }
    Ok(got)
}

impl UsrpIqSource {
    /// Open (the first USRP matching the device arguments), configure, tune
    /// and start streaming.
    pub fn open(cfg: &UsrpConfig) -> Result<Self, SdrError> {
        if !cfg.sample_rate.is_finite() || cfg.sample_rate <= 0.0 {
            return Err(SdrError::Config(format!("usrp sample rate {} is not a rate", cfg.sample_rate)));
        }
        crate::check_ppm("usrp", cfg.ppm)?;
        let mut usrp: *mut ffi::Usrp = std::ptr::null_mut();
        if unsafe { ffi::uhd_usrp_make(&mut usrp, c(&cfg.device_args).as_ptr()) } != 0 || usrp.is_null() {
            return Err(SdrError::Device(format!(
                "could not open a USRP{}: {} (is it connected, and are UHD's FPGA images installed? uhd_find_devices lists what UHD sees)",
                if cfg.device_args.is_empty() { String::new() } else { format!(" for {}", cfg.device_args) },
                last_error()
            )));
        }
        let mut guard = Guard { usrp, streamer: std::ptr::null_mut() };

        if let Some(src) = &cfg.clock_source {
            check("set_clock_source", unsafe { ffi::uhd_usrp_set_clock_source(usrp, c(src).as_ptr(), 0) })?;
        }
        if let Some(spec) = &cfg.subdev {
            let mut h: *mut ffi::SubdevSpec = std::ptr::null_mut();
            check("subdev_spec", unsafe { ffi::uhd_subdev_spec_make(&mut h, c(spec).as_ptr()) })?;
            let ret = unsafe { ffi::uhd_usrp_set_rx_subdev_spec(usrp, h, 0) };
            let why = (ret != 0).then(last_error);
            unsafe { ffi::uhd_subdev_spec_free(&mut h) };
            if let Some(e) = why {
                return Err(SdrError::Config(format!("usrp subdev {spec}: {e}")));
            }
        }
        check("set_rx_rate", unsafe { ffi::uhd_usrp_set_rx_rate(usrp, cfg.sample_rate, 0) })?;
        let mut actual = 0.0;
        check("get_rx_rate", unsafe { ffi::uhd_usrp_get_rx_rate(usrp, 0, &mut actual) })?;
        if !rate_matches(cfg.sample_rate, actual) {
            return Err(SdrError::Config(format!(
                "this USRP can't do {} S/s: the nearest it offers is {actual:.3} S/s (its master clock divided by a whole number; \
                 ask for that rate, or on a B2xx give master_clock_rate=)",
                cfg.sample_rate
            )));
        }
        if let Some(ant) = &cfg.antenna {
            check("set_rx_antenna", unsafe { ffi::uhd_usrp_set_rx_antenna(usrp, c(ant).as_ptr(), 0) })?;
        }
        if let Some(bw) = cfg.bandwidth_hz {
            check("set_rx_bandwidth", unsafe { ffi::uhd_usrp_set_rx_bandwidth(usrp, bw, 0) })?;
        }
        let gain = set_gain(usrp, cfg)?;
        tune(usrp, cfg.center_freq_hz, cfg.ppm)?;

        let mut streamer: *mut ffi::RxStreamer = std::ptr::null_mut();
        check("rx_streamer_make", unsafe { ffi::uhd_rx_streamer_make(&mut streamer) })?;
        guard.streamer = streamer;
        let (cpu, otw, none) = (c("fc32"), c("sc16"), c(""));
        let mut channel = 0usize;
        let mut stream_args = ffi::StreamArgs {
            cpu_format: cpu.as_ptr() as *mut c_char,
            otw_format: otw.as_ptr() as *mut c_char,
            args: none.as_ptr() as *mut c_char,
            channel_list: &mut channel,
            n_channels: 1,
        };
        check("get_rx_stream", unsafe { ffi::uhd_usrp_get_rx_stream(usrp, &mut stream_args, streamer) })?;
        let mut packet = 0usize;
        unsafe { ffi::uhd_rx_streamer_max_num_samps(streamer, &mut packet) };
        let block = block_samples(cfg.sample_rate).max(packet);
        let mut md: *mut ffi::RxMetadata = std::ptr::null_mut();
        check("rx_metadata_make", unsafe { ffi::uhd_rx_metadata_make(&mut md) })?;
        let mut p = RxPtrs { streamer, md };
        let start = ffi::StreamCmd {
            stream_mode: ffi::STREAM_MODE_START_CONTINUOUS,
            num_samps: 0,
            stream_now: true,
            time_spec_full_secs: 0,
            time_spec_frac_secs: 0.0,
        };
        check("start stream", unsafe { ffi::uhd_rx_streamer_issue_stream_cmd(streamer, &start) })?;

        let reader = Reader::spawn("usrp-rx", block, move |out, stats: &ReaderStats| {
            let p = &mut p;
            out.reserve(block);
            let mut buffs = [out.as_mut_ptr() as *mut c_void];
            let mut got = 0usize;
            let ret = unsafe {
                ffi::uhd_rx_streamer_recv(p.streamer, buffs.as_mut_ptr(), block, &mut p.md, RECV_TIMEOUT_S, false, &mut got)
            };
            if ret != 0 {
                return Err(format!("uhd recv: {}", last_error()));
            }
            // fc32 is Complex<f32>'s layout: recv wrote `got` samples in place.
            unsafe { out.set_len(got.min(block)) };
            let mut code: c_int = ffi::RX_ERROR_NONE;
            unsafe { ffi::uhd_rx_metadata_error_code(p.md, &mut code) };
            match classify(code) {
                RxEvent::Good | RxEvent::Idle => Ok(()),
                RxEvent::Overrun => {
                    stats.overruns.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                }
                RxEvent::Fatal => Err(format!("uhd recv: stream error {code:#x}")),
            }
        })?;
        std::mem::forget(guard);

        let board = string_from(|b, n| unsafe { ffi::uhd_usrp_get_mboard_name(usrp, 0, b, n) }).unwrap_or_default();
        let antenna = string_from(|b, n| unsafe { ffi::uhd_usrp_get_rx_antenna(usrp, 0, b, n) }).unwrap_or_default();
        let summary = format!(
            "{board}, UHD {}: {gain}, antenna {antenna}{}{}",
            lib_version(),
            cfg.clock_source.as_ref().map(|s| format!(", {s} clock")).unwrap_or_default(),
            if cfg.ppm != 0.0 { format!(", tuning corrected {:+.3} ppm", cfg.ppm) } else { String::new() },
        );
        Ok(Self {
            usrp,
            streamer,
            reader,
            sample_rate: cfg.sample_rate,
            center_freq_hz: cfg.center_freq_hz,
            ppm: cfg.ppm,
            summary,
        })
    }
}

/// Whether a motherboard has automatic gain control: the AD936x radios
/// (B200/B210 and minis, E31x, E320).
fn has_agc(board: &str) -> bool {
    let b = board.to_ascii_uppercase();
    b.starts_with("B2") || b.starts_with("E3")
}

/// The overall gain (or automatic gain control), then any named stages.
/// Returns what was set, for the log.
fn set_gain(usrp: *mut ffi::Usrp, cfg: &UsrpConfig) -> Result<String, SdrError> {
    let all = c("");
    let mut what = match cfg.gain_db {
        Some(db) => {
            check("set_rx_gain", unsafe { ffi::uhd_usrp_set_rx_gain(usrp, db, 0, all.as_ptr()) })?;
            String::new()
        }
        None if !cfg.gain_elements.is_empty() => String::new(),
        None => {
            // UHD's set_rx_agc only logs a warning on a radio without AGC
            // and reports success, so go by the board.
            let board = string_from(|b, n| unsafe { ffi::uhd_usrp_get_mboard_name(usrp, 0, b, n) }).unwrap_or_default();
            if has_agc(&board) && unsafe { ffi::uhd_usrp_set_rx_agc(usrp, true, 0) } == 0 {
                "automatic gain".to_owned()
            } else {
                check("set_normalized_rx_gain", unsafe { ffi::uhd_usrp_set_normalized_rx_gain(usrp, 0.6, 0) })?;
                String::new()
            }
        }
    };
    for (name, db) in &cfg.gain_elements {
        let ret = unsafe { ffi::uhd_usrp_set_rx_gain(usrp, *db, 0, c(name).as_ptr()) };
        if ret != 0 {
            return Err(SdrError::Config(format!("usrp gain.{name}={db}: {}", last_error())));
        }
    }
    if what.is_empty() {
        let mut db = 0.0;
        unsafe { ffi::uhd_usrp_get_rx_gain(usrp, 0, all.as_ptr(), &mut db) };
        what = format!("gain {db:.1} dB");
        if cfg.gain_db.is_none() && cfg.gain_elements.is_empty() {
            what.push_str(" (no automatic gain on this radio)");
        }
    }
    Ok(what)
}

/// Frees what `open` made so far on its early-exit paths.
struct Guard {
    usrp: *mut ffi::Usrp,
    streamer: *mut ffi::RxStreamer,
}

impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            if !self.streamer.is_null() {
                ffi::uhd_rx_streamer_free(&mut self.streamer);
            }
            ffi::uhd_usrp_free(&mut self.usrp);
        }
    }
}

impl Drop for UsrpIqSource {
    fn drop(&mut self) {
        // The reader thread must be out of recv before the streamer goes.
        self.reader.stop();
        let stop = ffi::StreamCmd {
            stream_mode: ffi::STREAM_MODE_STOP_CONTINUOUS,
            num_samps: 0,
            stream_now: true,
            time_spec_full_secs: 0,
            time_spec_frac_secs: 0.0,
        };
        unsafe {
            ffi::uhd_rx_streamer_issue_stream_cmd(self.streamer, &stop);
            ffi::uhd_rx_streamer_free(&mut self.streamer);
            ffi::uhd_usrp_free(&mut self.usrp);
        }
    }
}

impl IqSource for UsrpIqSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn center_freq_hz(&self) -> u64 {
        self.center_freq_hz
    }

    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        let (usrp, ppm) = (self.usrp, self.ppm);
        let in_flight = (self.sample_rate * IN_FLIGHT_S) as u64;
        self.reader.retune(in_flight, || tune(usrp, center_hz, ppm).map(|_| ()))?;
        self.center_freq_hz = center_hz;
        Ok(())
    }

    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        self.reader.read("usrp", buf)
    }

    fn stream_health(&self) -> Option<StreamHealth> {
        Some(self.reader.health("usrp"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linkage_works_without_hardware() {
        assert!(lib_version().starts_with(|c: char| c.is_ascii_digit()), "{}", lib_version());
    }

    #[test]
    fn opening_with_no_radio_says_so() {
        // A serial no radio has: UHD searches, finds nothing, and the error
        // carries its reason.
        let cfg = UsrpConfig {
            device_args: "serial=xng-no-such-usrp".into(),
            sample_rate: 1e6,
            center_freq_hz: 100_000_000,
            ..Default::default()
        };
        let e = UsrpIqSource::open(&cfg).err().expect("no radio").to_string();
        assert!(e.contains("could not open a USRP for serial=xng-no-such-usrp"), "{e}");
    }

    #[test]
    fn the_ffi_structs_match_the_headers() {
        // uhd/usrp/usrp.h and uhd/types/tune_request.h on a 64-bit target.
        if std::mem::size_of::<usize>() == 8 {
            assert_eq!(std::mem::size_of::<ffi::StreamArgs>(), 40);
            assert_eq!(std::mem::size_of::<ffi::StreamCmd>(), 40);
            assert_eq!(std::mem::size_of::<ffi::TuneRequest>(), 48);
        }
        assert_eq!(std::mem::size_of::<ffi::TuneResult>(), 40);
    }

    #[test]
    fn only_the_rate_asked_for_will_do() {
        assert!(rate_matches(2_400_000.0, 2_400_000.0));
        assert!(rate_matches(2_400_000.0, 2_399_999.999_8));
        // An N210 (100 MHz clock) asked for 2.4 MS/s runs at 100e6/42.
        assert!(!rate_matches(2_400_000.0, 100e6 / 42.0));
    }

    #[test]
    fn overflows_are_counted_and_the_stream_goes_on() {
        assert_eq!(classify(ffi::RX_ERROR_NONE), RxEvent::Good);
        assert_eq!(classify(ffi::RX_ERROR_TIMEOUT), RxEvent::Idle);
        assert_eq!(classify(ffi::RX_ERROR_OVERFLOW), RxEvent::Overrun);
        assert_eq!(classify(0x2), RxEvent::Fatal, "late command");
        assert_eq!(classify(0x4), RxEvent::Fatal, "broken chain");
    }

    #[test]
    fn only_the_ad936x_boards_get_automatic_gain() {
        for (board, want) in [("B200", true), ("B210", true), ("B200mini", true), ("B205mini", true), ("E320", true),
            ("N210", false), ("X310", false), ("N320", false), ("", false)]
        {
            assert_eq!(has_agc(board), want, "{board}");
        }
    }

    #[test]
    fn blocks_are_about_twenty_ms() {
        assert_eq!(block_samples(2_400_000.0), 48_000);
        assert_eq!(block_samples(100_000.0), 4096);
        assert_eq!(block_samples(56_000_000.0), 1 << 18);
    }
}
