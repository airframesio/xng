//! Native SDRplay RSP capture through SDRplay's own API (version 3.x), with
//! no SoapySDR and no SoapySDRPlay3 module in between.
//!
//! SDRplay's API is proprietary: xng ships none of it. The library
//! (`libsdrplay_api`) is **loaded at run time**, so a build with this
//! feature needs nothing of SDRplay's to compile or to start, and reports
//! what to install when an RSP is asked for and the library is missing. The
//! declarations in [`ffi`] are written from SDRplay's published API
//! (`sdrplay_api*.h`, API 3.15); see PROVENANCE.md.
//!
//! The API talks to SDRplay's background service (`sdrplay_apiService`),
//! which owns the radios; it must be running, as for every other program
//! that uses an RSP.
//!
//! What the native route gives over SoapySDRPlay3:
//! - **Any sample rate from 62.5 kS/s to 10.66 MS/s**, not a fixed list: the
//!   ADC runs at the requested rate times a power-of-two decimation.
//! - **Loss counts.** The API numbers every sample, so gaps in the numbering
//!   and transfers dropped because the reader fell behind are counted and
//!   reported through [`crate::IqSource::stream_health`].
//! - **Overload reports.** The radio's ADC overload events are counted and
//!   logged, with the gain setting to change.
//! - **Retunes that know when they took effect**: the API flags the first
//!   packet at the new frequency, and everything before it is dropped.
//!
//! Only single-tuner operation is supported. An RSPduo opens one tuner
//! (chosen by `antenna`); its dual-tuner and master/slave modes stay with
//! SoapySDR.

use crate::pump::{SamplePump, sample_channel};
use crate::{IqSource, SdrError, StreamHealth};
use num_complex::Complex;
use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Declarations of SDRplay API 3.x, as its headers publish them.
#[allow(non_snake_case, dead_code)]
pub(crate) mod ffi {
    use std::os::raw::{c_char, c_double, c_float, c_int, c_uchar, c_uint, c_ushort, c_void};

    pub const MAX_DEVICES: usize = 16;
    pub const MAX_SER_NO_LEN: usize = 64;

    // hwVer
    pub const RSP1_ID: u8 = 1;
    pub const RSP1A_ID: u8 = 255;
    pub const RSP2_ID: u8 = 2;
    pub const RSPDUO_ID: u8 = 3;
    pub const RSPDX_ID: u8 = 4;
    pub const RSP1B_ID: u8 = 6;
    pub const RSPDXR2_ID: u8 = 7;

    // sdrplay_api_ErrT
    pub type ErrT = c_int;
    pub const SUCCESS: ErrT = 0;
    pub const SERVICE_NOT_RESPONDING: ErrT = 14;

    // sdrplay_api_ReasonForUpdateT
    pub const UPDATE_NONE: c_uint = 0;
    pub const UPDATE_TUNER_FRF: c_uint = 0x0002_0000;
    pub const UPDATE_CTRL_OVERLOAD_MSG_ACK: c_uint = 0x0400_0000;
    // sdrplay_api_ReasonForUpdateExtension1T
    pub const UPDATE_EXT1_NONE: c_uint = 0;

    // sdrplay_api_TunerSelectT
    pub const TUNER_NEITHER: c_int = 0;
    pub const TUNER_A: c_int = 1;
    pub const TUNER_B: c_int = 2;

    // sdrplay_api_RspDuoModeT
    pub const DUO_SINGLE_TUNER: c_int = 1;

    // sdrplay_api_If_kHzT
    pub const IF_ZERO: c_int = 0;
    pub const IF_1_620: c_int = 1620;

    // sdrplay_api_AgcControlT
    pub const AGC_DISABLE: c_int = 0;
    pub const AGC_CTRL_EN: c_int = 4;

    // sdrplay_api_Rsp2_AntennaSelectT / AmPortSelectT
    pub const RSP2_ANTENNA_A: c_int = 5;
    pub const RSP2_ANTENNA_B: c_int = 6;
    pub const AMPORT_1: c_int = 1; // Hi-Z (RSP2 and RSPduo tuner 1)
    pub const AMPORT_2: c_int = 0;

    // sdrplay_api_EventT
    pub const EVENT_GAIN_CHANGE: c_int = 0;
    pub const EVENT_POWER_OVERLOAD_CHANGE: c_int = 1;
    pub const EVENT_DEVICE_REMOVED: c_int = 2;
    pub const EVENT_RSPDUO_MODE_CHANGE: c_int = 3;
    pub const EVENT_DEVICE_FAILURE: c_int = 4;
    // sdrplay_api_PowerOverloadCbEventIdT
    pub const OVERLOAD_DETECTED: c_int = 0;

    // sdrplay_api_DbgLvl_t
    pub const DBG_DISABLE: c_int = 0;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct DeviceT {
        pub SerNo: [c_char; MAX_SER_NO_LEN],
        pub hwVer: c_uchar,
        pub tuner: c_int,
        pub rspDuoMode: c_int,
        pub valid: c_uchar,
        pub rspDuoSampleFreq: c_double,
        pub dev: *mut c_void,
    }

    #[repr(C)]
    pub struct DeviceParamsT {
        pub devParams: *mut DevParamsT,
        pub rxChannelA: *mut RxChannelParamsT,
        pub rxChannelB: *mut RxChannelParamsT,
    }

    #[repr(C)]
    pub struct FsFreqT {
        pub fsHz: c_double,
        pub syncUpdate: c_uchar,
        pub reCal: c_uchar,
    }

    #[repr(C)]
    pub struct SyncUpdateT {
        pub sampleNum: c_uint,
        pub period: c_uint,
    }

    #[repr(C)]
    pub struct ResetFlagsT {
        pub resetGainUpdate: c_uchar,
        pub resetRfUpdate: c_uchar,
        pub resetFsUpdate: c_uchar,
    }

    #[repr(C)]
    pub struct Rsp1aParamsT {
        pub rfNotchEnable: c_uchar,
        pub rfDabNotchEnable: c_uchar,
    }

    #[repr(C)]
    pub struct Rsp2ParamsT {
        pub extRefOutputEn: c_uchar,
    }

    #[repr(C)]
    pub struct RspDuoParamsT {
        pub extRefOutputEn: c_int,
    }

    #[repr(C)]
    pub struct RspDxParamsT {
        pub hdrEnable: c_uchar,
        pub biasTEnable: c_uchar,
        pub antennaSel: c_int,
        pub rfNotchEnable: c_uchar,
        pub rfDabNotchEnable: c_uchar,
    }

    #[repr(C)]
    pub struct DevParamsT {
        pub ppm: c_double,
        pub fsFreq: FsFreqT,
        pub syncUpdate: SyncUpdateT,
        pub resetFlags: ResetFlagsT,
        pub mode: c_int,
        pub samplesPerPkt: c_uint,
        pub rsp1aParams: Rsp1aParamsT,
        pub rsp2Params: Rsp2ParamsT,
        pub rspDuoParams: RspDuoParamsT,
        pub rspDxParams: RspDxParamsT,
    }

    #[repr(C)]
    pub struct GainValuesT {
        pub curr: c_float,
        pub max: c_float,
        pub min: c_float,
    }

    #[repr(C)]
    pub struct GainT {
        pub gRdB: c_int,
        pub LNAstate: c_uchar,
        pub syncUpdate: c_uchar,
        pub minGr: c_int,
        pub gainVals: GainValuesT,
    }

    #[repr(C)]
    pub struct RfFreqT {
        pub rfHz: c_double,
        pub syncUpdate: c_uchar,
    }

    #[repr(C)]
    pub struct DcOffsetTunerT {
        pub dcCal: c_uchar,
        pub speedUp: c_uchar,
        pub trackTime: c_int,
        pub refreshRateTime: c_int,
    }

    #[repr(C)]
    pub struct TunerParamsT {
        pub bwType: c_int,
        pub ifType: c_int,
        pub loMode: c_int,
        pub gain: GainT,
        pub rfFreq: RfFreqT,
        pub dcOffsetTuner: DcOffsetTunerT,
    }

    #[repr(C)]
    pub struct DcOffsetT {
        pub DCenable: c_uchar,
        pub IQenable: c_uchar,
    }

    #[repr(C)]
    pub struct DecimationT {
        pub enable: c_uchar,
        pub decimationFactor: c_uchar,
        pub wideBandSignal: c_uchar,
    }

