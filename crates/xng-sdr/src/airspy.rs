//! Native Airspy R2 / Mini capture via libairspy (BSD 3-clause).
//!
//! Direct FFI against the libairspy C API (declarations transcribed from
//! airspyone_host's airspy.h), so Airspy hardware works without a SoapyAirspy
//! shim. The library delivers the raw real samples on its own USB thread,
//! [`conv`] turns them into IQ there, and they cross into
//! [`crate::IqSource::read`] through [`crate::pump::SamplePump`].
//!
//! Rates: the device advertises a discrete list (R2: 2.5/10 Msps, Mini:
//! 3/6 Msps). libairspy (1.0.8 and later) forwards a rate that is not in the
//! list to the firmware in kHz, and the firmware takes it only if it is in one
//! of its two tables: the advertised one, or an alternative one it doesn't
//! report. The Mini's alternative table holds 10 and 4.096 Msps
//! (airspyone_firmware, common/airspy_mini_conf.c). We attempt whatever was
//! asked and report the advertised list if the device refuses.
//!
//! `ppm` corrects the tuning for the radio's clock error, but not the sample
//! rate, which has to be one the firmware has a setting for: a channel
//! 5 MHz from the centre still reads 5 Hz off per ppm.

pub(crate) mod conv;

use crate::pump::{SamplePump, sample_channel};
use crate::{IqSource, SdrError, StreamHealth};
use num_complex::Complex;
use std::os::raw::{c_int, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, PoisonError};

mod ffi {
    use std::os::raw::{c_int, c_void};

    pub enum Device {}

    #[repr(C)]
    pub struct Transfer {
        pub device: *mut Device,
        pub ctx: *mut c_void,
        pub samples: *mut c_void,
        pub sample_count: c_int,
        pub dropped_samples: u64,
        pub sample_type: c_int,
    }

    #[repr(C)]
    pub struct LibVersion {
        pub major: u32,
        pub minor: u32,
        pub revision: u32,
    }

    pub const AIRSPY_SAMPLE_FLOAT32_IQ: c_int = 0;
    pub const AIRSPY_SAMPLE_UINT16_REAL: c_int = 4;
    pub const AIRSPY_SUCCESS: c_int = 0;

    pub type SampleBlockCb = unsafe extern "C" fn(*mut Transfer) -> c_int;

    extern "C" {
        pub fn airspy_lib_version(version: *mut LibVersion);
        pub fn airspy_list_devices(serials: *mut u64, count: c_int) -> c_int;
        pub fn airspy_open(device: *mut *mut Device) -> c_int;
        pub fn airspy_open_sn(device: *mut *mut Device, serial_number: u64) -> c_int;
        pub fn airspy_close(device: *mut Device) -> c_int;
        pub fn airspy_get_samplerates(device: *mut Device, buffer: *mut u32, len: u32) -> c_int;
        pub fn airspy_set_samplerate(device: *mut Device, samplerate: u32) -> c_int;
        pub fn airspy_set_sample_type(device: *mut Device, sample_type: c_int) -> c_int;
        pub fn airspy_set_freq(device: *mut Device, freq_hz: u32) -> c_int;
        pub fn airspy_set_vga_gain(device: *mut Device, value: u8) -> c_int;
        pub fn airspy_set_lna_agc(device: *mut Device, value: u8) -> c_int;
        pub fn airspy_set_mixer_agc(device: *mut Device, value: u8) -> c_int;
        pub fn airspy_set_linearity_gain(device: *mut Device, value: u8) -> c_int;
        pub fn airspy_set_sensitivity_gain(device: *mut Device, value: u8) -> c_int;
        pub fn airspy_set_lna_gain(device: *mut Device, value: u8) -> c_int;
        pub fn airspy_set_mixer_gain(device: *mut Device, value: u8) -> c_int;
        pub fn airspy_set_rf_bias(device: *mut Device, value: u8) -> c_int;
        pub fn airspy_start_rx(device: *mut Device, cb: SampleBlockCb, ctx: *mut c_void) -> c_int;
        pub fn airspy_stop_rx(device: *mut Device) -> c_int;
    }
}

