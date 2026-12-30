//! Native RigExpert Fobos SDR capture via libfobos (an LGPL-2.1 library;
//! the FFI declarations below are transcribed from fobos.h).
//!
//! libfobos is loaded at run time, so building xng needs nothing of it and
//! one xng binary serves machines with and without it. The release packages
//! carry a copy beside xng ([`library_candidates`] has the places searched).
//! It is loaded only when a Fobos SDR is plugged in or asked for by name.
//!
//! Direct FFI, so a Fobos works without SoapySDR and SoapyFobosSDR. The
//! radio is a 14-bit, two-ADC receiver on USB 3: a MAX2830 zero-IF tuner
//! behind an RFFC507x mixer covers 50 MHz .. 6.9 GHz, at one of ten sample
//! rates from 8 to 80 MS/s.
//!
//! The two HF inputs (0.1 .. 25 MHz) bypass the tuner: each feeds one ADC
//! directly, so the "IQ" the library hands over is two unrelated real
//! signals. For those ([`FobosInput::Hf1`] / [`FobosInput::Hf2`]) the ADCs
//! run at [`DIRECT_ADC_RATE`], the rate RigExpert recommends for them, and a
//! [`crate::realddc::RealDdc`] on a thread of its own turns the chosen
//! input into a complex capture at one of [`DIRECT_RATES`]. Tuning is then
//! arithmetic: a retune touches no hardware. The HF inputs have a fixed
//! gain, so the gain settings do not apply to them.
//!
//! What it adds over the SoapySDR route:
//! - **Frequency correction.** SoapyFobosSDR has none; here `ppm` scales the
//!   tuned frequency.
//! - **The gain stages by name**, in dB, with the hardware's steps: the
//!   MAX2830's LNA (0, 17 or 33 dB) and VGA (0-62 dB in 2 dB steps).
//! - **Loss counts.** Transfers dropped because the decoder fell behind are
//!   counted and reported through [`crate::IqSource::stream_health`].
//! - **A quiet stdout.** libfobos prints progress with `printf`; see
//!   [`library_chatter_to_stderr`].
//!
//! libfobos removes DC and balances the I/Q amplitudes itself, and hands
//! over `float` IQ. Its `fobos_rx_read_async` runs the USB event loop and
//! only returns when the stream is cancelled, so it gets a thread of its
//! own; the callback hands each transfer to [`crate::IqSource::read`]
//! through [`crate::pump::SamplePump`], as the other native backends do.

use crate::pump::{SamplePump, sample_channel};
use crate::{IqSource, SdrError, StreamHealth};
use num_complex::Complex;
use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

mod ffi {
    use std::os::raw::{c_char, c_double, c_float, c_int, c_uint, c_void};

    pub enum Device {}

    pub const FOBOS_ERR_OK: c_int = 0;

    pub type RxCb = unsafe extern "C" fn(buf: *mut c_float, buf_length: u32, ctx: *mut c_void);

    /// Declares libfobos's functions: a table of pointers filled from the
    /// loaded library, and a function of the same name for each that calls
    /// through it.
    macro_rules! library {
        ($(fn $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty;)*) => {
            #[derive(Debug)]
            pub struct Api {
                $($name: unsafe extern "C" fn($($ty),*) -> $ret,)*
            }

            impl Api {
                /// The functions of `lib`, or which one it lacks.
                ///
                /// # Safety
                /// `lib` must be libfobos, and stay loaded while the result
                /// is in use.
                pub unsafe fn resolve(lib: &libloading::Library) -> Result<Self, String> {
                    Ok(Self {
                        $($name: *lib
                            .get(concat!(stringify!($name), "\0").as_bytes())
                            .map_err(|e| format!("it has no {}: {e}", stringify!($name)))?,)*
                    })
                }
            }

            $(pub unsafe fn $name($($arg: $ty),*) -> $ret {
                (super::loaded().$name)($($arg),*)
            })*
        };
    }

    library! {
        fn fobos_rx_get_api_info(lib_version: *mut c_char, drv_version: *mut c_char) -> c_int;
        fn fobos_rx_get_device_count() -> c_int;
        fn fobos_rx_list_devices(serials: *mut c_char) -> c_int;
        fn fobos_rx_open(out_dev: *mut *mut Device, index: u32) -> c_int;
        fn fobos_rx_close(dev: *mut Device) -> c_int;
        fn fobos_rx_get_board_info(
            dev: *mut Device,
            hw_revision: *mut c_char,
            fw_version: *mut c_char,
            manufacturer: *mut c_char,
            product: *mut c_char,
            serial: *mut c_char,
        ) -> c_int;
        fn fobos_rx_set_frequency(dev: *mut Device, value: c_double, actual: *mut c_double) -> c_int;
        fn fobos_rx_set_direct_sampling(dev: *mut Device, enabled: c_uint) -> c_int;
        fn fobos_rx_set_lna_gain(dev: *mut Device, value: c_uint) -> c_int;
        fn fobos_rx_set_vga_gain(dev: *mut Device, value: c_uint) -> c_int;
        fn fobos_rx_set_samplerate(dev: *mut Device, value: c_double, actual: *mut c_double) -> c_int;
        fn fobos_rx_read_async(dev: *mut Device, cb: RxCb, ctx: *mut c_void, buf_count: u32, buf_length: u32) -> c_int;
        fn fobos_rx_cancel_async(dev: *mut Device) -> c_int;
        fn fobos_rx_set_clk_source(dev: *mut Device, value: c_int) -> c_int;
        fn fobos_rx_error_name(error: c_int) -> *const c_char;
    }
}

/// The library's file name.
#[cfg(target_os = "windows")]
const LIB_NAME: &str = "fobos.dll";
#[cfg(target_os = "macos")]
const LIB_NAME: &str = "libfobos.0.dylib";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const LIB_NAME: &str = "libfobos.so.0";

/// Names the library file to load, in place of every other place searched.
const LIB_ENV: &str = "XNG_FOBOS_LIB";