    #[repr(C)]
    pub struct AgcT {
        pub enable: c_int,
        pub setPoint_dBfs: c_int,
        pub attack_ms: c_ushort,
        pub decay_ms: c_ushort,
        pub decay_delay_ms: c_ushort,
        pub decay_threshold_dB: c_ushort,
        pub syncUpdate: c_int,
    }

    #[repr(C)]
    pub struct ControlParamsT {
        pub dcOffset: DcOffsetT,
        pub decimation: DecimationT,
        pub agc: AgcT,
        pub adsbMode: c_int,
    }

    #[repr(C)]
    pub struct Rsp1aTunerParamsT {
        pub biasTEnable: c_uchar,
    }

    #[repr(C)]
    pub struct Rsp2TunerParamsT {
        pub biasTEnable: c_uchar,
        pub amPortSel: c_int,
        pub antennaSel: c_int,
        pub rfNotchEnable: c_uchar,
    }

    #[repr(C)]
    pub struct RspDuoResetSlaveFlagsT {
        pub resetGainUpdate: c_uchar,
        pub resetRfUpdate: c_uchar,
    }

    #[repr(C)]
    pub struct RspDuoTunerParamsT {
        pub biasTEnable: c_uchar,
        pub tuner1AmPortSel: c_int,
        pub tuner1AmNotchEnable: c_uchar,
        pub rfNotchEnable: c_uchar,
        pub rfDabNotchEnable: c_uchar,
        pub resetSlaveFlags: RspDuoResetSlaveFlagsT,
    }

    #[repr(C)]
    pub struct RspDxTunerParamsT {
        pub hdrBw: c_int,
    }