/// libairspy version triple (linkage smoke test; works without hardware).
pub fn lib_version() -> (u32, u32, u32) {
    let mut v = ffi::LibVersion { major: 0, minor: 0, revision: 0 };
    unsafe { ffi::airspy_lib_version(&mut v) };
    (v.major, v.minor, v.revision)
}

/// Serial numbers of connected Airspy devices.
pub fn enumerate() -> Result<Vec<u64>, SdrError> {
    let count = unsafe { ffi::airspy_list_devices(std::ptr::null_mut(), 0) };
    if count < 0 {
        return Err(SdrError::Device(format!("airspy_list_devices: {count}")));
    }
    let mut serials = vec![0u64; count as usize];
    if count > 0 {
        let got = unsafe { ffi::airspy_list_devices(serials.as_mut_ptr(), count) };
        serials.truncate(got.max(0) as usize);
    }
    Ok(serials)
}

/// Tuner range from airspy.h: 24 MHz .. 1.75 GHz.
pub const FREQ_MIN_HZ: u64 = 24_000_000;
pub const FREQ_MAX_HZ: u64 = 1_750_000_000;

/// The sample rates a connected device advertises (briefly opens it).
pub fn device_rates(serial: Option<u64>) -> Result<Vec<u32>, SdrError> {
    let mut dev: *mut ffi::Device = std::ptr::null_mut();
    let ret = match serial {
        Some(sn) => unsafe { ffi::airspy_open_sn(&mut dev, sn) },
        None => unsafe { ffi::airspy_open(&mut dev) },
    };
    if ret != ffi::AIRSPY_SUCCESS {
        return Err(SdrError::Device(format!("airspy_open: error {ret}")));
    }
    let rates = supported_rates(dev);
    unsafe { ffi::airspy_close(dev) };
    Ok(rates)
}

/// Map a requested dB gain onto the R820T linearity-optimized composite gain
/// (22 steps spanning roughly 0..45 dB).
pub fn linearity_index(gain_db: f64) -> u8 {
    (gain_db / 45.0 * 21.0).round().clamp(0.0, 21.0) as u8
}

/// Highest step of libairspy's linearity and sensitivity gain tables.
pub const PRESET_MAX: u8 = 21;
/// Highest LNA, mixer and VGA gain index.
pub const LNA_MAX: u8 = 14;
pub const MIXER_MAX: u8 = 15;
pub const VGA_MAX: u8 = 15;

/// How to set the R820T tuner's gain.
///
/// libairspy has two 22-step tables that split one overall gain between the
/// LNA, mixer and VGA stages: *linearity* keeps the front end lower (better
/// with strong signals nearby) and *sensitivity* raises it (better for weak
/// signals). The stages can also be set directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AirspyGain {
    /// Hardware AGC on the LNA and mixer, VGA at mid-scale.
    Agc,
    /// Linearity table step, 0..=21.
    Linearity(u8),
    /// Sensitivity table step, 0..=21.
    Sensitivity(u8),
    /// Each stage by index: LNA 0..=14, mixer 0..=15, VGA 0..=15.
    Manual { lna: u8, mixer: u8, vga: u8 },
}

impl AirspyGain {
    /// The setting a plain `gain` in dB has always meant: a linearity step,
    /// or AGC when no gain is given.
    pub fn from_db(gain_db: Option<f64>) -> Self {
        gain_db.map_or(Self::Agc, |g| Self::Linearity(linearity_index(g)))
    }
}

impl std::fmt::Display for AirspyGain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Agc => write!(f, "AGC"),
            Self::Linearity(i) => write!(f, "linearity {i}"),
            Self::Sensitivity(i) => write!(f, "sensitivity {i}"),
            Self::Manual { lna, mixer, vga } => write!(f, "LNA {lna}, mixer {mixer}, VGA {vga}"),
        }
    }
}