/// Where libfobos may be, best first: `XNG_FOBOS_LIB` alone when it is set;
/// else the copy that came with xng (beside the program in the tarballs and
/// the Windows builds, `lib/xng` or `lib/xng-desktop` next to its `bin` in
/// the .debs and the Docker image, `Frameworks` in the macOS app), then an
/// installed one.
fn library_candidates() -> Vec<PathBuf> {
    if let Some(p) = std::env::var_os(LIB_ENV).filter(|p| !p.is_empty()) {
        return vec![p.into()];
    }
    let mut v = Vec::new();
    let exe = std::env::current_exe();
    // Resolved, so that a link to xng in some bin folder still finds it.
    #[cfg(unix)]
    let exe = exe.and_then(|p| p.canonicalize());
    if let Some(dir) = exe.ok().as_deref().and_then(Path::parent) {
        v.push(dir.join(LIB_NAME));
        #[cfg(unix)]
        if let Some(up) = dir.parent() {
            #[cfg(target_os = "macos")]
            v.push(up.join("Frameworks").join(LIB_NAME));
            for sub in ["lib/xng", "lib/xng-desktop"] {
                v.push(up.join(sub).join(LIB_NAME));
            }
        }
    }
    #[cfg(target_os = "macos")]
    for dir in ["/opt/homebrew/lib", "/usr/local/lib"] {
        v.push(Path::new(dir).join(LIB_NAME));
    }
    // By name: the system's library folders. (Not on Windows, where that
    // search has no folder of its own for installed libraries.)
    #[cfg(unix)]
    v.push(LIB_NAME.into());
    #[cfg(all(unix, not(target_os = "macos")))]
    v.push(Path::new("/usr/local/lib").join(LIB_NAME));
    v
}

fn load_library(path: &Path) -> Result<libloading::Library, libloading::Error> {
    #[cfg(windows)]
    if path.components().count() > 1 {
        use libloading::os::windows::{
            LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, Library,
        };
        // fobos.dll needs the libusb-1.0.dll in its own folder.
        let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
        // Windows takes the first flag only with a full path.
        let path = std::path::absolute(path).unwrap_or_else(|_| path.into());
        // SAFETY: as below.
        return unsafe { Library::load_with_flags(path, flags) }.map(Into::into);
    }
    // SAFETY: runs the library's initialisers, as linking against it would;
    // libfobos and libusb have none that need care.
    unsafe { libloading::Library::new(path) }
}

fn load() -> Result<ffi::Api, String> {
    let mut problems = Vec::new();
    for path in library_candidates() {
        // Not there is the usual case; anything else is worth reporting.
        if path.components().count() > 1 && !path.exists() {
            if std::env::var_os(LIB_ENV).is_some_and(|p| !p.is_empty()) {
                problems.push(format!("{LIB_ENV}: {} does not exist", path.display()));
            }
            continue;
        }
        match load_library(&path) {
            Ok(lib) => match unsafe { ffi::Api::resolve(&lib) } {
                Ok(api) => {
                    tracing::debug!("fobos: loaded {}", path.display());
                    // Its functions are called for the rest of the
                    // process's life.
                    std::mem::forget(lib);
                    return Ok(api);
                }
                Err(e) => problems.push(format!("{}: {e}", path.display())),
            },
            Err(e) => problems.push(format!("{}: {e}", path.display())),
        }
    }
    let why = if problems.is_empty() { String::new() } else { format!(" ({})", problems.join("; ")) };
    Err(format!(
        "libfobos, the Fobos SDR's library, could not be loaded{why}. The xng release packages include it as \
         {LIB_NAME}: keep that file beside the xng program, or build it from https://github.com/rigexpert/libfobos \
         and name it with {LIB_ENV}"
    ))
}

fn api() -> &'static Result<ffi::Api, String> {
    static API: OnceLock<Result<ffi::Api, String>> = OnceLock::new();
    API.get_or_init(|| {
        let api = load();
        if api.is_ok() {
            library_chatter_to_stderr();
        }
        api
    })
}

/// Load libfobos, or say why it cannot be. Everything public here that
/// reaches the library goes through this first.
pub fn require() -> Result<(), SdrError> {
    api().as_ref().map(|_| ()).map_err(|e| SdrError::Device(e.clone()))
}

/// The loaded library, for the calls in [`ffi`].
fn loaded() -> &'static ffi::Api {
    api().as_ref().expect("require() comes before any libfobos call")
}

/// The tuner path's range (libfobos's band plan, which works in whole MHz).
pub const FREQ_MIN_HZ: u64 = 50_000_000;
pub const FREQ_MAX_HZ: u64 = 6_900_000_000;
/// The sample rates libfobos offers (its `fobos_sample_rates` table); it
/// rounds any other request to the nearest of these.
pub const SAMPLE_RATES: [u32; 10] = [
    80_000_000, 50_000_000, 40_000_000, 32_000_000, 25_000_000, 20_000_000, 16_000_000, 12_500_000, 10_000_000,
    8_000_000,
];
/// ADC rate for the HF inputs: Nyquist at 25 MHz, the top of their range.
pub const DIRECT_ADC_RATE: u32 = 50_000_000;
/// The top of the HF inputs' range.
pub const DIRECT_MAX_HZ: u64 = 25_000_000;
/// Capture rates offered on the HF inputs: [`DIRECT_ADC_RATE`] divided by
/// 20, 25, 40, 50, 100, 125 and 200.
pub const DIRECT_RATES: [u32; 7] = [2_500_000, 2_000_000, 1_250_000, 1_000_000, 500_000, 400_000, 250_000];
/// libfobos's error for a failed allocation.
const ERR_NO_MEM: c_int = -3;
/// MAX2830 LNA gain for libfobos's settings 0/1, 2 and 3, relative to the
/// lowest: the datasheet's "low" (33 dB below maximum), "medium" (16 dB
/// below) and "high".
pub const LNA_STEPS_DB: [u32; 3] = [0, 17, 33];
pub const VGA_MAX_DB: u32 = 62;
pub const VGA_STEP_DB: u32 = 2;
/// Transfer count and length for `fobos_rx_read_async`: 0 takes libfobos's
/// defaults, 16 transfers of 262144 samples (1 MiB each). Together those
/// are the 16 MiB Linux lets one process queue on USB by default
/// (`usbfs_memory_mb`), so longer transfers would fail to submit.
const TRANSFER_COUNT: u32 = 0;
const TRANSFER_SAMPLES: u32 = 0;
/// Transfers thrown away after a retune returns: the one the radio was
/// filling as it retuned, and one more for what the FX3 had buffered. The
/// rest of the queue is still empty and fills with the new frequency.
const IN_FLIGHT_TRANSFERS: u64 = 2;
/// The skip count while the retune's control requests run: every transfer
/// that completes before they return holds the old frequency.
const SKIP_ALL: u64 = u64::MAX;
/// Room for each string libfobos writes with `strcpy`/`strcat` (its own
/// fields are 64 bytes; the firmware line joins two of them).
const INFO_LEN: usize = 256;
const HEALTH_POLL: Duration = Duration::from_secs(1);