    #[repr(C)]
    pub struct RxChannelParamsT {
        pub tunerParams: TunerParamsT,
        pub ctrlParams: ControlParamsT,
        pub rsp1aTunerParams: Rsp1aTunerParamsT,
        pub rsp2TunerParams: Rsp2TunerParamsT,
        pub rspDuoTunerParams: RspDuoTunerParamsT,
        pub rspDxTunerParams: RspDxTunerParamsT,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct GainCbParamT {
        pub gRdB: c_uint,
        pub lnaGRdB: c_uint,
        pub currGain: c_double,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub union EventParamsT {
        pub gainParams: GainCbParamT,
        /// `powerOverloadParams.powerOverloadChangeType` and
        /// `rspDuoModeParams.modeChangeType`: one enum each.
        pub change_type: c_int,
    }

    #[repr(C)]
    pub struct StreamCbParamsT {
        pub firstSampleNum: c_uint,
        pub grChanged: c_int,
        pub rfChanged: c_int,
        pub fsChanged: c_int,
        pub numSamples: c_uint,
    }

    pub type StreamCallback = unsafe extern "C" fn(
        xi: *mut i16,
        xq: *mut i16,
        params: *mut StreamCbParamsT,
        numSamples: c_uint,
        reset: c_uint,
        cbContext: *mut c_void,
    );
    pub type EventCallback =
        unsafe extern "C" fn(eventId: c_int, tuner: c_int, params: *mut EventParamsT, cbContext: *mut c_void);

    #[repr(C)]
    pub struct CallbackFnsT {
        pub StreamACbFn: StreamCallback,
        pub StreamBCbFn: StreamCallback,
        pub EventCbFn: EventCallback,
    }

    #[repr(C)]
    pub struct ErrorInfoT {
        pub file: [c_char; 256],
        pub function: [c_char; 256],
        pub line: c_int,
        pub message: [c_char; 1024],
    }

    /// The API functions xng calls, resolved from the loaded library.
    pub struct Api {
        pub Open: unsafe extern "C" fn() -> ErrT,
        pub Close: unsafe extern "C" fn() -> ErrT,
        pub ApiVersion: unsafe extern "C" fn(*mut c_float) -> ErrT,
        pub LockDeviceApi: unsafe extern "C" fn() -> ErrT,
        pub UnlockDeviceApi: unsafe extern "C" fn() -> ErrT,
        pub GetDevices: unsafe extern "C" fn(*mut DeviceT, *mut c_uint, c_uint) -> ErrT,
        pub SelectDevice: unsafe extern "C" fn(*mut DeviceT) -> ErrT,
        pub ReleaseDevice: unsafe extern "C" fn(*mut DeviceT) -> ErrT,
        pub GetErrorString: unsafe extern "C" fn(ErrT) -> *const c_char,
        pub GetLastError: unsafe extern "C" fn(*mut DeviceT) -> *mut ErrorInfoT,
        pub DebugEnable: unsafe extern "C" fn(*mut c_void, c_int) -> ErrT,
        pub GetDeviceParams: unsafe extern "C" fn(*mut c_void, *mut *mut DeviceParamsT) -> ErrT,
        pub Init: unsafe extern "C" fn(*mut c_void, *mut CallbackFnsT, *mut c_void) -> ErrT,
        pub Uninit: unsafe extern "C" fn(*mut c_void) -> ErrT,
        pub Update: unsafe extern "C" fn(*mut c_void, c_int, c_uint, c_uint) -> ErrT,
    }
}

/// Where to get SDRplay's API.
pub const INSTALL_HINT: &str = "SDRplay's API is not installed (or not found). Install it from \
https://www.sdrplay.com/api/ and make sure its service is running; set XNG_SDRPLAY_API to the \
library's full path if it lives somewhere unusual";

/// The API version these declarations were written from.
pub const API_VERSION: f32 = 3.15;

/// Lowest and highest ADC rates the API accepts, Hz.
pub const FS_MIN_HZ: f64 = 2_000_000.0;
pub const FS_MAX_HZ: f64 = 10_660_000.0;
/// Lowest output rate: the lowest ADC rate through the API's deepest
/// decimation (32).
pub const RATE_MIN_HZ: f64 = FS_MIN_HZ / 32.0;
/// Tuning range of the RSP family, Hz (1 kHz .. 2 GHz).
pub const FREQ_MIN_HZ: u64 = 1_000;
pub const FREQ_MAX_HZ: u64 = 2_000_000_000;
/// IF gain reduction range, dB.
pub const IFGR_MIN: i32 = 20;
pub const IFGR_MAX: i32 = 59;

/// Library file names to try, in order.
fn library_candidates() -> Vec<std::path::PathBuf> {
    let mut v: Vec<std::path::PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("XNG_SDRPLAY_API").filter(|p| !p.is_empty()) {
        // An explicit path is the only one tried: a typo should fail, not
        // quietly load some other copy.
        return vec![p.into()];
    }
    #[cfg(target_os = "windows")]
    {
        let arch = if cfg!(target_arch = "x86_64") {
            "x64"
        } else if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "x86"
        };
        // Absolute paths first: no search of the working directory.
        for var in ["ProgramFiles", "ProgramW6432"] {
            if let Some(pf) = std::env::var_os(var) {
                v.push(std::path::Path::new(&pf).join("SDRplay").join("API").join(arch).join("sdrplay_api.dll"));
            }
        }
    }
    #[cfg(target_os = "macos")]
    for name in [
        "libsdrplay_api.dylib",
        "/usr/local/lib/libsdrplay_api.dylib",
        "/usr/local/lib/libsdrplay_api.so.3",
        "/usr/local/lib/libsdrplay_api.so",
    ] {
        v.push(name.into());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    for name in [
        "libsdrplay_api.so.3",
        "libsdrplay_api.so",
        "/usr/local/lib/libsdrplay_api.so.3",
        "/usr/local/lib/libsdrplay_api.so",
    ] {
        v.push(name.into());
    }
    v
}

fn load() -> Result<ffi::Api, String> {
    let mut tried = Vec::new();
    for path in library_candidates() {
        // SAFETY: loading SDRplay's API library runs its initialisers, as
        // linking against it would.
        match unsafe { libloading::Library::new(&path) } {
            Ok(lib) => {
                let api = unsafe { resolve(&lib) }.map_err(|e| format!("{}: {e}", path.display()))?;
                // The function pointers must outlive every use: keep the
                // library loaded for the life of the process.
                std::mem::forget(lib);
                return Ok(api);
            }
            Err(_) => tried.push(path.display().to_string()),
        }
    }
    Err(format!("{INSTALL_HINT} (tried {})", tried.join(", ")))
}

unsafe fn resolve(lib: &libloading::Library) -> Result<ffi::Api, String> {
    macro_rules! sym {
        ($name:literal) => {
            *lib.get(concat!("sdrplay_api_", $name, "\0").as_bytes())
                .map_err(|e| format!("missing sdrplay_api_{}: {e}", $name))?
        };
    }
    Ok(ffi::Api {
        Open: sym!("Open"),
        Close: sym!("Close"),
        ApiVersion: sym!("ApiVersion"),
        LockDeviceApi: sym!("LockDeviceApi"),
        UnlockDeviceApi: sym!("UnlockDeviceApi"),
        GetDevices: sym!("GetDevices"),
        SelectDevice: sym!("SelectDevice"),
        ReleaseDevice: sym!("ReleaseDevice"),
        GetErrorString: sym!("GetErrorString"),
        GetLastError: sym!("GetLastError"),
        DebugEnable: sym!("DebugEnable"),
        GetDeviceParams: sym!("GetDeviceParams"),
        Init: sym!("Init"),
        Uninit: sym!("Uninit"),
        Update: sym!("Update"),
    })
}

fn api() -> Result<&'static ffi::Api, SdrError> {
    static API: OnceLock<Result<ffi::Api, String>> = OnceLock::new();
    API.get_or_init(load).as_ref().map_err(|e| SdrError::Device(e.clone()))
}

/// Whether SDRplay's API library can be loaded on this machine.
pub fn available() -> bool {
    api().is_ok()
}

fn err_name(api: &ffi::Api, err: ffi::ErrT) -> String {
    // SAFETY: returns a static NUL-terminated string (or null).
    let p = unsafe { (api.GetErrorString)(err) };
    if p.is_null() {
        return format!("error {err}");
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().trim_start_matches("sdrplay_api_").to_owned()
}

/// The API's own account of its last failure on `dev`, when it has one.
fn last_error(api: &ffi::Api, dev: &mut ffi::DeviceT) -> Option<String> {
    // SAFETY: `dev` is a selected device; the API returns null or a pointer
    // to its own storage.
    let info = unsafe { (api.GetLastError)(dev) };
    if info.is_null() {
        return None;
    }
    let msg = unsafe { CStr::from_ptr((*info).message.as_ptr()) }.to_string_lossy().trim().to_owned();
    (!msg.is_empty()).then_some(msg)
}

/// One open of the API for the process, shared by every user and closed
/// with the last (`sdrplay_api_Open` is once per process).
struct Session {
    api: &'static ffi::Api,
    version: f32,
}

static SESSIONS: Mutex<usize> = Mutex::new(0);
static VERSION: Mutex<f32> = Mutex::new(0.0);

impl Session {
    fn open() -> Result<Self, SdrError> {
        let api = api()?;
        let mut n = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
        let mut version = VERSION.lock().unwrap_or_else(|e| e.into_inner());
        if *n == 0 {
            // SAFETY: plain calls into the loaded API.
            let err = unsafe { (api.Open)() };
            if err != ffi::SUCCESS {
                return Err(SdrError::Device(format!(
                    "the SDRplay API did not open ({}): is its service (sdrplay_apiService) running?",
                    err_name(api, err)
                )));
            }
            let mut v = 0.0f32;
            let err = unsafe { (api.ApiVersion)(&mut v) };
            if err != ffi::SUCCESS || v < 3.0 || v >= 4.0 {
                unsafe { (api.Close)() };
                return Err(SdrError::Device(format!(
                    "SDRplay API version {v:.2} is not a 3.x API (xng needs 3.07 or later)"
                )));
            }
            if v + 0.001 < API_VERSION {
                tracing::warn!(
                    "SDRplay API {v:.2} is older than the {API_VERSION:.2} xng was written against; update it from https://www.sdrplay.com/api/ if the radio misbehaves"
                );
            }
            *version = v;
        }
        *n += 1;
        Ok(Self { api, version: *version })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let mut n = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
        *n -= 1;
        if *n == 0 {
            // SAFETY: the last user is gone.
            unsafe { (self.api.Close)() };
        }
    }
}

/// Holds `sdrplay_api_LockDeviceApi` for device listing and selection.
struct ApiLock(&'static ffi::Api);

impl ApiLock {
    fn take(api: &'static ffi::Api) -> Result<Self, SdrError> {
        // SAFETY: plain call.
        let err = unsafe { (api.LockDeviceApi)() };
        if err != ffi::SUCCESS {
            return Err(SdrError::Device(format!("sdrplay LockDeviceApi: {}", err_name(api, err))));
        }
        Ok(Self(api))
    }
}

impl Drop for ApiLock {
    fn drop(&mut self) {
        unsafe { (self.0.UnlockDeviceApi)() };
    }
}

/// An RSP model, from the API's hardware version byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    Rsp1,
    Rsp1A,
    Rsp1B,
    Rsp2,
    RspDuo,
    RspDx,
    RspDxR2,
    Unknown(u8),
}

impl Model {
    pub fn from_hw_ver(hw: u8) -> Self {
        match hw {
            ffi::RSP1_ID => Self::Rsp1,
            ffi::RSP1A_ID => Self::Rsp1A,
            ffi::RSP1B_ID => Self::Rsp1B,
            ffi::RSP2_ID => Self::Rsp2,
            ffi::RSPDUO_ID => Self::RspDuo,
            ffi::RSPDX_ID => Self::RspDx,
            ffi::RSPDXR2_ID => Self::RspDxR2,
            other => Self::Unknown(other),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Rsp1 => "RSP1",
            Self::Rsp1A => "RSP1A",
            Self::Rsp1B => "RSP1B",
            Self::Rsp2 => "RSP2",
            Self::RspDuo => "RSPduo",
            Self::RspDx => "RSPdx",
            Self::RspDxR2 => "RSPdx-R2",
            Self::Unknown(_) => "RSP",
        }
    }

    /// Highest LNA state (`gain.RFGR`) on any band. Some bands have fewer;
    /// the API then refuses the state.
    pub fn max_lna_state(self) -> u8 {
        match self {
            Self::Rsp1 => 3,
            Self::Rsp2 => 8,
            Self::Rsp1A | Self::Rsp1B | Self::RspDuo => 9,
            Self::RspDx | Self::RspDxR2 => 27,
            Self::Unknown(_) => 27,
        }
    }

    /// The antenna port names, as SoapySDRPlay3 names them.
    pub fn antennas(self) -> &'static [&'static str] {
        match self {
            Self::Rsp2 => &["Antenna A", "Antenna B", "Hi-Z"],
            Self::RspDx | Self::RspDxR2 => &["Antenna A", "Antenna B", "Antenna C"],
            Self::RspDuo => &["Tuner 1 50 ohm", "Tuner 1 Hi-Z", "Tuner 2 50 ohm"],
            _ => &["RX"],
        }
    }
}

/// An RSP the API can see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub serial: String,
    pub model: Model,
}

fn serial_of(d: &ffi::DeviceT) -> String {
    let bytes: Vec<u8> = d.SerNo.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn devices(api: &'static ffi::Api, _lock: &ApiLock) -> Result<Vec<ffi::DeviceT>, SdrError> {
    // SAFETY: an all-zero DeviceT is a valid (empty) value; GetDevices fills
    // at most MAX_DEVICES entries and reports how many.
    let mut devs: [ffi::DeviceT; ffi::MAX_DEVICES] = unsafe { std::mem::zeroed() };
    let mut n: std::os::raw::c_uint = 0;
    let err = unsafe { (api.GetDevices)(devs.as_mut_ptr(), &mut n, ffi::MAX_DEVICES as _) };
    if err != ffi::SUCCESS {
        return Err(SdrError::Device(format!("sdrplay GetDevices: {}", err_name(api, err))));
    }
    Ok(devs[..(n as usize).min(ffi::MAX_DEVICES)].iter().copied().filter(|d| d.valid != 0).collect())
}

/// The RSPs connected and free to open.
pub fn enumerate() -> Result<Vec<DeviceInfo>, SdrError> {
    let session = Session::open()?;
    let lock = ApiLock::take(session.api)?;
    Ok(devices(session.api, &lock)?
        .iter()
        .map(|d| DeviceInfo { serial: serial_of(d), model: Model::from_hw_ver(d.hwVer) })
        .collect())
}

/// Version of the installed API (opens it briefly).
pub fn api_version() -> Result<f32, SdrError> {
    Ok(Session::open()?.version)
}

/// How the radio produces an output rate: the ADC rate, the API's
/// decimation, and whether the tuner runs low-IF.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RatePlan {
    /// ADC sample rate, Hz (`fsHz`).
    pub fs_hz: f64,
    /// Power-of-two decimation, 1 (off) to 32.
    pub decimation: u8,
    /// Low-IF (1620 kHz, the ADC at 6 MS/s, down-converted by the API to
    /// 2 MS/s) rather than zero-IF.
    pub low_if: bool,
}