fn set_gain(dev: *mut ffi::Device, gain: AirspyGain) -> Result<(), SdrError> {
    let range = |what: &str, v: u8, max: u8| {
        if v > max {
            Err(SdrError::Config(format!("airspy {what} gain {v} is out of range 0..={max}")))
        } else {
            Ok(())
        }
    };
    match gain {
        AirspyGain::Agc => {
            check("set_lna_agc", unsafe { ffi::airspy_set_lna_agc(dev, 1) })?;
            check("set_mixer_agc", unsafe { ffi::airspy_set_mixer_agc(dev, 1) })?;
            check("set_vga_gain", unsafe { ffi::airspy_set_vga_gain(dev, 13) })
        }
        AirspyGain::Linearity(i) => {
            range("linearity", i, PRESET_MAX)?;
            check("set_linearity_gain", unsafe { ffi::airspy_set_linearity_gain(dev, i) })
        }
        AirspyGain::Sensitivity(i) => {
            range("sensitivity", i, PRESET_MAX)?;
            check("set_sensitivity_gain", unsafe { ffi::airspy_set_sensitivity_gain(dev, i) })
        }
        AirspyGain::Manual { lna, mixer, vga } => {
            range("LNA", lna, LNA_MAX)?;
            range("mixer", mixer, MIXER_MAX)?;
            range("VGA", vga, VGA_MAX)?;
            check("set_lna_agc", unsafe { ffi::airspy_set_lna_agc(dev, 0) })?;
            check("set_mixer_agc", unsafe { ffi::airspy_set_mixer_agc(dev, 0) })?;
            check("set_lna_gain", unsafe { ffi::airspy_set_lna_gain(dev, lna) })?;
            check("set_mixer_gain", unsafe { ffi::airspy_set_mixer_gain(dev, mixer) })?;
            check("set_vga_gain", unsafe { ffi::airspy_set_vga_gain(dev, vga) })
        }
    }
}

#[derive(Default)]
struct StreamStats {
    transfers: AtomicU64,
    /// Samples libairspy dropped at the USB/device level (its own counter).
    usb_dropped: AtomicU64,
    /// Transfers dropped because our consumer channel was full.
    chan_dropped: AtomicU64,
    /// IQ samples in those transfers.
    chan_dropped_samples: AtomicU64,
    /// Transfers that arrived essentially all-zero (a device stall).
    near_zero: AtomicU64,
}

struct StreamCtx {
    tx: SyncSender<Vec<Complex<f32>>>,
    stats: Arc<StreamStats>,
    /// Only the USB thread locks it, so the lock is never contended.
    conv: Mutex<conv::AirspyConverter>,
}

unsafe extern "C" fn rx_callback(transfer: *mut ffi::Transfer) -> c_int {
    let t = &*transfer;
    if t.sample_type == ffi::AIRSPY_SAMPLE_UINT16_REAL && t.sample_count > 0 {
        // UINT16_REAL: sample_count counts real samples, two per IQ sample.
        let raw = std::slice::from_raw_parts(t.samples as *const u16, t.sample_count as usize);
        let ctx = &*(t.ctx as *const StreamCtx);
        ctx.stats.transfers.fetch_add(1, Ordering::Relaxed);
        if t.dropped_samples > 0 {
            ctx.stats.usb_dropped.fetch_add(t.dropped_samples, Ordering::Relaxed);
        }
        // Convert every transfer, even one about to be dropped below: the
        // converter's filter history has to stay continuous.
        let mut samples = Vec::with_capacity(raw.len() / 2);
        ctx.conv
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .process(raw, &mut samples);
        if stalled(raw) {
            ctx.stats.near_zero.fetch_add(1, Ordering::Relaxed);
        }
        // Drop the transfer if the consumer is behind; stalling the USB
        // thread only moves the overflow into the device.
        let n = samples.len() as u64;
        if ctx.tx.try_send(samples).is_err() {
            ctx.stats.chan_dropped.fetch_add(1, Ordering::Relaxed);
            ctx.stats.chan_dropped_samples.fetch_add(n, Ordering::Relaxed);
        }
    }
    0
}

