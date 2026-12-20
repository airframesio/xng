//! SoapySDR-backed device capture.
//!
//! SoapySDR is the multi-vendor abstraction (and the only route to SDRplay,
//! whose API is proprietary). A pure-Rust driver path (seify/rtl-sdr-rs) can
//! slot in behind [`crate::IqSource`] later without touching decode cores.

use crate::{IqSource, SdrError};
use num_complex::Complex;
use std::time::{Duration, Instant};

/// Summary of an enumerated SoapySDR device.
#[derive(Debug, Clone)]
pub struct DeviceSummary {
    pub driver: String,
    pub label: String,
    pub args: String,
}

/// Enumerate available SoapySDR devices, optionally filtered by Soapy args
/// (e.g. `driver=rtlsdr`).
pub fn enumerate(filter: &str) -> Result<Vec<DeviceSummary>, SdrError> {
    crate::soapy_runtime::ensure().map_err(SdrError::Device)?;
    let devices = soapysdr::enumerate(filter).map_err(|e| SdrError::Device(e.to_string()))?;
    Ok(devices
        .into_iter()
        .map(|args| DeviceSummary {
            driver: args.get("driver").unwrap_or("unknown").to_owned(),
            label: args.get("label").unwrap_or("").to_owned(),
            args: args.to_string(),
        })
        .collect())
}

/// Advertised RX sample-rate ranges for the device `args` selects, as
/// `(min, max, step)` tuples in Hz (`step == 0.0` means the range is
/// continuous — the common case for RTL-SDR/HackRF/SDRplay). Returns an empty
/// vec when the device can't be opened or reports nothing, so callers fall
/// back to the mode's plan rate. Opens the device briefly (no RX stream) and
/// closes it on return.
pub fn sample_rate_ranges(args: &str) -> Vec<(f64, f64, f64)> {
    if crate::soapy_runtime::ensure().is_err() {
        return Vec::new();
    }
    let Ok(dev) = soapysdr::Device::new(args) else {
        return Vec::new();
    };
    dev.get_sample_rate_range(soapysdr::Direction::Rx, 0)
        .map(|ranges| ranges.iter().map(|r| (r.minimum, r.maximum, r.step)).collect())
        .unwrap_or_default()
}

/// Device setup beyond rate, frequency and overall gain.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SoapyTuning {
    /// RX antenna port name (e.g. `Antenna B` on an SDRplay).
    pub antenna: Option<String>,
    /// Frequency correction in ppm.
    pub ppm: Option<f64>,
    /// Added to every tuned frequency, in Hz (an upconverter's shift). The
    /// source still reports the frequency that was asked for.
    pub offset_hz: i64,
    /// Named gain stages in dB (e.g. `IFGR`, `LNA`).
    pub gain_elements: Vec<(String, f64)>,
    /// Driver settings (`key`, `value`), written after the device opens.
    pub settings: Vec<(String, String)>,
    /// Antenna bias tee on or off; `None` leaves the driver default. Written
    /// as the driver's own setting (see [`bias_setting_key`]).
    pub bias: Option<bool>,
    /// Analog baseband / IF filter width in Hz, set after the sample rate
    /// (which on some drivers picks a filter of its own).
    pub bandwidth_hz: Option<f64>,
}

/// The setting each SoapySDR module uses for its antenna bias tee, from the
/// device's driver key (`HackRF`, `SDRplay`, `RTLSDR`, `Airspy`). `None` for
/// modules without one.
pub fn bias_setting_key(driver_key: &str) -> Option<&'static str> {
    let k = driver_key.to_ascii_lowercase();
    if k.contains("hackrf") {
        Some("bias_tx") // SoapyHackRF: "Antenna port power control", RX too
    } else if k.contains("sdrplay") {
        Some("biasT_ctrl")
    } else if k.contains("rtl") || k == "airspy" {
        Some("biastee")
    } else {
        None
    }
}

/// The frequency to tune the hardware to for a wanted center frequency.
fn tuned_hz(center_hz: u64, offset_hz: i64) -> Result<f64, SdrError> {
    let f = center_hz as i64 + offset_hz;
    if f <= 0 {
        return Err(SdrError::Device(format!("frequency offset {offset_hz} Hz puts the tuned frequency at {f} Hz")));
    }
    Ok(f as f64)
}