/// The plan for an output rate. The rates SoapySDRPlay3 serves low-IF
/// (2 MS/s and its halves down to 62.5 kS/s) are served the same way here,
/// so a capture looks the same through either backend; every other rate is
/// zero-IF, the ADC at the rate times the smallest decimation that brings it
/// to 2 MS/s or more.
pub fn rate_plan(rate: f64) -> Result<RatePlan, SdrError> {
    let bad = || {
        SdrError::Config(format!(
            "an RSP can't sample at {rate} S/s: rates run from {RATE_MIN_HZ} S/s to {FS_MAX_HZ} S/s"
        ))
    };
    if !rate.is_finite() || rate < RATE_MIN_HZ - 0.5 || rate > FS_MAX_HZ + 0.5 {
        return Err(bad());
    }
    for (i, dec) in [1u8, 2, 4, 8, 16, 32].into_iter().enumerate() {
        if (rate - 2_000_000.0 / f64::from(1u32 << i)).abs() < 0.5 {
            return Ok(RatePlan { fs_hz: 6_000_000.0, decimation: dec, low_if: true });
        }
    }
    for dec in [1u8, 2, 4, 8, 16, 32] {
        let fs = rate * f64::from(dec);
        if fs >= FS_MIN_HZ {
            return if fs <= FS_MAX_HZ { Ok(RatePlan { fs_hz: fs, decimation: dec, low_if: false }) } else { Err(bad()) };
        }
    }
    Err(bad())
}

/// IF filter widths the tuner has, kHz (`sdrplay_api_Bw_MHzT`).
const BANDWIDTHS_KHZ: [i32; 8] = [200, 300, 600, 1536, 5000, 6000, 7000, 8000];

/// The IF filter for a width in Hz: the widest no wider than it (the
/// narrowest when even that is wider). With no `bandwidth=` the width is
/// the output rate, so nothing outside the capture folds into it.
pub fn bandwidth_khz(width_hz: f64) -> i32 {
    BANDWIDTHS_KHZ.iter().copied().filter(|&k| f64::from(k) * 1000.0 <= width_hz + 0.5).last().unwrap_or(BANDWIDTHS_KHZ[0])
}

/// ADC resolution at an ADC rate, bits (the MSi2500's, per SDRplay).
pub fn adc_bits(fs_hz: f64) -> u8 {
    if fs_hz <= 6_048_000.0 {
        14
    } else if fs_hz <= 8_064_000.0 {
        12
    } else if fs_hz <= 9_216_000.0 {
        10
    } else {
        8
    }
}

/// What to open and how to set it up.
#[derive(Clone, Debug, Default)]
pub struct SdrplayConfig {
    /// Serial number; `None` opens the first free RSP.
    pub serial: Option<String>,
    pub sample_rate: f64,
    pub center_freq_hz: u64,
    /// IF gain reduction in dB (20..59, more is *less* gain). `None` leaves
    /// it to the IF AGC.
    pub if_gr_db: Option<i32>,
    /// LNA state (0 is the most RF gain; the count depends on model and
    /// band). `None` keeps the API's default, 0.
    pub lna_state: Option<u8>,
    /// AGC set point, dBFS; `None` is -30 (SoapySDRPlay3's).
    pub agc_setpoint_dbfs: Option<i32>,
    /// Antenna port, by SoapySDRPlay3's names (see [`Model::antennas`]).
    pub antenna: Option<String>,
    /// IF filter width, Hz; `None` fits it to the sample rate.
    pub bandwidth_hz: Option<f64>,
    /// Bias tee.
    pub bias: bool,
    /// Frequency correction in ppm, passed to the API as given (as
    /// SoapySDRPlay3 passes it).
    pub ppm: f64,
    /// Broadcast FM/AM notch filter.
    pub rf_notch: bool,
    /// DAB notch filter (RSP1A/1B, RSPduo, RSPdx).
    pub dab_notch: bool,
    /// HDR mode (RSPdx, below 2 MHz).
    pub hdr: bool,
    /// IQ imbalance correction; DC offset correction is always on.
    pub iq_correction: bool,
}

impl SdrplayConfig {
    pub fn new(sample_rate: f64, center_freq_hz: u64) -> Self {
        Self { sample_rate, center_freq_hz, iq_correction: true, ..Self::default() }
    }
}

/// An antenna name to the port it selects, forgiving case and the short
/// forms `A`, `B`, `C`, `Hi-Z`.
fn antenna_index(model: Model, name: &str) -> Result<usize, SdrError> {
    let names = model.antennas();
    let norm = |s: &str| s.to_ascii_lowercase().replace([' ', '-', '_'], "");
    let want = norm(name);
    let hit = names.iter().position(|n| {
        let full = norm(n);
        full == want || full.strip_prefix("antenna") == Some(want.as_str())
    });
    hit.ok_or_else(|| {
        SdrError::Config(format!("the {} has no antenna '{name}': use {}", model.name(), names.join(", ")))
    })
}

#[derive(Default)]
struct StreamStats {
    packets: AtomicU64,
    /// Samples in packets dropped this side because the reader fell behind.
    chan_dropped: AtomicU64,
    /// Samples missing from the API's own numbering.
    api_dropped: AtomicU64,
    /// ADC overload events.
    overloads: AtomicU64,
    /// Set by a retune: packets are dropped until the API flags the first
    /// at the new frequency.
    await_rf: AtomicBool,
    /// Held by the callback from its retune check through its send, and by
    /// a retune while it raises `await_rf` and empties the queue.
    gate: Mutex<()>,
    /// The radio was unplugged or failed.
    gone: AtomicBool,
    /// Sample number expected next, and how many packets in a row have
    /// arrived exactly on it (see [`SampleCounter`]).
    counter: Mutex<SampleCounter>,
    /// Last gain reduction the AGC reported, dB (IF) and dB (LNA).
    if_gr: AtomicU32,
    lna_gr: AtomicU32,
}

/// Follows the API's sample numbering to count samples it lost.
///
/// Each packet carries the number of its first sample. Gaps are counted only
/// once the numbering has proved itself with a run of packets that each
/// began exactly where the last ended, so an API that numbers differently
/// (or restarts its count) produces no false losses.
#[derive(Default)]
struct SampleCounter {
    next: Option<u32>,
    run: u32,
    proven: bool,
}

impl SampleCounter {
    /// Packets in sequence needed before a gap is believed.
    const PROOF: u32 = 16;
    /// A gap larger than this is a restart of the numbering, not a loss.
    const MAX_GAP: u32 = 1 << 26;

    /// Take one packet; returns the samples lost just before it.
    fn take(&mut self, first: u32, count: u32, reset: bool) -> u64 {
        let mut lost = 0;
        match self.next {
            Some(next) if !reset => {
                let gap = first.wrapping_sub(next);
                if gap == 0 {
                    self.run = self.run.saturating_add(1);
                    self.proven |= self.run >= Self::PROOF;
                } else {
                    if self.proven && gap <= Self::MAX_GAP {
                        lost = u64::from(gap);
                    } else {
                        self.proven = false;
                    }
                    self.run = 0;
                }
            }
            _ => self.run = 0,
        }
        self.next = Some(first.wrapping_add(count));
        lost
    }
}

struct StreamCtx {
    tx: SyncSender<Vec<Complex<f32>>>,
    stats: Arc<StreamStats>,
    api: &'static ffi::Api,
    dev: *mut c_void,
    tuner: std::os::raw::c_int,
}

/// 16-bit I and Q arrays to `Complex<f32>` in [-1, 1).
fn convert(xi: &[i16], xq: &[i16], out: &mut Vec<Complex<f32>>) {
    const SCALE: f32 = 1.0 / 32768.0;
    out.extend(xi.iter().zip(xq).map(|(&i, &q)| Complex::new(f32::from(i) * SCALE, f32::from(q) * SCALE)));
}