/// Whether a transfer looks like a device stall: its first 128 raw samples
/// are flat to within one ADC count. Judged before conversion, because the
/// converter's slow DC tracker keeps its output nonzero for many transfers
/// after the input goes flat. A live R2 never holds that still: across 762
/// recorded transfers at gain 20, the flattest head still spanned 12 counts.
fn stalled(raw: &[u16]) -> bool {
    let head = &raw[..raw.len().min(128)];
    match (head.iter().min(), head.iter().max()) {
        (Some(&lo), Some(&hi)) => hi - lo < 2,
        _ => false,
    }
}

/// A single-channel RX capture from an Airspy R2/Mini.
pub struct AirspyIqSource {
    dev: *mut ffi::Device,
    // Referenced by the USB callback until airspy_stop_rx returns.
    _ctx: Box<StreamCtx>,
    pump: SamplePump,
    sample_rate: f64,
    center_freq_hz: u64,
    ppm: f64,
    stats: Arc<StreamStats>,
    reads: u64,
    /// Loss counters (usb, chan, near-zero) at the last check.
    warned: [u64; 3],
}

// The device handle is only touched from Drop; samples arrive via the channel.
unsafe impl Send for AirspyIqSource {}

fn check(what: &str, ret: c_int) -> Result<(), SdrError> {
    if ret == ffi::AIRSPY_SUCCESS { Ok(()) } else { Err(SdrError::Device(format!("{what}: error {ret}"))) }
}

/// What to tune a radio with this clock error to, to receive `center_hz`.
///
/// The tuning limits apply to `center_hz`. At their very edge the corrected
/// value can lie up to 200 ppm outside, still within the tuner's oscillator range.
fn tune_word(center_hz: u64, ppm: f64) -> u32 {
    crate::clock_corrected(center_hz as f64, ppm).round() as u32
}

impl AirspyIqSource {
    /// Open (optionally by serial), tune, and start streaming.
    ///
    /// See [`AirspyGain`] for the gain settings; [`AirspyGain::from_db`]
    /// turns a gain in dB into the linearity step it has always meant.
    /// `ppm` is the radio's clock error: positive when its clock runs fast,
    /// so that carriers read low. A carrier that reads N ppm high needs
    /// `ppm = -N`.
    pub fn open(
        serial: Option<u64>,
        sample_rate: f64,
        center_freq_hz: u64,
        ppm: f64,
        gain: AirspyGain,
        bias_t: bool,
    ) -> Result<Self, SdrError> {
        if !(FREQ_MIN_HZ..=FREQ_MAX_HZ).contains(&center_freq_hz) {
            return Err(SdrError::Config(format!(
                "airspy tunes 24 MHz .. 1.75 GHz; {center_freq_hz} Hz is outside"
            )));
        }
        crate::check_ppm("airspy", ppm)?;
        let mut dev: *mut ffi::Device = std::ptr::null_mut();
        let ret = match serial {
            Some(sn) => unsafe { ffi::airspy_open_sn(&mut dev, sn) },
            None => unsafe { ffi::airspy_open(&mut dev) },
        };
        if ret != ffi::AIRSPY_SUCCESS {
            return Err(SdrError::Device(format!(
                "airspy_open: error {ret} (no Airspy R2/Mini connected{}?)",
                if serial.is_some() { " with that serial" } else { "" }
            )));
        }
        let guard = scopeguard(dev);

        // Configure in IQ mode, so libairspy reads the requested rate and
        // reports the advertised ones as IQ rates: with a real sample type it
        // passes an off-list rate to the device undoubled and doubles the
        // list it returns. The switch to raw samples comes just before
        // start_rx (set_sample_type only changes the delivered format).
        check("set_sample_type", unsafe {
            ffi::airspy_set_sample_type(dev, ffi::AIRSPY_SAMPLE_FLOAT32_IQ)
        })?;

        let rate = sample_rate.round() as u32;
        if unsafe { ffi::airspy_set_samplerate(dev, rate) } != ffi::AIRSPY_SUCCESS {
            // The firmware refuses a rate in neither of its tables (seen on a
            // Mini running v1.0.0-rc10-6). It can't be asked what the
            // unadvertised one holds, so the advertised list is the guidance.
            let supported = supported_rates(dev);
            return Err(SdrError::Config(format!(
                "device refused {rate} S/s; use one of its supported rates: {}",
                supported.iter().map(|r| r.to_string()).collect::<Vec<_>>().join(", ")
            )));
        }

        set_gain(dev, gain)?;
        if bias_t {
            check("set_rf_bias", unsafe { ffi::airspy_set_rf_bias(dev, 1) })?;
        }
        check("set_freq", unsafe { ffi::airspy_set_freq(dev, tune_word(center_freq_hz, ppm)) })?;

        // The raw samples at twice the IQ rate, unpacked by libairspy when
        // packing is on; `conv` turns them into IQ at the rate set above.
        check("set_sample_type", unsafe {
            ffi::airspy_set_sample_type(dev, ffi::AIRSPY_SAMPLE_UINT16_REAL)
        })?;

        let (tx, pump) = sample_channel();
        let stats = Arc::new(StreamStats::default());
        let ctx = Box::new(StreamCtx {
            tx,
            stats: stats.clone(),
            conv: Mutex::new(conv::AirspyConverter::new()),
        });
        check("start_rx", unsafe {
            ffi::airspy_start_rx(dev, rx_callback, &*ctx as *const StreamCtx as *mut c_void)
        })?;

        std::mem::forget(guard);
        Ok(Self { dev, _ctx: ctx, pump, sample_rate, center_freq_hz, ppm, stats, reads: 0, warned: [0; 3] })
    }
}