/// Send libfobos's `printf` output to stderr, once per process.
///
/// The library reports stream start-up, cancellation and USB errors on C
/// stdio's `stdout`. xng writes decoded messages to standard output, so on
/// a pipe that text would land in the middle (or at the end) of the JSON.
/// glibc and macOS keep `stdout` as an assignable `FILE *`; pointing it at
/// `stderr` moves every C library's `printf` there and leaves file
/// descriptor 1, which Rust writes to directly, alone. Elsewhere (musl,
/// Windows) the stream cannot be reassigned and the text stays on stdout.
pub fn library_chatter_to_stderr() {
    #[cfg(any(all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
    {
        extern "C" {
            #[cfg_attr(target_os = "macos", link_name = "__stdoutp")]
            static mut stdout: *mut c_void;
            #[cfg_attr(target_os = "macos", link_name = "__stderrp")]
            static mut stderr: *mut c_void;
            fn fflush(stream: *mut c_void) -> c_int;
        }
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| unsafe {
            fflush(stdout);
            stdout = stderr;
        });
    }
}

fn cstr(buf: &[c_char]) -> String {
    // Each buffer is zeroed before the library writes into it and longer
    // than anything it writes, so a terminator is always there.
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().trim().to_owned()
}

/// libfobos's version line, e.g. `2.4.1 Jun 18 2026 12:00:00` (works
/// without hardware).
pub fn lib_version() -> Result<String, SdrError> {
    require()?;
    let mut lib = [0 as c_char; INFO_LEN];
    let mut drv = [0 as c_char; INFO_LEN];
    unsafe { ffi::fobos_rx_get_api_info(lib.as_mut_ptr(), drv.as_mut_ptr()) };
    Ok(cstr(&lib))
}

fn error_name(ret: c_int) -> String {
    // Negative codes outside libfobos's own are libusb's, passed through.
    let p = unsafe { ffi::fobos_rx_error_name(ret) };
    if p.is_null() { "unknown error".into() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}

fn check(what: &str, ret: c_int) -> Result<(), SdrError> {
    if ret == ffi::FOBOS_ERR_OK {
        Ok(())
    } else {
        Err(SdrError::Device(format!("{what}: {} ({ret})", error_name(ret))))
    }
}

/// Serial numbers of the attached Fobos SDRs, in libfobos's device order
/// (the index `fobos_rx_open` takes). A unit that could not be opened to
/// read its serial (permissions, or in use) is listed as `XXXXXXXXXXXX`,
/// the library's placeholder.
///
/// Without a Fobos SDR on the USB bus this does not touch libfobos. One
/// that is there but cannot be used (no library, or firmware libfobos does
/// not speak to) is reported in the log, once each, and not listed.
pub fn enumerate() -> Result<Vec<String>, SdrError> {
    static FIRMWARE: std::sync::Once = std::sync::Once::new();
    static LIBRARY: std::sync::Once = std::sync::Once::new();
    let on_bus = on_usb();
    if let Some(bus) = &on_bus {
        if bus.other_firmware > 0 {
            FIRMWARE.call_once(|| {
                tracing::warn!(
                    "a Fobos SDR is connected with firmware libfobos cannot use (RigExpert's \"agile\" firmware has \
                     a library of its own). Load the regular firmware to use it here"
                )
            });
        }
        if bus.usable == 0 {
            return Ok(Vec::new());
        }
    }
    match require() {
        Ok(()) => list_devices().map(|l| l.serials),
        Err(e) => {
            if on_bus.is_some() {
                LIBRARY.call_once(|| tracing::warn!("a Fobos SDR is connected, but {e}"));
            }
            Ok(Vec::new())
        }
    }
}

const USB_VENDOR: u16 = 0x16d0;
const USB_PRODUCT: u16 = 0x132e;
/// The USB device release libfobos accepts: the regular firmware's.
const USB_RELEASE: u16 = 0x0000;

struct OnUsb {
    usable: usize,
    other_firmware: usize,
}

/// The Fobos SDRs on the USB bus, read without libfobos. `None` when the
/// bus cannot be read, or when `XNG_FOBOS_LIB` names a library: then that
/// library is asked instead.
fn on_usb() -> Option<OnUsb> {
    use nusb::MaybeFuture;
    if std::env::var_os(LIB_ENV).is_some_and(|p| !p.is_empty()) {
        return None;
    }
    let mut n = OnUsb { usable: 0, other_firmware: 0 };
    for d in nusb::list_devices().wait().ok()? {
        if (d.vendor_id(), d.product_id()) == (USB_VENDOR, USB_PRODUCT) {
            if d.device_version() == USB_RELEASE { n.usable += 1 } else { n.other_firmware += 1 }
        }
    }
    Some(n)
}

/// The library's device list: serials by index, and how many devices it
/// counted while writing them.
struct DeviceList {
    serials: Vec<String>,
    count: usize,
}

fn list_devices() -> Result<DeviceList, SdrError> {
    require()?;
    let count = unsafe { ffi::fobos_rx_get_device_count() };
    if count <= 0 {
        return Ok(DeviceList { serials: Vec::new(), count: 0 });
    }
    // One USB string descriptor (at most 255 bytes) and a space per device;
    // sized for more devices than were counted, in case one was plugged in
    // between the two calls.
    let mut buf = vec![0 as c_char; (count as usize + 8) * 257 + 1];
    let count = unsafe { ffi::fobos_rx_list_devices(buf.as_mut_ptr()) }.max(0) as usize;
    Ok(DeviceList { serials: cstr(&buf).split_whitespace().map(str::to_owned).collect(), count })
}

/// The library's device index for a serial number (case-insensitive, and
/// matching its tail, so the last digits are enough).
fn index_of(list: &DeviceList, want: &str) -> Result<u32, SdrError> {
    let serials = &list.serials;
    // A unit whose serial read back empty leaves no word in the list, and
    // every later position would then be one off.
    if serials.len() != list.count {
        return Err(SdrError::Device(format!(
            "libfobos counted {} Fobos SDR(s) but named {}: cannot tell which is which, unplug the others or drop serial=",
            list.count,
            serials.len()
        )));
    }
    let want = want.trim().to_ascii_lowercase();
    let hits: Vec<usize> = serials
        .iter()
        .enumerate()
        .filter(|(_, s)| !want.is_empty() && s.to_ascii_lowercase().ends_with(&want))
        .map(|(k, _)| k)
        .collect();
    match hits[..] {
        [k] => Ok(k as u32),
        [] => Err(SdrError::Device(format!(
            "no Fobos SDR with serial {want} (found: {})",
            if serials.is_empty() { "none".to_owned() } else { serials.join(", ") }
        ))),
        _ => Err(SdrError::Config(format!("serial {want} matches more than one Fobos SDR ({})", serials.join(", ")))),
    }
}

/// The analog front end, as the hardware takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FobosGain {
    /// LNA setting, 1..=3 (see [`LNA_STEPS_DB`]; 0 is the same as 1).
    pub lna: u8,
    /// VGA setting, 0..=31, in [`VGA_STEP_DB`] steps.
    pub vga: u8,
}