unsafe extern "C" fn stream_callback(
    xi: *mut i16,
    xq: *mut i16,
    params: *mut ffi::StreamCbParamsT,
    num_samples: std::os::raw::c_uint,
    reset: std::os::raw::c_uint,
    cb_context: *mut c_void,
) {
    if cb_context.is_null() || xi.is_null() || xq.is_null() || num_samples == 0 {
        return;
    }
    let ctx = &*(cb_context as *const StreamCtx);
    let stats = &ctx.stats;
    let n = num_samples as usize;
    let (first, rf_changed) = if params.is_null() { (None, false) } else { (Some((*params).firstSampleNum), (*params).rfChanged != 0) };

    if let Some(first) = first {
        let lost = stats.counter.lock().unwrap_or_else(|e| e.into_inner()).take(first, num_samples, reset != 0);
        if lost > 0 {
            stats.api_dropped.fetch_add(lost, Ordering::Relaxed);
        }
    }

    let _gate = stats.gate.lock().unwrap_or_else(|e| e.into_inner());
    // Captured before a retune took effect: discard, not a loss.
    if stats.await_rf.load(Ordering::Relaxed) {
        if !rf_changed {
            return;
        }
        stats.await_rf.store(false, Ordering::Relaxed);
    }
    let mut out = Vec::with_capacity(n);
    convert(std::slice::from_raw_parts(xi, n), std::slice::from_raw_parts(xq, n), &mut out);
    stats.packets.fetch_add(1, Ordering::Relaxed);
    // Never block the API's thread: count what a slow reader loses.
    if ctx.tx.try_send(out).is_err() {
        stats.chan_dropped.fetch_add(n as u64, Ordering::Relaxed);
    }
}

unsafe extern "C" fn event_callback(
    event_id: std::os::raw::c_int,
    _tuner: std::os::raw::c_int,
    params: *mut ffi::EventParamsT,
    cb_context: *mut c_void,
) {
    if cb_context.is_null() {
        return;
    }
    let ctx = &*(cb_context as *const StreamCtx);
    match event_id {
        ffi::EVENT_POWER_OVERLOAD_CHANGE => {
            if !params.is_null() && (*params).change_type == ffi::OVERLOAD_DETECTED {
                ctx.stats.overloads.fetch_add(1, Ordering::Relaxed);
            }
            // Every overload message must be acknowledged, or the API sends
            // no more of them.
            (ctx.api.Update)(ctx.dev, ctx.tuner, ffi::UPDATE_CTRL_OVERLOAD_MSG_ACK, ffi::UPDATE_EXT1_NONE);
        }
        ffi::EVENT_GAIN_CHANGE => {
            if !params.is_null() {
                let g = (*params).gainParams;
                ctx.stats.if_gr.store(g.gRdB, Ordering::Relaxed);
                ctx.stats.lna_gr.store(g.lnaGRdB, Ordering::Relaxed);
            }
        }
        ffi::EVENT_DEVICE_REMOVED | ffi::EVENT_DEVICE_FAILURE => ctx.stats.gone.store(true, Ordering::Relaxed),
        _ => {}
    }
}

/// How often `read` looks at the loss counters.
const HEALTH_POLL: Duration = Duration::from_secs(1);
/// How long a retune waits for the API to flag the new frequency.
const RETUNE_TIMEOUT: Duration = Duration::from_millis(500);

/// A single-channel RX capture from an SDRplay RSP.
pub struct SdrplayIqSource {
    session: Session,
    device: ffi::DeviceT,
    channel: *mut ffi::RxChannelParamsT,
    /// Referenced by the API's callback threads until Uninit returns.
    _ctx: Box<StreamCtx>,
    pump: SamplePump,
    stats: Arc<StreamStats>,
    model: Model,
    serial: String,
    plan: RatePlan,
    bandwidth_khz: i32,
    sample_rate: f64,
    center_freq_hz: u64,
    last_check: Instant,
    /// `[api_dropped, chan_dropped, overloads]` at the last check.
    warned: [u64; 3],
}

// The device handle and parameter pointers are used by the owning thread
// (retune, teardown) and, for the overload acknowledgement only, by the
// API's event thread; the API serialises its own calls. Samples arrive
// through the channel.
unsafe impl Send for SdrplayIqSource {}

impl SdrplayIqSource {
    /// Open, configure and start streaming.
    pub fn open(cfg: &SdrplayConfig) -> Result<Self, SdrError> {
        let plan = rate_plan(cfg.sample_rate)?;
        if !(FREQ_MIN_HZ..=FREQ_MAX_HZ).contains(&cfg.center_freq_hz) {
            return Err(SdrError::Config(format!(
                "an RSP tunes 1 kHz .. 2 GHz; {} Hz is outside",
                cfg.center_freq_hz
            )));
        }
        if let Some(gr) = cfg.if_gr_db.filter(|gr| !(IFGR_MIN..=IFGR_MAX).contains(gr)) {
            return Err(SdrError::Config(format!(
                "gain.IFGR={gr}: the IF gain reduction runs {IFGR_MIN}..{IFGR_MAX} dB (more is less gain)"
            )));
        }
        if !cfg.ppm.is_finite() || cfg.ppm.abs() > 200.0 {
            return Err(SdrError::Config(format!("sdrplay ppm {} is out of range (+/-200)", cfg.ppm)));
        }

        let session = Session::open()?;
        let api = session.api;

        // Pick and claim the radio under the API's device lock.
        let (device, model) = {
            let lock = ApiLock::take(api)?;
            let found = devices(api, &lock)?;
            let mut device = match &cfg.serial {
                Some(sn) => *found.iter().find(|d| serial_of(d).eq_ignore_ascii_case(sn.trim())).ok_or_else(|| {
                    SdrError::Device(format!(
                        "no free SDRplay RSP with serial {sn} (found: {})",
                        if found.is_empty() { "none".to_owned() } else { found.iter().map(serial_of).collect::<Vec<_>>().join(", ") }
                    ))
                })?,
                None => *found.first().ok_or_else(|| {
                    SdrError::Device("no free SDRplay RSP found (is it plugged in, and not open in another program?)".into())
                })?,
            };
            let model = Model::from_hw_ver(device.hwVer);
            if model == Model::RspDuo {
                // One tuner, chosen by the antenna: tuner 2 has its own port.
                let tuner = match cfg.antenna.as_deref().map(|a| antenna_index(model, a)).transpose()? {
                    Some(2) => ffi::TUNER_B,
                    _ => ffi::TUNER_A,
                };
                if device.rspDuoMode & ffi::DUO_SINGLE_TUNER == 0 || device.tuner & tuner == 0 {
                    return Err(SdrError::Device(
                        "this RSPduo is in use by another program in a mode that leaves no tuner free".into(),
                    ));
                }
                device.rspDuoMode = ffi::DUO_SINGLE_TUNER;
                device.tuner = tuner;
            }
            // SAFETY: `device` came from GetDevices and the lock is held.
            let err = unsafe { (api.SelectDevice)(&mut device) };
            if err != ffi::SUCCESS {
                return Err(SdrError::Device(format!(
                    "sdrplay SelectDevice: {} (is the radio open in another program?)",
                    err_name(api, err)
                )));
            }
            (device, model)
        };
        // From here the device must be released on every early exit.
        let release = Release { api, device, armed: true };

        unsafe { (api.DebugEnable)(device.dev, ffi::DBG_DISABLE) };
        let mut params: *mut ffi::DeviceParamsT = std::ptr::null_mut();
        let err = unsafe { (api.GetDeviceParams)(device.dev, &mut params) };
        if err != ffi::SUCCESS || params.is_null() {
            return Err(SdrError::Device(format!("sdrplay GetDeviceParams: {}", err_name(api, err))));
        }
        // SAFETY: the API owns these structures for as long as the device
        // is selected; nothing else touches them before Init.
        let p = unsafe { &mut *params };
        let channel = if device.tuner == ffi::TUNER_B { p.rxChannelB } else { p.rxChannelA };
        if p.devParams.is_null() || channel.is_null() {
            return Err(SdrError::Device("the SDRplay API returned no parameters for this radio".into()));
        }
        let (dev_params, ch) = unsafe { (&mut *p.devParams, &mut *channel) };

        let bw_khz = bandwidth_khz(cfg.bandwidth_hz.unwrap_or(cfg.sample_rate));
        dev_params.fsFreq.fsHz = plan.fs_hz;
        dev_params.ppm = cfg.ppm;
        ch.tunerParams.rfFreq.rfHz = cfg.center_freq_hz as f64;
        ch.tunerParams.bwType = bw_khz;
        ch.tunerParams.ifType = if plan.low_if { ffi::IF_1_620 } else { ffi::IF_ZERO };
        ch.ctrlParams.decimation.enable = u8::from(plan.decimation > 1);
        ch.ctrlParams.decimation.decimationFactor = plan.decimation;
        ch.ctrlParams.decimation.wideBandSignal = u8::from(!plan.low_if);
        ch.ctrlParams.dcOffset.DCenable = 1;
        ch.ctrlParams.dcOffset.IQenable = u8::from(cfg.iq_correction);
        // DC offset tracking as SoapySDRPlay3 sets it for streaming.
        ch.tunerParams.dcOffsetTuner.dcCal = 4;
        ch.tunerParams.dcOffsetTuner.speedUp = 0;
        ch.tunerParams.dcOffsetTuner.trackTime = 63;

        ch.ctrlParams.agc.setPoint_dBfs = cfg.agc_setpoint_dbfs.unwrap_or(-30);
        match cfg.if_gr_db {
            Some(gr) => {
                ch.ctrlParams.agc.enable = ffi::AGC_DISABLE;
                ch.tunerParams.gain.gRdB = gr;
            }
            None => ch.ctrlParams.agc.enable = ffi::AGC_CTRL_EN,
        }
        if let Some(state) = cfg.lna_state {
            if state > model.max_lna_state() {
                return Err(SdrError::Config(format!(
                    "gain.RFGR={state}: the {} has LNA states 0..{} (0 is the most gain)",
                    model.name(),
                    model.max_lna_state()
                )));
            }
            ch.tunerParams.gain.LNAstate = state;
        }

        apply_model_settings(model, cfg, dev_params, ch)?;

        let stats = Arc::new(StreamStats::default());
        let (tx, pump) = sample_channel();
        let ctx = Box::new(StreamCtx { tx, stats: stats.clone(), api, dev: device.dev, tuner: device.tuner });
        let mut fns =
            ffi::CallbackFnsT { StreamACbFn: stream_callback, StreamBCbFn: stream_callback, EventCbFn: event_callback };
        // SAFETY: `ctx` is boxed and outlives the stream (Uninit runs in Drop
        // before the box is freed).
        let err = unsafe { (api.Init)(device.dev, &mut fns, &*ctx as *const StreamCtx as *mut c_void) };
        if err != ffi::SUCCESS {
            let mut d = device;
            let detail = last_error(api, &mut d).map(|m| format!(": {m}")).unwrap_or_default();
            return Err(SdrError::Device(format!(
                "sdrplay Init: {}{detail} (rate {} S/s, {} kHz filter, LNA state {})",
                err_name(api, err),
                cfg.sample_rate,
                bw_khz,
                ch.tunerParams.gain.LNAstate
            )));
        }

        let mut release = release;
        release.armed = false;
        Ok(Self {
            session,
            device,
            channel,
            _ctx: ctx,
            pump,
            stats,
            model,
            serial: serial_of(&device),
            plan,
            bandwidth_khz: bw_khz,
            sample_rate: cfg.sample_rate,
            center_freq_hz: cfg.center_freq_hz,
            last_check: Instant::now(),
            warned: [0; 3],
        })
    }