fn supported_rates(dev: *mut ffi::Device) -> Vec<u32> {
    let mut count: u32 = 0;
    if unsafe { ffi::airspy_get_samplerates(dev, &mut count, 0) } != ffi::AIRSPY_SUCCESS || count == 0 {
        return Vec::new();
    }
    let mut rates = vec![0u32; count as usize];
    if unsafe { ffi::airspy_get_samplerates(dev, rates.as_mut_ptr(), count) } != ffi::AIRSPY_SUCCESS {
        return Vec::new();
    }
    rates
}

/// Close `dev` on early-exit paths in `open` (defused with `mem::forget`).
fn scopeguard(dev: *mut ffi::Device) -> impl Drop {
    struct G(*mut ffi::Device);
    impl Drop for G {
        fn drop(&mut self) {
            unsafe { ffi::airspy_close(self.0) };
        }
    }
    G(dev)
}

impl Drop for AirspyIqSource {
    fn drop(&mut self) {
        unsafe {
            ffi::airspy_stop_rx(self.dev);
            ffi::airspy_close(self.dev);
        }
    }
}

/// The stream-health warning, when any loss counter grew since `last`:
/// running totals, then what is new since the last check.
fn new_losses(last: [u64; 3], now: [u64; 3], transfers: u64) -> Option<String> {
    if now.iter().zip(&last).all(|(n, l)| n <= l) {
        return None;
    }
    let [usb, chan, nz] = now;
    let d = |i: usize| now[i].saturating_sub(last[i]);
    Some(format!(
        "airspy stream WARNING: usb_dropped={usb}, chan_dropped={chan}, near_zero={nz} over {transfers} transfers \
         (new: +{}, +{}, +{})",
        d(0),
        d(1),
        d(2)
    ))
}