impl FobosGain {
    pub fn lna_db(&self) -> u32 {
        LNA_STEPS_DB[(self.lna.clamp(1, 3) - 1) as usize]
    }

    pub fn vga_db(&self) -> u32 {
        self.vga.min(31) as u32 * VGA_STEP_DB
    }

    /// The nearest setting the hardware can do to these stage gains (dB):
    /// the LNA step closest to `lna_db`, the VGA rounded down to its step.
    pub fn from_stages(lna_db: f64, vga_db: f64) -> Self {
        let lna = LNA_STEPS_DB
            .iter()
            .enumerate()
            .min_by(|a, b| (*a.1 as f64 - lna_db).abs().total_cmp(&(*b.1 as f64 - lna_db).abs()))
            .map_or(1, |(k, _)| k as u8 + 1);
        let vga = (vga_db.max(0.0) as u32).min(VGA_MAX_DB) / VGA_STEP_DB;
        Self { lna, vga: vga as u8 }
    }

    /// An overall gain: as much of it as fits in the LNA (gain there costs
    /// the least noise), the rest in the VGA.
    pub fn from_total(total_db: f64) -> Self {
        let total = total_db.max(0.0);
        let lna = LNA_STEPS_DB.iter().rev().copied().find(|&s| s as f64 <= total).unwrap_or(0);
        Self::from_stages(lna as f64, total - lna as f64)
    }
}

impl std::fmt::Display for FobosGain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LNA {} dB, VGA {} dB", self.lna_db(), self.vga_db())
    }
}

/// Which connector to receive from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FobosInput {
    /// The RF input: the tuner, 50 MHz .. 6.9 GHz.
    #[default]
    Rf,
    /// HF1, sampled directly: the library's I channel.
    Hf1,
    /// HF2, sampled directly: the library's Q channel.
    Hf2,
}

impl FobosInput {
    pub fn is_direct(self) -> bool {
        self != Self::Rf
    }
}

/// How to open a Fobos SDR.
#[derive(Clone, Debug)]
pub struct FobosConfig {
    /// Serial number, or its tail. `None` opens the first unit.
    pub serial: Option<String>,
    pub input: FobosInput,
    /// One of [`SAMPLE_RATES`] on the RF input, of [`DIRECT_RATES`] on an
    /// HF input.
    pub sample_rate: f64,
    /// The frequency to receive, before `ppm` correction.
    pub center_freq_hz: u64,
    /// RF input only: the HF inputs have a fixed gain.
    pub gain: FobosGain,
    /// Take the sampling clock from the external 10 MHz reference input.
    pub external_clock: bool,
    /// The radio's clock error in ppm: positive when its clock runs fast,
    /// so that carriers read low. A carrier that reads N ppm high needs
    /// `ppm = -N`. Corrects the tuning.
    pub ppm: f64,
}

/// The rates `input` offers.
pub fn rates_for(input: FobosInput) -> &'static [u32] {
    if input.is_direct() { &DIRECT_RATES } else { &SAMPLE_RATES }
}

/// What the unit says about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoardInfo {
    pub hw_revision: String,
    pub fw_version: String,
    pub product: String,
    pub serial: String,
}

#[derive(Default)]
struct StreamStats {
    transfers: AtomicU64,
    /// Samples dropped this side: transfers that found the channel full.
    chan_dropped: AtomicU64,
    /// HF inputs: raw samples dropped that do not yet make up a whole
    /// output sample, carried to the next dropped transfer.
    drop_rem: AtomicU64,
    /// Transfers still to throw away after a retune (old-frequency samples).
    skip: AtomicU64,
    /// Held by the callback from its skip check through its send, and by a
    /// retune around each change to `skip`: a transfer that saw the count
    /// before a retune is queued (and dropped with the queue) by the time the
    /// retune moves on.
    gate: Mutex<()>,
}

/// Where the callback sends a transfer.
enum Sink {
    /// RF input: the transfer is the capture.
    Iq(SyncSender<Vec<Complex<f32>>>),
    /// HF input: one of the two channels (0 = I, 1 = Q), as real samples,
    /// to the down-converter thread. `decim` turns a dropped transfer into
    /// the capture samples it would have become.
    Real { tx: SyncSender<Vec<f32>>, channel: usize, decim: u64 },
}

struct StreamCtx {
    sink: Sink,
    stats: Arc<StreamStats>,
}

/// The down-converter's centre, shared with `retune`.
struct DdcTune {
    /// Hz, as `f64` bits, already corrected for the clock error.
    center: AtomicU64,
    /// Held by the down-converter thread while it converts and queues a
    /// block, and by a retune while it moves the centre and empties the
    /// queue: nothing converted at the old centre is queued afterwards.
    gate: Mutex<()>,
}