    pub fn model(&self) -> Model {
        self.model
    }

    pub fn serial(&self) -> &str {
        &self.serial
    }

    /// How the output rate is produced.
    pub fn rate_plan(&self) -> RatePlan {
        self.plan
    }

    /// IF filter width in use, Hz.
    pub fn bandwidth_hz(&self) -> f64 {
        f64::from(self.bandwidth_khz) * 1000.0
    }

    /// Version of the API serving the radio.
    pub fn api_version(&self) -> f32 {
        self.session.version
    }
}

/// Releases a selected device unless defused.
struct Release {
    api: &'static ffi::Api,
    device: ffi::DeviceT,
    armed: bool,
}

impl Drop for Release {
    fn drop(&mut self) {
        if self.armed {
            unsafe { (self.api.ReleaseDevice)(&mut self.device) };
        }
    }
}

/// Antenna, bias tee, notch filters and HDR: each model keeps them in its
/// own structure.
fn apply_model_settings(
    model: Model,
    cfg: &SdrplayConfig,
    dev: &mut ffi::DevParamsT,
    ch: &mut ffi::RxChannelParamsT,
) -> Result<(), SdrError> {
    let antenna = cfg.antenna.as_deref().map(|a| antenna_index(model, a)).transpose()?;
    let unsupported = |what: &str| SdrError::Config(format!("the {} has no {what}", model.name()));
    let (bias, notch, dab) = (u8::from(cfg.bias), u8::from(cfg.rf_notch), u8::from(cfg.dab_notch));
    match model {
        Model::Rsp1 => {
            if cfg.bias {
                return Err(unsupported("bias tee"));
            }
            if cfg.rf_notch || cfg.dab_notch {
                return Err(unsupported("notch filters"));
            }
        }
        Model::Rsp1A | Model::Rsp1B => {
            ch.rsp1aTunerParams.biasTEnable = bias;
            dev.rsp1aParams.rfNotchEnable = notch;
            dev.rsp1aParams.rfDabNotchEnable = dab;
        }
        Model::Rsp2 => {
            if cfg.dab_notch {
                return Err(unsupported("DAB notch filter"));
            }
            ch.rsp2TunerParams.biasTEnable = bias;
            ch.rsp2TunerParams.rfNotchEnable = notch;
            match antenna {
                Some(1) => {
                    ch.rsp2TunerParams.antennaSel = ffi::RSP2_ANTENNA_B;
                    ch.rsp2TunerParams.amPortSel = ffi::AMPORT_2;
                }
                Some(2) => ch.rsp2TunerParams.amPortSel = ffi::AMPORT_1,
                Some(_) => {
                    ch.rsp2TunerParams.antennaSel = ffi::RSP2_ANTENNA_A;
                    ch.rsp2TunerParams.amPortSel = ffi::AMPORT_2;
                }
                None => {}
            }
        }
        Model::RspDuo => {
            ch.rspDuoTunerParams.biasTEnable = bias;
            ch.rspDuoTunerParams.rfDabNotchEnable = dab;
            let hi_z = antenna == Some(1);
            ch.rspDuoTunerParams.tuner1AmPortSel = if hi_z { ffi::AMPORT_1 } else { ffi::AMPORT_2 };
            // The Hi-Z port has its own (AM) notch; the 50 ohm ports share
            // the broadcast notch.
            if hi_z {
                ch.rspDuoTunerParams.tuner1AmNotchEnable = notch;
            } else {
                ch.rspDuoTunerParams.rfNotchEnable = notch;
            }
        }
        Model::RspDx | Model::RspDxR2 => {
            dev.rspDxParams.biasTEnable = bias;
            dev.rspDxParams.rfNotchEnable = notch;
            dev.rspDxParams.rfDabNotchEnable = dab;
            dev.rspDxParams.hdrEnable = u8::from(cfg.hdr);
            if let Some(i) = antenna {
                dev.rspDxParams.antennaSel = i as std::os::raw::c_int;
            }
        }
        Model::Unknown(hw) => {
            if cfg.bias || cfg.rf_notch || cfg.dab_notch || cfg.hdr || cfg.antenna.is_some() {
                return Err(SdrError::Config(format!(
                    "xng does not know this RSP model (hardware id {hw}): its antenna, bias tee and filter settings can't be set; add backend=soapy to use SoapySDR"
                )));
            }
        }
    }
    if cfg.hdr && !matches!(model, Model::RspDx | Model::RspDxR2) {
        return Err(unsupported("HDR mode"));
    }
    Ok(())
}

impl Drop for SdrplayIqSource {
    fn drop(&mut self) {
        let api = self.session.api;
        // SAFETY: stops the callbacks before `_ctx` is freed, then gives the
        // radio back to the service.
        unsafe {
            (api.Uninit)(self.device.dev);
            (api.ReleaseDevice)(&mut self.device);
        }
    }
}

