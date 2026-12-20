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
        let start = self.sdrplay_starting.then(Instant::now);
        let result = self.stream.read(&mut [buf], 1_000_000);
        if let Some(start) = start {
            let delay = startup_delay(&mut self.sdrplay_starting, &result, start.elapsed());
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
        }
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

// SDRplay can return Timeout immediately after activation (#450). Space out
// fast failures so the tenth attempt is at least 2.7 s after the first.
// Return each error to the caller so stop checks and retry limits still apply.
fn startup_delay(starting: &mut bool, result: &Result<usize, soapysdr::Error>, elapsed: Duration) -> Duration {
    match result {
        Ok(n) if *n > 0 => *starting = false,
        Err(e) if *starting && e.code == soapysdr::ErrorCode::Timeout => {
            return Duration::from_millis(300).saturating_sub(elapsed);
        }
        _ => {}
    }
    Duration::ZERO
}

#[cfg(test)]
mod tests {
    use super::{bias_setting_key, startup_delay, Duration};
    use soapysdr::{Error, ErrorCode};

    #[test]
    fn only_fast_timeouts_before_the_first_samples_are_paced() {
        let timeout = Err(Error { code: ErrorCode::Timeout, message: String::new() });
        let overflow = Err(Error { code: ErrorCode::Overflow, message: String::new() });
        let mut starting = true;
        let ms = Duration::from_millis;
        assert_eq!(startup_delay(&mut starting, &timeout, ms(0)), ms(300));
        assert_eq!(startup_delay(&mut starting, &timeout, ms(80)), ms(220));
        assert_eq!(startup_delay(&mut starting, &timeout, ms(1000)), ms(0));
        assert_eq!(startup_delay(&mut starting, &overflow, ms(0)), ms(0));
        assert_eq!(startup_delay(&mut starting, &Ok(0), ms(0)), ms(0));
        assert_eq!(startup_delay(&mut starting, &timeout, ms(0)), ms(300));
        assert_eq!(startup_delay(&mut starting, &Ok(1), ms(0)), ms(0));
        assert_eq!(startup_delay(&mut starting, &timeout, ms(0)), ms(0));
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