/// The down-converter thread: real samples in, capture out, until the
/// callback's end of the channel closes.
fn ddc_thread(
    rx: std::sync::mpsc::Receiver<Vec<f32>>,
    tx: SyncSender<Vec<Complex<f32>>>,
    mut ddc: crate::realddc::RealDdc,
    tune: Arc<DdcTune>,
    stats: Arc<StreamStats>,
) {
    while let Ok(block) = rx.recv() {
        let _gate = tune.gate.lock().unwrap_or_else(|e| e.into_inner());
        ddc.set_center(f64::from_bits(tune.center.load(Ordering::Relaxed)));
        let mut out = Vec::with_capacity(block.len() / ddc.decim() + 1);
        ddc.process(&block, &mut out);
        let n = out.len() as u64;
        if !out.is_empty() && tx.try_send(out).is_err() {
            stats.chan_dropped.fetch_add(n, Ordering::Relaxed);
        }
    }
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

/// One transfer's interleaved `float` IQ, as owned samples.
fn convert(raw: &[f32]) -> Vec<Complex<f32>> {
    raw.as_chunks::<2>().0.iter().map(|&[i, q]| Complex::new(i, q)).collect()
}

unsafe extern "C" fn rx_callback(buf: *mut f32, buf_length: u32, ctx: *mut c_void) {
    if buf.is_null() || ctx.is_null() || buf_length == 0 {
        return;
    }
    let ctx = &*(ctx as *const StreamCtx);
    let n = buf_length as usize;
    let _gate = ctx.stats.gate.lock().unwrap_or_else(|e| e.into_inner());
    // A transfer captured before a retune: discard it, not a loss.
    if take_skip(&ctx.stats.skip) {
        return;
    }
    // `buf_length` counts complex samples: two floats each.
    let raw = std::slice::from_raw_parts(buf, n * 2);
    ctx.stats.transfers.fetch_add(1, Ordering::Relaxed);
    // Never block the USB thread: a slow consumer would only move the
    // overflow into the device. Count what is dropped instead.
    let dropped = match &ctx.sink {
        Sink::Iq(tx) => if tx.try_send(convert(raw)).is_err() { n as u64 } else { 0 },
        Sink::Real { tx, channel, decim } => {
            if tx.try_send(one_channel(raw, *channel)).is_err() {
                // Only this callback touches `drop_rem`.
                let raw_lost = ctx.stats.drop_rem.load(Ordering::Relaxed) + n as u64;
                ctx.stats.drop_rem.store(raw_lost % decim, Ordering::Relaxed);
                raw_lost / decim
            } else {
                0
            }
        }
    };
    ctx.stats.chan_dropped.fetch_add(dropped, Ordering::Relaxed);
}

/// One of a transfer's two channels (0 = I, 1 = Q) as real samples.
fn one_channel(raw: &[f32], channel: usize) -> Vec<f32> {
    raw.as_chunks::<2>().0.iter().map(|pair| pair[channel]).collect()
}

/// Device handle for the stream thread.
struct DevPtr(*mut ffi::Device);
unsafe impl Send for DevPtr {}

/// A single-channel RX capture from a RigExpert Fobos SDR.
pub struct FobosIqSource {
    dev: *mut ffi::Device,
    pump: SamplePump,
    sample_rate: f64,
    center_freq_hz: u64,
    ppm: f64,
    input: FobosInput,
    info: BoardInfo,
    stats: Arc<StreamStats>,
    /// The thread inside `fobos_rx_read_async`. It owns the callback's
    /// context, so the channel closes when the library's loop ends.
    stream: Option<std::thread::JoinHandle<()>>,
    /// What `fobos_rx_read_async` returned, once it has.
    stream_result: Arc<AtomicI32>,
    /// HF inputs: the down-converter thread and its tuning.
    ddc: Option<(std::thread::JoinHandle<()>, Arc<DdcTune>)>,
    last_check: Instant,
    warned: u64,
}

// The device handle is used by the owning thread (`retune`, teardown in
// Drop) for control requests while the stream thread runs libfobos's event
// loop, as SoapyFobosSDR does; samples arrive via the channel.
unsafe impl Send for FobosIqSource {}

fn close_on_drop(dev: *mut ffi::Device) -> impl Drop {
    struct G(*mut ffi::Device);
    impl Drop for G {
        fn drop(&mut self) {
            unsafe { ffi::fobos_rx_close(self.0) };
        }
    }
    G(dev)
}

fn check_freq(input: FobosInput, hz: u64) -> Result<(), SdrError> {
    if input.is_direct() {
        if hz <= DIRECT_MAX_HZ {
            return Ok(());
        }
        return Err(SdrError::Config(format!(
            "the Fobos SDR's HF inputs cover up to 25 MHz; {hz} Hz is outside (drop antenna=HF1/HF2 for the RF input)"
        )));
    }
    if (FREQ_MIN_HZ..=FREQ_MAX_HZ).contains(&hz) {
        Ok(())
    } else {
        Err(SdrError::Config(format!(
            "the Fobos SDR's RF input covers 50 MHz .. 6.9 GHz; {hz} Hz is outside (below 25 MHz, use an HF input: antenna=HF1)"
        )))
    }
}

/// The rate `input` offers that `rate` names, within 1 Hz.
fn check_rate(input: FobosInput, rate: f64) -> Result<u32, SdrError> {
    let offered = rates_for(input);
    offered.iter().copied().find(|&r| (r as f64 - rate).abs() < 1.0).ok_or_else(|| {
        let rates: Vec<String> = offered.iter().rev().map(|r| format!("{}", *r as f64 / 1e6)).collect();
        SdrError::Config(format!(
            "the Fobos SDR has no {rate} S/s on {}; its rates there are {} MS/s",
            if input.is_direct() { "an HF input" } else { "the RF input" },
            rates.join(", ")
        ))
    })
}

impl FobosIqSource {
    /// Open (optionally by serial), configure, tune and start streaming.
    pub fn open(cfg: &FobosConfig) -> Result<Self, SdrError> {
        check_freq(cfg.input, cfg.center_freq_hz)?;
        let rate = check_rate(cfg.input, cfg.sample_rate)?;
        crate::check_ppm("fobos", cfg.ppm)?;
        require()?;

        let index = match &cfg.serial {
            Some(sn) => index_of(&list_devices()?, sn)?,
            None => 0,
        };
        let mut dev: *mut ffi::Device = std::ptr::null_mut();
        let ret = unsafe { ffi::fobos_rx_open(&mut dev, index) };
        if ret != ffi::FOBOS_ERR_OK || dev.is_null() {
            // The library answers "no device" whatever went wrong.
            return Err(SdrError::Device(format!(
                "fobos_rx_open ({ret}): no Fobos SDR could be opened (not connected, in use, or its udev rule is missing)"
            )));
        }
        let guard = close_on_drop(dev);

        let info = board_info(dev);
        // The index came from a list made before the open: if the units
        // were re-ordered in between (one unplugged), this is another radio.
        // (The list names a unit it could not read XXXXXXXXXXXX; one picked
        // by that name has no serial to compare.)
        if let Some(sn) = &cfg.serial {
            let sn = sn.trim().to_ascii_lowercase();
            let placeholder = !sn.is_empty() && sn.bytes().all(|b| b == b'x');
            if !placeholder && !info.serial.to_ascii_lowercase().ends_with(&sn) {
                return Err(SdrError::Device(format!(
                    "asked for the Fobos SDR with serial {sn}, opened {}: the devices changed, try again",
                    info.serial
                )));
            }
        }
        let direct = cfg.input.is_direct();
        let adc_rate = if direct { DIRECT_ADC_RATE } else { rate };
        check("set_clk_source", unsafe { ffi::fobos_rx_set_clk_source(dev, cfg.external_clock as c_int) })?;
        check("set_direct_sampling", unsafe { ffi::fobos_rx_set_direct_sampling(dev, direct as u32) })?;
        let mut actual = 0.0f64;
        check("set_samplerate", unsafe { ffi::fobos_rx_set_samplerate(dev, adc_rate as f64, &mut actual) })?;
        if (actual - adc_rate as f64).abs() >= 1.0 {
            return Err(SdrError::Device(format!("asked the Fobos SDR for {adc_rate} S/s, it set {actual} S/s")));
        }
        if !direct {
            check("set_lna_gain", unsafe { ffi::fobos_rx_set_lna_gain(dev, cfg.gain.lna.clamp(1, 3) as u32) })?;
            check("set_vga_gain", unsafe { ffi::fobos_rx_set_vga_gain(dev, cfg.gain.vga.min(31) as u32) })?;
            tune(dev, cfg.center_freq_hz, cfg.ppm)?;
        }

        let (tx, pump) = sample_channel();
        let stats = Arc::new(StreamStats::default());
        let (sink, ddc) = if direct {
            let decim = (DIRECT_ADC_RATE / rate) as usize;
            let center = crate::clock_corrected(cfg.center_freq_hz as f64, cfg.ppm);
            let tune = Arc::new(DdcTune { center: AtomicU64::new(center.to_bits()), gate: Mutex::new(()) });
            let converter = crate::realddc::RealDdc::new(DIRECT_ADC_RATE as f64, decim, center);
            // Same depth as the sample channel: about a third of a second.
            let (real_tx, real_rx) = std::sync::mpsc::sync_channel(64);
            let (t, st) = (tune.clone(), stats.clone());
            let handle = std::thread::Builder::new()
                .name("fobos-ddc".into())
                .spawn(move || ddc_thread(real_rx, tx, converter, t, st))
                .map_err(|e| SdrError::Device(format!("fobos down-converter thread: {e}")))?;
            let channel = (cfg.input == FobosInput::Hf2) as usize;
            (Sink::Real { tx: real_tx, channel, decim: decim as u64 }, Some((handle, tune)))
        } else {
            (Sink::Iq(tx), None)
        };
        let ctx = Box::new(StreamCtx { sink, stats: stats.clone() });
        let stream_result = Arc::new(AtomicI32::new(0));
        let stream = {
            let (d, result) = (DevPtr(dev), stream_result.clone());
            std::thread::Builder::new()
                .name("fobos-rx".into())
                .spawn(move || {
                    let d = d;
                    // Blocks until the stream is cancelled or the device is
                    // lost; `ctx` then drops, which closes the channel.
                    let ret = unsafe {
                        ffi::fobos_rx_read_async(
                            d.0,
                            rx_callback,
                            &*ctx as *const StreamCtx as *mut c_void,
                            TRANSFER_COUNT,
                            TRANSFER_SAMPLES,
                        )
                    };
                    result.store(ret, Ordering::Relaxed);
                })
                .map_err(|e| SdrError::Device(format!("fobos stream thread: {e}")))?
        };
        std::mem::forget(guard);

        Ok(Self {
            dev,
            pump,
            sample_rate: rate as f64,
            center_freq_hz: cfg.center_freq_hz,
            ppm: cfg.ppm,
            info,
            stats,
            stream: Some(stream),
            stream_result,
            ddc,
            input: cfg.input,
            last_check: Instant::now(),
            warned: 0,
        })
    }

    /// Hardware revision, firmware and serial of the open unit.
    pub fn board_info(&self) -> &BoardInfo {
        &self.info
    }
}

fn board_info(dev: *mut ffi::Device) -> BoardInfo {
    let mut bufs = [[0 as c_char; INFO_LEN]; 5];
    let [hw, fw, man, product, serial] = &mut bufs;
    let ret = unsafe {
        ffi::fobos_rx_get_board_info(
            dev,
            hw.as_mut_ptr(),
            fw.as_mut_ptr(),
            man.as_mut_ptr(),
            product.as_mut_ptr(),
            serial.as_mut_ptr(),
        )
    };
    if ret != ffi::FOBOS_ERR_OK {
        return BoardInfo::default();
    }
    BoardInfo { hw_revision: cstr(hw), fw_version: cstr(fw), product: cstr(product), serial: cstr(serial) }
}

/// Tune the RF input to `center_hz` corrected by `ppm`. The library
/// refuses a frequency outside its band plan before it changes anything;
/// otherwise the synthesizers land within a few hundred hertz.
fn tune(dev: *mut ffi::Device, center_hz: u64, ppm: f64) -> Result<(), SdrError> {
    let want = crate::clock_corrected(center_hz as f64, ppm).round();
    check("set_frequency", unsafe { ffi::fobos_rx_set_frequency(dev, want, std::ptr::null_mut()) })
}

impl Drop for FobosIqSource {
    fn drop(&mut self) {
        let Some(stream) = self.stream.take() else { return };
        // `fobos_rx_cancel_async` only acts once the stream is running, so
        // repeat it until the thread has left the library's loop.
        let give_up = Instant::now() + Duration::from_secs(5);
        while !stream.is_finished() && Instant::now() < give_up {
            unsafe { ffi::fobos_rx_cancel_async(self.dev) };
            std::thread::sleep(Duration::from_millis(10));
        }
        if !stream.is_finished() {
            // The library never returned (a USB stack that stopped
            // answering). Closing the device under it would free memory it
            // is using; leave both rather than crash on the way out.
            eprintln!("fobos: the stream did not stop within 5 s; leaving the device open");
            return;
        }
        let _ = stream.join();
        // The stream thread's end closed the down-converter's input.
        if let Some((handle, _)) = self.ddc.take() {
            let _ = handle.join();
        }
        // libfobos 2.4.1 returns from a failed buffer allocation with the
        // stream still marked as starting, and its close then waits for it
        // forever. Leave the device open rather than hang on the way out.
        if self.stream_result.load(Ordering::Relaxed) == ERR_NO_MEM {
            eprintln!("fobos: the stream never started (out of memory); leaving the device open");
            return;
        }
        unsafe { ffi::fobos_rx_close(self.dev) };
    }
}

impl IqSource for FobosIqSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn center_freq_hz(&self) -> u64 {
        self.center_freq_hz
    }

    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        check_freq(self.input, center_hz)?;
        // An HF input: only the down-converter moves. Its thread holds the
        // gate while it converts a block, so once the queue is emptied
        // here nothing from the old centre can follow.
        if let Some((_, tune)) = &self.ddc {
            let _g = tune.gate.lock().unwrap_or_else(|e| e.into_inner());
            let center = crate::clock_corrected(center_hz as f64, self.ppm);
            tune.center.store(center.to_bits(), Ordering::Relaxed);
            self.pump.discard_queued();
            self.center_freq_hz = center_hz;
            return Ok(());
        }
        // Samples from before the retune must not pass as the new
        // frequency's: skip every transfer that completes while the control
        // requests run (as many as it takes), then the ones the radio had
        // already started, and drop what is already queued. (The
        // synthesizers' settling is the caller's to allow.) The gate orders
        // this against a callback between its check and its send; the
        // control requests themselves run outside it.
        let gate = || self.stats.gate.lock().unwrap_or_else(|e| e.into_inner());
        {
            let _g = gate();
            self.stats.skip.store(SKIP_ALL, Ordering::Relaxed);
        }
        if let Err(e) = tune(self.dev, center_hz, self.ppm) {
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
        // Warn once a second while transfers are being dropped, silent
        // when healthy.
        if self.last_check.elapsed() >= HEALTH_POLL {
            self.last_check = Instant::now();
            let now = self.stats.chan_dropped.load(Ordering::Relaxed);
            if let Some(msg) = new_losses(self.warned, now, self.stats.transfers.load(Ordering::Relaxed)) {
                eprintln!("{msg}");
            }
            self.warned = now;
        }
        match self.pump.read(buf) {
            // The library left its loop without being asked: the device was
            // unplugged, or USB transfers kept failing.
            Err(SdrError::EndOfStream) => {
                let ret = self.stream_result.load(Ordering::Relaxed);
                Err(SdrError::Device(format!(
                    "the Fobos SDR stopped streaming (unplugged?): {} ({ret})",
                    error_name(ret)
                )))
            }
            other => other,
        }
    }

    /// Samples in transfers dropped because the reader fell behind. What
    /// the radio itself drops when USB cannot keep up is not reported by
    /// libfobos, so it does not show here.
    fn stream_health(&self) -> Option<StreamHealth> {
        Some(health(&self.stats))
    }
}