/// A single-channel RX capture from a SoapySDR device.
pub struct SoapyIqSource {
    /// Kept for retuning.
    dev: soapysdr::Device,
    stream: soapysdr::RxStream<Complex<f32>>,
    sample_rate: f64,
    center_freq_hz: u64,
    /// Upconverter shift applied on every tune.
    offset_hz: i64,
    /// The stream starts on the first read, not at open: a station opens
    /// every radio before any decode loop runs, and an RTL-SDR streaming
    /// unread meanwhile fills its ~0.8 s of driver buffers and reports an
    /// overflow as soon as decoding starts.
    active: bool,
    sdrplay_starting: bool,
}

impl SoapyIqSource {
    /// Open a device by Soapy args (e.g. `driver=airspyhf`), tune it, and
    /// activate an RX stream on channel 0.
    pub fn open(args: &str, sample_rate: f64, center_freq_hz: u64, gain_db: Option<f64>) -> Result<Self, SdrError> {
        Self::open_with(args, sample_rate, center_freq_hz, gain_db, &SoapyTuning::default())
    }

    /// [`Self::open`] with an antenna port, frequency correction, an
    /// upconverter offset, per-stage gains and driver settings.
    pub fn open_with(
        args: &str,
        sample_rate: f64,
        center_freq_hz: u64,
        gain_db: Option<f64>,
        tuning: &SoapyTuning,
    ) -> Result<Self, SdrError> {
        crate::soapy_runtime::ensure().map_err(SdrError::Device)?;
        let dev = soapysdr::Device::new(args).map_err(|e| SdrError::Device(e.to_string()))?;
        let dir = soapysdr::Direction::Rx;
        // Settings first: some select the tuner or port the rest applies to.
        for (k, v) in &tuning.settings {
            dev.write_setting(k.as_str(), v.as_str())
                .map_err(|e| SdrError::Device(format!("setting {k}={v}: {e}")))?;
        }
        if let Some(on) = tuning.bias {
            let key = dev.driver_key().ok().and_then(|k| bias_setting_key(&k));
            match key {
                Some(key) => dev
                    .write_setting(key, if on { "true" } else { "false" })
                    .map_err(|e| SdrError::Device(format!("bias tee ({key}): {e}")))?,
                None if on => {
                    return Err(SdrError::Device(format!(
                        "this radio ({}) has no bias tee xng knows how to switch",
                        dev.driver_key().unwrap_or_default()
                    )))
                }
                None => {}
            }
        }
        if let Some(a) = &tuning.antenna {
            dev.set_antenna(dir, 0, a.as_str())
                .map_err(|e| SdrError::Device(format!("set_antenna {a}: {e}")))?;
        }
        dev.set_sample_rate(dir, 0, sample_rate)
            .map_err(|e| SdrError::Device(format!("set_sample_rate: {e}")))?;
        if let Some(bw) = tuning.bandwidth_hz {
            dev.set_bandwidth(dir, 0, bw)
                .map_err(|e| SdrError::Device(format!("set_bandwidth {bw} Hz: {e}")))?;
        }
        if let Some(ppm) = tuning.ppm {
            // SoapySDR's frequency correction is the "CORR" tuning component.
            dev.set_component_frequency(dir, 0, "CORR", ppm, ())
                .map_err(|e| SdrError::Device(format!("frequency correction {ppm} ppm: {e}")))?;
        }
        dev.set_frequency(dir, 0, tuned_hz(center_freq_hz, tuning.offset_hz)?, ())
            .map_err(|e| SdrError::Device(format!("set_frequency: {e}")))?;
        match gain_db {
            Some(g) => dev
                .set_gain(dir, 0, g)
                .map_err(|e| SdrError::Device(format!("set_gain: {e}")))?,
            None => {
                // Prefer hardware AGC where available, unless gain stages
                // are set by hand below.
                if dev.has_gain_mode(dir, 0).unwrap_or(false) {
                    let _ = dev.set_gain_mode(dir, 0, tuning.gain_elements.is_empty());
                }
            }
        }
        // After the overall gain, so a named stage is not overwritten by it.
        for (name, db) in &tuning.gain_elements {
            dev.set_gain_element(dir, 0, name.as_str(), *db)
                .map_err(|e| SdrError::Device(format!("gain {name}={db}: {e}")))?;
        }
        let stream = dev
            .rx_stream::<Complex<f32>>(&[0])
            .map_err(|e| SdrError::Device(format!("rx_stream: {e}")))?;
        let sdrplay_starting = dev.driver_key().is_ok_and(|key| key.eq_ignore_ascii_case("sdrplay"));
        Ok(Self {
            dev,
            stream,
            sample_rate,
            center_freq_hz,
            offset_hz: tuning.offset_hz,
            active: false,
            sdrplay_starting,
        })
    }
}