/// The warning for losses or overloads since the last check; `None` when
/// nothing new happened.
fn new_losses(before: [u64; 3], now: [u64; 3], packets: u64) -> Option<String> {
    let d = [now[0].saturating_sub(before[0]), now[1].saturating_sub(before[1]), now[2].saturating_sub(before[2])];
    if d == [0; 3] {
        return None;
    }
    let mut parts = Vec::new();
    if d[0] > 0 {
        parts.push(format!("the API lost {} samples (USB or CPU too slow)", d[0]));
    }
    if d[1] > 0 {
        parts.push(format!("xng dropped {} samples (decoding fell behind)", d[1]));
    }
    if d[2] > 0 {
        parts.push(format!("{} ADC overload(s): raise gain.RFGR or gain.IFGR, or switch a notch filter on", d[2]));
    }
    Some(format!("sdrplay stream WARNING: {} [packets={packets}]", parts.join("; ")))
}

impl IqSource for SdrplayIqSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn center_freq_hz(&self) -> u64 {
        self.center_freq_hz
    }

    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        if !(FREQ_MIN_HZ..=FREQ_MAX_HZ).contains(&center_hz) {
            return Err(SdrError::Config(format!("an RSP tunes 1 kHz .. 2 GHz; {center_hz} Hz is outside")));
        }
        let api = self.session.api;
        // Everything from before the retune is dropped: packets already
        // queued, and packets the API delivers until it flags the first one
        // at the new frequency.
        {
            let _g = self.stats.gate.lock().unwrap_or_else(|e| e.into_inner());
            self.stats.await_rf.store(true, Ordering::Relaxed);
            self.pump.discard_queued();
        }
        // SAFETY: the channel parameters stay valid while the device is
        // selected; the API reads them inside Update.
        let err = unsafe {
            (*self.channel).tunerParams.rfFreq.rfHz = center_hz as f64;
            (api.Update)(self.device.dev, self.device.tuner, ffi::UPDATE_TUNER_FRF, ffi::UPDATE_EXT1_NONE)
        };
        if err != ffi::SUCCESS {
            unsafe { (*self.channel).tunerParams.rfFreq.rfHz = self.center_freq_hz as f64 };
            self.stats.await_rf.store(false, Ordering::Relaxed);
            return Err(SdrError::Device(format!("sdrplay retune to {center_hz} Hz: {}", err_name(api, err))));
        }
        let started = Instant::now();
        while self.stats.await_rf.load(Ordering::Relaxed) && started.elapsed() < RETUNE_TIMEOUT {
            std::thread::sleep(Duration::from_millis(1));
        }
        if self.stats.await_rf.swap(false, Ordering::Relaxed) {
            tracing::debug!("sdrplay: no retune flag from the API within {RETUNE_TIMEOUT:?}; carrying on");
            let _g = self.stats.gate.lock().unwrap_or_else(|e| e.into_inner());
            self.pump.discard_queued();
        }
        self.center_freq_hz = center_hz;
        Ok(())
    }

    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        if self.stats.gone.load(Ordering::Relaxed) {
            return Err(SdrError::Device(format!("the {} was unplugged or failed", self.model.name())));
        }
        if self.last_check.elapsed() >= HEALTH_POLL {
            self.last_check = Instant::now();
            let s = &self.stats;
            let now = [
                s.api_dropped.load(Ordering::Relaxed),
                s.chan_dropped.load(Ordering::Relaxed),
                s.overloads.load(Ordering::Relaxed),
            ];
            if let Some(msg) = new_losses(self.warned, now, s.packets.load(Ordering::Relaxed)) {
                tracing::warn!("{msg}");
            }
            self.warned = now;
        }
        self.pump.read(buf)
    }

    /// Samples the API lost (gaps in its numbering) and samples dropped
    /// because the reader fell behind, exactly; ADC overloads as overruns
    /// are not counted here (they lose no samples) but are named in the
    /// detail.
    fn stream_health(&self) -> Option<StreamHealth> {
        Some(health(&self.stats))
    }
}