/// The stream-health warning, when the drop counter grew since `last`.
fn new_losses(last: u64, now: u64, transfers: u64) -> Option<String> {
    (now > last).then(|| {
        format!("fobos stream WARNING: chan_dropped={now} samples over {transfers} transfers (new: +{})", now - last)
    })
}

fn health(s: &StreamStats) -> StreamHealth {
    let dropped = s.chan_dropped.load(Ordering::Relaxed);
    StreamHealth {
        dropped_samples: dropped,
        overruns: 0,
        detail: Some(format!("fobos transfers={}, chan_dropped={dropped}", s.transfers.load(Ordering::Relaxed))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // CI has a job with libfobos installed, which names it in XNG_FOBOS_LIB,
    // and one without.
    #[test]
    fn the_library_loads_and_lists_without_hardware() {
        match lib_version() {
            Ok(v) => assert!(v.starts_with(|c: char| c.is_ascii_digit()), "{v}"),
            Err(e) => {
                assert!(std::env::var_os(LIB_ENV).is_none(), "{e}");
                assert!(e.to_string().contains(LIB_NAME), "{e}");
            }
        }
        // No library is no Fobos SDRs, not an error.
        enumerate().expect("enumerate");
    }

    #[cfg(any(all(target_os = "linux", target_env = "gnu"), target_os = "macos"))]
    #[test]
    fn c_stdout_is_pointed_at_stderr() {
        extern "C" {
            #[cfg_attr(target_os = "macos", link_name = "__stdoutp")]
            static mut stdout: *mut c_void;
            #[cfg_attr(target_os = "macos", link_name = "__stderrp")]
            static mut stderr: *mut c_void;
        }
        library_chatter_to_stderr();
        library_chatter_to_stderr();
        assert!(unsafe { stdout == stderr && !stdout.is_null() });
    }

    #[test]
    fn opening_without_a_radio_says_so() {
        if !enumerate().unwrap().is_empty() {
            return; // a real unit is attached: nothing to check here
        }
        if require().is_err() {
            return; // the message is then load()'s, checked above
        }
        let cfg = FobosConfig {
            serial: None,
            input: FobosInput::Rf,
            sample_rate: 8e6,
            center_freq_hz: 131_550_000,
            gain: FobosGain::from_total(40.0),
            external_clock: false,
            ppm: 0.0,
        };
        let e = FobosIqSource::open(&cfg).err().expect("no device").to_string();
        assert!(e.contains("no Fobos SDR could be opened"), "{e}");
        let e = FobosIqSource::open(&FobosConfig { serial: Some("1234".into()), ..cfg }).err().unwrap().to_string();
        assert!(e.contains("no Fobos SDR with serial 1234 (found: none)"), "{e}");
    }

    #[test]
    fn rates_and_frequencies_outside_the_hardware_are_refused_before_it_is_opened() {
        use FobosInput::{Hf1, Hf2, Rf};
        for r in SAMPLE_RATES {
            assert_eq!(check_rate(Rf, r as f64).unwrap(), r);
        }
        let e = check_rate(Rf, 2_400_000.0).unwrap_err().to_string();
        assert!(e.contains("on the RF input") && e.contains("8, 10, 12.5, 16, 20, 25, 32, 40, 50, 80 MS/s"), "{e}");
        assert!(check_freq(Rf, 50_000_000).is_ok() && check_freq(Rf, 6_900_000_000).is_ok());
        let e = check_freq(Rf, 13_270_000).unwrap_err().to_string();
        assert!(e.contains("use an HF input: antenna=HF1"), "{e}");
        assert!(check_freq(Rf, 6_900_000_001).is_err());
        // The HF inputs: their own rates, each a whole fraction of the ADC
        // rate, and everything up to 25 MHz.
        for r in DIRECT_RATES {
            assert_eq!(check_rate(Hf1, r as f64).unwrap(), r);
            assert_eq!(DIRECT_ADC_RATE % r, 0, "{r}");
        }
        let e = check_rate(Hf2, 8e6).unwrap_err().to_string();
        assert!(e.contains("on an HF input") && e.contains("0.25, 0.4, 0.5, 1, 1.25, 2, 2.5 MS/s"), "{e}");
        assert!(check_freq(Hf1, 60_000).is_ok() && check_freq(Hf2, 25_000_000).is_ok());
        assert!(check_freq(Hf1, 131_550_000).unwrap_err().to_string().contains("up to 25 MHz"));
    }

    #[test]
    fn an_hf_input_is_one_channel_of_the_transfer_down_converted() {
        assert_eq!(one_channel(&[1.0, 2.0, 3.0, 4.0], 0), vec![1.0, 3.0]);
        assert_eq!(one_channel(&[1.0, 2.0, 3.0, 4.0], 1), vec![2.0, 4.0]);

        // HF2 carries 8927 kHz, HF1 something else; capture 1 MS/s wide.
        let fs = DIRECT_ADC_RATE as f64;
        let n = 100_000usize;
        let mut raw: Vec<f32> = (0..n)
            .flat_map(|i| {
                let t = std::f64::consts::TAU * i as f64 / fs;
                [0.2 * (t * 5e6).cos() as f32, 0.1 * (t * 8_927_000.0).cos() as f32]
            })
            .collect();
        let (real_tx, real_rx) = std::sync::mpsc::sync_channel(64);
        let (tx, mut pump) = sample_channel();
        let stats = Arc::new(StreamStats::default());
        let tune = Arc::new(DdcTune { center: AtomicU64::new(8.9e6f64.to_bits()), gate: Mutex::new(()) });
        let ddc = crate::realddc::RealDdc::new(fs, 50, 8.9e6);
        let worker = {
            let (t, st) = (tune.clone(), stats.clone());
            std::thread::spawn(move || ddc_thread(real_rx, tx, ddc, t, st))
        };
        let ctx = StreamCtx { sink: Sink::Real { tx: real_tx, channel: 1, decim: 50 }, stats: stats.clone() };
        unsafe { rx_callback(raw.as_mut_ptr(), n as u32, &ctx as *const StreamCtx as *mut c_void) };
        let mut out = vec![Complex::new(0.0f32, 0.0); n / 50];
        let mut got = 0;
        while got < out.len() {
            got += pump.read(&mut out[got..]).unwrap();
        }
        let tail = &out[200..];
        let level = (tail.iter().map(|x| x.norm_sqr()).sum::<f32>() / tail.len() as f32).sqrt();
        assert!((level - 0.1).abs() < 0.002, "HF2's carrier at its own level, HF1's 5 MHz gone: {level}");
        let rot: Complex<f32> = tail.windows(2).map(|w| w[1] * w[0].conj()).sum();
        let offset = rot.arg() as f64 / std::f64::consts::TAU * 1e6;
        assert!((offset - 27_000.0).abs() < 5.0, "{offset}");
        // The stream ending ends the down-converter, which ends the capture.
        drop(ctx);
        worker.join().unwrap();
        assert!(matches!(pump.read(&mut out), Err(SdrError::EndOfStream)));
    }

    #[test]
    fn a_serial_selects_its_index_by_its_tail() {
        let list = |s: &[&str], count| DeviceList { serials: s.iter().map(|s| s.to_string()).collect(), count };
        let found = list(&["0123ABCD", "0123EF01"], 2);
        assert_eq!(index_of(&found, "0123ef01").unwrap(), 1);
        assert_eq!(index_of(&found, "ABCD").unwrap(), 0);
        assert!(matches!(index_of(&found, "0123"), Err(SdrError::Device(_))), "not a tail");
        assert!(matches!(index_of(&list(&["A001", "B001"], 2), "001"), Err(SdrError::Config(_))));
        assert!(index_of(&found, "").is_err());
        // A unit with no readable serial left a hole: positions can't be trusted.
        let e = index_of(&list(&["0123EF01"], 2), "EF01").unwrap_err().to_string();
        assert!(e.contains("counted 2") && e.contains("named 1"), "{e}");
    }

    #[test]
    fn gains_snap_to_the_hardware_steps() {
        assert_eq!(FobosGain::from_stages(33.0, 62.0), FobosGain { lna: 3, vga: 31 });
        assert_eq!(FobosGain::from_stages(16.0, 21.0), FobosGain { lna: 2, vga: 10 });
        assert_eq!(FobosGain::from_stages(0.0, 0.0), FobosGain { lna: 1, vga: 0 });
        assert_eq!(FobosGain::from_stages(99.0, 99.0), FobosGain { lna: 3, vga: 31 });
        assert_eq!(FobosGain::from_stages(-5.0, -5.0), FobosGain { lna: 1, vga: 0 });
        assert_eq!(FobosGain { lna: 2, vga: 10 }.to_string(), "LNA 17 dB, VGA 20 dB");
        // 0 and 1 are the same LNA setting.
        assert_eq!(FobosGain { lna: 0, vga: 0 }.lna_db(), 0);
    }

    #[test]
    fn total_gain_fills_the_lna_then_the_vga() {
        assert_eq!(FobosGain::from_total(10.0), FobosGain { lna: 1, vga: 5 });
        assert_eq!(FobosGain::from_total(20.0), FobosGain { lna: 2, vga: 1 });
        assert_eq!(FobosGain::from_total(53.0), FobosGain { lna: 3, vga: 10 });
        assert_eq!(FobosGain::from_total(200.0), FobosGain { lna: 3, vga: 31 });
        assert_eq!(FobosGain::from_total(-3.0), FobosGain { lna: 1, vga: 0 });
    }

    #[test]
    fn float_pairs_become_samples() {
        assert_eq!(convert(&[0.5, -0.25, 1.0, 0.0]), vec![Complex::new(0.5, -0.25), Complex::new(1.0, 0.0)]);
        assert!(convert(&[]).is_empty());
    }

    #[test]
    fn a_retune_skips_every_transfer_until_it_returns_then_those_in_flight() {
        let skip = AtomicU64::new(0);
        assert!(!take_skip(&skip), "nothing to skip outside a retune");
        skip.store(SKIP_ALL, Ordering::Relaxed);
        assert!((0..1_000).all(|_| take_skip(&skip)));
        skip.store(IN_FLIGHT_TRANSFERS, Ordering::Relaxed);
        let skipped = (0..20).filter(|_| take_skip(&skip)).count() as u64;
        assert_eq!(skipped, IN_FLIGHT_TRANSFERS);
    }

    #[test]
    fn the_callback_queues_transfers_counts_drops_and_honours_a_retune() {
        let (tx, mut pump) = sample_channel();
        let stats = Arc::new(StreamStats::default());
        let ctx = StreamCtx { sink: Sink::Iq(tx), stats: stats.clone() };
        let p = &ctx as *const StreamCtx as *mut c_void;
        let mut raw = [0.25f32, -0.5, 0.75, 1.0];
        let mut call = || unsafe { rx_callback(raw.as_mut_ptr(), 2, p) };
        call();
        let mut buf = [Complex::new(0.0f32, 0.0); 4];
        assert_eq!(pump.read(&mut buf).unwrap(), 2);
        assert_eq!(buf[..2], [Complex::new(0.25, -0.5), Complex::new(0.75, 1.0)]);
        // A retune in progress: nothing is queued, nothing counts as lost.
        stats.skip.store(1, Ordering::Relaxed);
        call();
        assert_eq!(stats.transfers.load(Ordering::Relaxed), 1);
        // A reader that stopped reading: the channel fills, the rest drop.
        for _ in 0..70 {
            call();
        }
        let h = health(&stats);
        assert_eq!(h.dropped_samples, 2 * (70 - 64));
        assert!(h.detail.unwrap().contains("chan_dropped=12"));
    }

    #[test]
    fn a_loss_warns_once_not_forever() {
        assert_eq!(new_losses(0, 0, 100), None);
        let w = new_losses(0, 262_144, 200).expect("drops warn");
        assert!(w.contains("chan_dropped=262144") && w.contains("(new: +262144)"), "{w}");
        assert_eq!(new_losses(262_144, 262_144, 300), None);
    }
}