impl Drop for SoapyIqSource {
    fn drop(&mut self) {
        // Deactivate before the stream closes: skipping this leaves some
        // drivers (rtlsdr) wedged for the next open — observed as
        // stream-read timeouts when sequential dwells reuse one dongle.
        if self.active {
            let _ = self.stream.deactivate(None);
        }
    }
}

impl IqSource for SoapyIqSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn center_freq_hz(&self) -> u64 {
        self.center_freq_hz
    }

    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        if !self.active {
            self.stream
                .activate(None)
                .map_err(|e| SdrError::Device(format!("activate: {e}")))?;
            self.active = true;
        }
        let result = if self.sdrplay_starting {
            let result = startup_read(|timeout| self.stream.read(&mut [&mut *buf], timeout));
            if matches!(result, Ok(n) if n > 0) {
                self.sdrplay_starting = false;
            }
            result
        } else {
            self.stream.read(&mut [buf], 1_000_000)
        };
        result.map_err(|e| SdrError::Device(format!("stream read: {e}")))
    }

    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        self.dev
            .set_frequency(soapysdr::Direction::Rx, 0, tuned_hz(center_hz, self.offset_hz)?, ())
            .map_err(|e| SdrError::Device(format!("set_frequency: {e}")))?;
        self.center_freq_hz = center_hz;
        Ok(())
    }
}

// SDRplay can return Timeout immediately after activation (#450). Keep
// reading during a 300 ms window so arriving samples do not sit in the
// driver buffer. A persistent timeout still reaches the caller for its
// normal stop check and ten-error limit.
fn startup_read(mut read: impl FnMut(i64) -> Result<usize, soapysdr::Error>) -> Result<usize, soapysdr::Error> {
    let deadline = Instant::now() + Duration::from_millis(300);
    let mut timeout_us = 1_000_000;
    loop {
        let error = match read(timeout_us) {
            Err(e) if e.code == soapysdr::ErrorCode::Timeout => e,
            other => return other,
        };
        // Avoid spinning on immediate errors without leaving the stream
        // unattended for the entire window. Count driver wait time too.
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(error);
        }
        std::thread::sleep(remaining.min(Duration::from_millis(5)));
        timeout_us = deadline.saturating_duration_since(Instant::now()).as_micros() as i64;
        if timeout_us == 0 {
            return Err(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{bias_setting_key, startup_read, Duration, Instant};
    use soapysdr::{Error, ErrorCode};

    fn timeout() -> Result<usize, Error> {
        Err(Error { code: ErrorCode::Timeout, message: String::new() })
    }

    #[test]
    fn startup_reads_arriving_samples_within_the_retry_window() {
        let mut calls = 0;
        let samples = startup_read(|us| {
            calls += 1;
            if calls == 1 {
                assert_eq!(us, 1_000_000);
                return timeout();
            }
            assert!((1..=300_000).contains(&us));
            Ok(512)
        });
        assert_eq!(samples.unwrap(), 512);
        assert_eq!(calls, 2);
    }

    #[test]
    fn startup_returns_persistent_timeouts_and_propagates_other_errors() {
        let start = Instant::now();
        let error = startup_read(|_| timeout()).unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout);
        assert!(start.elapsed() >= Duration::from_millis(300));

        let mut calls = 0;
        let error = startup_read(|_| {
            calls += 1;
            Err(Error { code: ErrorCode::Overflow, message: String::new() })
        });
        assert_eq!(error.unwrap_err().code, ErrorCode::Overflow);
        assert_eq!(calls, 1);
    }

    #[test]
    fn bias_keys_follow_the_soapy_module() {
        assert_eq!(bias_setting_key("HackRF"), Some("bias_tx"));
        assert_eq!(bias_setting_key("SDRplay"), Some("biasT_ctrl"));
        assert_eq!(bias_setting_key("RTLSDR"), Some("biastee"));
        assert_eq!(bias_setting_key("Airspy"), Some("biastee"));
        assert_eq!(bias_setting_key("AirspyHF"), None);
        assert_eq!(bias_setting_key("lime"), None);
    }
}