fn health(s: &StreamStats) -> StreamHealth {
    let (api, chan) = (s.api_dropped.load(Ordering::Relaxed), s.chan_dropped.load(Ordering::Relaxed));
    StreamHealth {
        dropped_samples: api + chan,
        overruns: 0,
        detail: Some(format!(
            "sdrplay packets={}, api_lost={api}, chan_dropped={chan}, adc_overloads={}, agc IF GR {} dB, LNA GR {} dB",
            s.packets.load(Ordering::Relaxed),
            s.overloads.load(Ordering::Relaxed),
            s.if_gr.load(Ordering::Relaxed),
            s.lna_gr.load(Ordering::Relaxed),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    /// Sizes, alignments and field offsets as a C compiler lays SDRplay's
    /// API 3.15 headers out on a 64-bit target (gcc, x86-64; the same on
    /// aarch64). A mismatch here means the declarations no longer match the
    /// API and every call would corrupt memory.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn layouts_match_the_c_api() {
        use ffi::*;
        macro_rules! layout {
            ($t:ty, $size:expr, $align:expr) => {
                assert_eq!((size_of::<$t>(), align_of::<$t>()), ($size, $align), stringify!($t));
            };
        }
        layout!(DeviceT, 96, 8);
        layout!(DeviceParamsT, 24, 8);
        layout!(DevParamsT, 64, 8);
        layout!(RxChannelParamsT, 144, 8);
        layout!(TunerParamsT, 72, 8);
        layout!(ControlParamsT, 32, 4);
        layout!(GainT, 24, 4);
        layout!(AgcT, 20, 4);
        layout!(StreamCbParamsT, 20, 4);
        layout!(EventParamsT, 16, 8);
        layout!(CallbackFnsT, 24, 8);
        layout!(ErrorInfoT, 1540, 4);
        layout!(Rsp2TunerParamsT, 16, 4);
        layout!(RspDuoTunerParamsT, 16, 4);
        layout!(RspDxParamsT, 12, 4);
        layout!(FsFreqT, 16, 8);

        assert_eq!(offset_of!(DeviceT, hwVer), 64);
        assert_eq!(offset_of!(DeviceT, tuner), 68);
        assert_eq!(offset_of!(DeviceT, valid), 76);
        assert_eq!(offset_of!(DeviceT, rspDuoSampleFreq), 80);
        assert_eq!(offset_of!(DeviceT, dev), 88);
        assert_eq!(offset_of!(DevParamsT, mode), 36);
        assert_eq!(offset_of!(DevParamsT, samplesPerPkt), 40);
        assert_eq!(offset_of!(DevParamsT, rsp1aParams), 44);
        assert_eq!(offset_of!(DevParamsT, rsp2Params), 46);
        assert_eq!(offset_of!(DevParamsT, rspDuoParams), 48);
        assert_eq!(offset_of!(DevParamsT, rspDxParams), 52);
        assert_eq!(offset_of!(RxChannelParamsT, ctrlParams), 72);
        assert_eq!(offset_of!(RxChannelParamsT, rsp1aTunerParams), 104);
        assert_eq!(offset_of!(RxChannelParamsT, rsp2TunerParams), 108);
        assert_eq!(offset_of!(RxChannelParamsT, rspDuoTunerParams), 124);
        assert_eq!(offset_of!(RxChannelParamsT, rspDxTunerParams), 140);
        assert_eq!(offset_of!(TunerParamsT, gain), 12);
        assert_eq!(offset_of!(TunerParamsT, rfFreq), 40);
        assert_eq!(offset_of!(TunerParamsT, dcOffsetTuner), 56);
        assert_eq!(offset_of!(ControlParamsT, decimation), 2);
        assert_eq!(offset_of!(ControlParamsT, agc), 8);
        assert_eq!(offset_of!(ControlParamsT, adsbMode), 28);
    }

    #[test]
    fn rates_soapysdrplay3_serves_low_if_stay_low_if() {
        for (rate, dec) in [(2e6, 1), (1e6, 2), (500e3, 4), (250e3, 8), (125e3, 16), (62.5e3, 32)] {
            assert_eq!(rate_plan(rate).unwrap(), RatePlan { fs_hz: 6e6, decimation: dec, low_if: true }, "{rate}");
        }
    }

    #[test]
    fn other_rates_are_zero_if_at_the_smallest_decimation() {
        let zif = |rate: f64| {
            let p = rate_plan(rate).unwrap();
            assert!(!p.low_if, "{rate}");
            assert!((FS_MIN_HZ..=FS_MAX_HZ).contains(&p.fs_hz), "{rate}: {}", p.fs_hz);
            assert!((p.fs_hz / f64::from(p.decimation) - rate).abs() < 1e-6);
            (p.fs_hz, p.decimation)
        };
        // HFDL's 768 kS/s: 3.072 MS/s through decimate-by-4, as SoapySDRPlay3.
        assert_eq!(zif(768_000.0), (3_072_000.0, 4));
        assert_eq!(zif(96_000.0), (3_072_000.0, 32));
        // Rates SoapySDRPlay3 refuses.
        assert_eq!(zif(2_400_000.0), (2_400_000.0, 1));
        assert_eq!(zif(1_200_000.0), (2_400_000.0, 2));
        assert_eq!(zif(1_920_000.0), (3_840_000.0, 2));
        assert_eq!(zif(6_000_000.0), (6_000_000.0, 1));
        assert_eq!(zif(10_000_000.0), (10_000_000.0, 1));
        assert_eq!(zif(10_660_000.0), (10_660_000.0, 1));
    }

    #[test]
    fn rates_outside_the_adc_are_refused() {
        for bad in [0.0, 48_000.0, 62_000.0, 10_700_000.0, 20e6, f64::NAN, f64::INFINITY, -1.0] {
            assert!(rate_plan(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_if_filter_is_the_widest_inside_the_capture() {
        for (hz, khz) in [
            (62_500.0, 200),
            (250_000.0, 200),
            (300_000.0, 300),
            (768_000.0, 600),
            (2_000_000.0, 1536),
            (2_400_000.0, 1536),
            (5_000_000.0, 5000),
            (6_000_000.0, 6000),
            (7_500_000.0, 7000),
            (8_000_000.0, 8000),
            (10_000_000.0, 8000),
        ] {
            assert_eq!(bandwidth_khz(hz), khz, "{hz}");
        }
    }

    #[test]
    fn adc_resolution_falls_as_the_rate_rises() {
        assert_eq!(adc_bits(2e6), 14);
        assert_eq!(adc_bits(6e6), 14);
        assert_eq!(adc_bits(8e6), 12);
        assert_eq!(adc_bits(9e6), 10);
        assert_eq!(adc_bits(10e6), 8);
    }

    #[test]
    fn antennas_go_by_soapy_names_and_short_forms() {
        assert_eq!(antenna_index(Model::RspDx, "Antenna B").unwrap(), 1);
        assert_eq!(antenna_index(Model::RspDx, "antenna c").unwrap(), 2);
        assert_eq!(antenna_index(Model::RspDx, "B").unwrap(), 1);
        assert_eq!(antenna_index(Model::Rsp2, "Hi-Z").unwrap(), 2);
        assert_eq!(antenna_index(Model::Rsp2, "hiz").unwrap(), 2);
        assert_eq!(antenna_index(Model::RspDuo, "Tuner 2 50 ohm").unwrap(), 2);
        assert_eq!(antenna_index(Model::RspDuo, "Tuner 1 Hi-Z").unwrap(), 1);
        assert_eq!(antenna_index(Model::Rsp1A, "RX").unwrap(), 0);
        let e = antenna_index(Model::Rsp1A, "Antenna B").unwrap_err().to_string();
        assert!(e.contains("RSP1A") && e.contains("RX"), "{e}");
        assert!(antenna_index(Model::RspDx, "Hi-Z").is_err());
    }

    #[test]
    fn models_come_from_the_hardware_byte() {
        for (hw, name, lna) in
            [(1, "RSP1", 3), (255, "RSP1A", 9), (6, "RSP1B", 9), (2, "RSP2", 8), (3, "RSPduo", 9), (4, "RSPdx", 27), (7, "RSPdx-R2", 27)]
        {
            let m = Model::from_hw_ver(hw);
            assert_eq!((m.name(), m.max_lna_state()), (name, lna));
        }
        assert_eq!(Model::from_hw_ver(99), Model::Unknown(99));
    }

    #[test]
    fn samples_scale_to_unit_range() {
        let mut out = Vec::new();
        convert(&[0, 16384, -32768, 32767], &[0, -16384, 32767, -32768], &mut out);
        assert_eq!(out[0], Complex::new(0.0, 0.0));
        assert_eq!(out[1], Complex::new(0.5, -0.5));
        assert_eq!(out[2].re, -1.0);
        assert!(out[3].re < 1.0 && out[3].im == -1.0);
    }

    #[test]
    fn gaps_in_the_numbering_count_once_the_numbering_is_proven() {
        let mut c = SampleCounter::default();
        let mut n = 0u32;
        // A gap before the numbering has proved itself is not believed.
        assert_eq!(c.take(n, 1000, false), 0);
        n += 1000 + 500;
        assert_eq!(c.take(n, 1000, false), 0);
        n += 1000;
        for _ in 0..SampleCounter::PROOF {
            assert_eq!(c.take(n, 1000, false), 0);
            n += 1000;
        }
        // Proven: 2,500 samples go missing.
        n += 2500;
        assert_eq!(c.take(n, 1000, false), 2500);
        n += 1000;
        assert_eq!(c.take(n, 1000, false), 0);
        // A reset (rate change, restart) is not a loss.
        assert_eq!(c.take(7, 1000, true), 0);
        assert_eq!(c.take(1007, 1000, false), 0);
    }

    #[test]
    fn the_numbering_wraps_without_a_false_loss() {
        let mut c = SampleCounter::default();
        let mut n = u32::MAX - 10_000;
        for _ in 0..40 {
            assert_eq!(c.take(n, 1344, false), 0);
            n = n.wrapping_add(1344);
        }
        assert!(c.proven);
    }

    #[test]
    fn numbering_that_never_lines_up_counts_nothing() {
        // An API that numbered in some other unit: never proven, never a loss.
        let mut c = SampleCounter::default();
        for i in 0..200u32 {
            assert_eq!(c.take(i * 4000, 1000, false), 0);
        }
        // A jump too large to be a loss un-proves the numbering.
        let mut c = SampleCounter::default();
        for i in 0..40u32 {
            c.take(i * 1000, 1000, false);
        }
        assert_eq!(c.take(1 << 30, 1000, false), 0);
        assert!(!c.proven);
    }

    #[test]
    fn warnings_name_only_what_is_new() {
        assert_eq!(new_losses([5, 5, 5], [5, 5, 5], 10), None);
        let w = new_losses([0, 0, 0], [1344, 0, 0], 10).unwrap();
        assert!(w.contains("API lost 1344") && !w.contains("xng dropped") && !w.contains("overload"), "{w}");
        let w = new_losses([1344, 0, 2], [1344, 4096, 3], 10).unwrap();
        assert!(!w.contains("API lost") && w.contains("xng dropped 4096") && w.contains("1 ADC overload"), "{w}");
    }

    #[test]
    fn health_reports_both_kinds_of_loss() {
        let s = StreamStats::default();
        s.api_dropped.store(100, Ordering::Relaxed);
        s.chan_dropped.store(23, Ordering::Relaxed);
        s.overloads.store(2, Ordering::Relaxed);
        let h = health(&s);
        assert_eq!(h.dropped_samples, 123);
        assert!(h.detail.unwrap().contains("adc_overloads=2"));
    }

    #[test]
    fn config_errors_are_caught_before_the_radio_is_touched() {
        let open = |f: &dyn Fn(&mut SdrplayConfig)| {
            let mut c = SdrplayConfig::new(2e6, 131_550_000);
            f(&mut c);
            SdrplayIqSource::open(&c).err().map(|e| e.to_string()).unwrap_or_default()
        };
        assert!(open(&|c| c.sample_rate = 30e6).contains("can't sample"));
        assert!(open(&|c| c.center_freq_hz = 3_000_000_000).contains("1 kHz .. 2 GHz"));
        assert!(open(&|c| c.if_gr_db = Some(10)).contains("gain.IFGR=10"));
        assert!(open(&|c| c.ppm = 900.0).contains("ppm"));
    }

    /// Without SDRplay's API installed, opening says what to install; with
    /// it (and its service), listing works and finds what is plugged in.
    #[test]
    fn a_missing_api_is_explained_and_a_present_one_lists_devices() {
        match enumerate() {
            Ok(devs) => {
                assert!(available());
                assert!(api_version().unwrap() >= 3.0);
                for d in devs {
                    assert!(!d.serial.is_empty());
                }
            }
            Err(e) => {
                let e = e.to_string();
                assert!(e.contains("sdrplay.com/api") || e.contains("service"), "{e}");
            }
        }
    }
}