impl IqSource for AirspyIqSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn center_freq_hz(&self) -> u64 {
        self.center_freq_hz
    }

    /// libairspy's own count of samples it dropped (in the transfer's real
    /// samples, two per IQ sample) and the samples in transfers dropped
    /// because the reader fell behind.
    fn stream_health(&self) -> Option<StreamHealth> {
        let s = &self.stats;
        let usb = s.usb_dropped.load(Ordering::Relaxed);
        let chan = s.chan_dropped_samples.load(Ordering::Relaxed);
        Some(StreamHealth {
            dropped_samples: usb / 2 + chan,
            overruns: 0,
            detail: Some(format!(
                "airspy usb_dropped={usb} real samples, chan_dropped={} transfers",
                s.chan_dropped.load(Ordering::Relaxed)
            )),
        })
    }

    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        if !(FREQ_MIN_HZ..=FREQ_MAX_HZ).contains(&center_hz) {
            return Err(SdrError::Config(format!("airspy tunes 24 MHz .. 1.75 GHz; {center_hz} Hz is outside")));
        }
        check("set_freq", unsafe { ffi::airspy_set_freq(self.dev, tune_word(center_hz, self.ppm)) })?;
        self.center_freq_hz = center_hz;
        Ok(())
    }

    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        self.reads += 1;
        // Stream-health watchdog: warn (periodically) only when the device
        // or pipeline lost samples since the last check — silent when
        // healthy, and silent again once a loss is over.
        if self.reads % 500 == 0 {
            let s = &self.stats;
            let now = [
                s.usb_dropped.load(Ordering::Relaxed),
                s.chan_dropped.load(Ordering::Relaxed),
                s.near_zero.load(Ordering::Relaxed),
            ];
            if let Some(msg) = new_losses(self.warned, now, s.transfers.load(Ordering::Relaxed)) {
                eprintln!("{msg}");
            }
            self.warned = now;
        }
        self.pump.read(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loss_warns_once_not_forever() {
        assert_eq!(new_losses([0; 3], [0; 3], 500), None);
        let w = new_losses([0; 3], [1_048_576, 0, 0], 1000).expect("new loss warns");
        assert!(w.contains("usb_dropped=1048576") && w.contains("(new: +1048576, +0, +0)"), "{w}");
        // Same totals at the next check: quiet.
        assert_eq!(new_losses([1_048_576, 0, 0], [1_048_576, 0, 0], 1500), None);
        // Any counter growing warns again, with only the new part as new.
        let w = new_losses([1_048_576, 0, 0], [1_048_576, 2, 0], 2000).expect("chan loss warns");
        assert!(w.contains("(new: +0, +2, +0)"), "{w}");
    }

    #[test]
    fn ppm_changes_what_the_radio_is_asked_for() {
        // Carriers read 0.344 ppm high at 1622 MHz: tune 558 Hz up.
        assert_eq!(tune_word(1_622_000_000, -0.344), 1_622_000_558);
        assert_eq!(tune_word(1_622_000_000, 0.344), 1_621_999_442);
        // No correction, or a hertz more than an f32 could hold: exact.
        assert_eq!(tune_word(1_622_000_001, 0.0), 1_622_000_001);
        assert_eq!(tune_word(FREQ_MAX_HZ, -200.0), 1_750_350_070);
    }

    #[test]
    fn linkage_and_enumeration_work_without_hardware() {
        let (major, _, _) = lib_version();
        assert!(major >= 1);
        // No device attached in CI: must still return cleanly.
        enumerate().expect("enumerate");
    }

    /// Flat transfers (all zeros, or stuck mid-scale) read as stalls; one
    /// count of jitter still does; ADC noise and an empty slice don't.
    #[test]
    fn stall_is_judged_on_raw_samples() {
        assert!(stalled(&[0; 4096]));
        assert!(stalled(&[2048; 4096]));
        let jitter: Vec<u16> = (0..4096).map(|k| 2048 + (k % 2) as u16).collect();
        assert!(stalled(&jitter));
        let noise: Vec<u16> = (0..4096).map(|k| 2048 + ((k * 7919) % 25) as u16).collect();
        assert!(!stalled(&noise));
        assert!(!stalled(&[]));
    }

    #[test]
    fn linearity_gain_mapping() {
        assert_eq!(linearity_index(0.0), 0);
        assert_eq!(linearity_index(45.0), 21);
        assert_eq!(linearity_index(100.0), 21);
        assert_eq!(linearity_index(-3.0), 0);
        assert_eq!(linearity_index(21.0), 10);
    }

    #[test]
    fn gain_from_db_keeps_its_meaning() {
        assert_eq!(AirspyGain::from_db(None), AirspyGain::Agc);
        assert_eq!(AirspyGain::from_db(Some(38.6)), AirspyGain::Linearity(18));
        assert_eq!(AirspyGain::Sensitivity(18).to_string(), "sensitivity 18");
    }
}
