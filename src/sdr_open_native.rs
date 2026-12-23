//! Opening the native bladeRF, ADALM-Pluto and USRP backends from `--sdr`
//! arguments. Each is compiled in by its own feature (`bladerf`, `pluto`,
//! `usrp`); without it, or with `backend=soapy`, the radio goes to SoapySDR
//! as before.
//!
//! The device strings are the ones the SoapySDR modules take, so a station
//! set up for SoapyBladeRF, SoapyPlutoSDR or SoapyUHD keeps working:
//! `driver=bladerf[,serial=...]`, `driver=plutosdr[,uri=...|hostname=...]`,
//! `driver=uhd[,type=...,serial=...,addr=...]`.

use crate::sdr_args::SdrArgs;

type Opened = anyhow::Result<(Box<dyn xng_sdr::IqSource>, &'static str)>;

/// Which native backend a `driver=` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Radio {
    Bladerf,
    Pluto,
    Usrp,
}

impl Radio {
    pub fn of(driver: Option<&str>) -> Option<Self> {
        match driver.map(str::to_ascii_lowercase).as_deref() {
            Some("bladerf") => Some(Self::Bladerf),
            Some("plutosdr" | "pluto") => Some(Self::Pluto),
            Some("uhd" | "usrp") => Some(Self::Usrp),
            _ => None,
        }
    }

    /// Whether this build has the radio's native backend.
    pub fn compiled_in(self) -> bool {
        match self {
            Self::Bladerf => cfg!(feature = "bladerf"),
            Self::Pluto => cfg!(feature = "pluto"),
            Self::Usrp => cfg!(feature = "usrp"),
        }
    }
}

/// The radio `args` selects, when its native backend will open it.
pub fn native_radio(args: &SdrArgs) -> Option<Radio> {
    Radio::of(args.driver.as_deref()).filter(|r| r.compiled_in() && !args.force_soapy)
}

/// A key of the device string that xng leaves for the driver (`uri=...`).
#[cfg_attr(not(any(feature = "pluto", feature = "usrp")), allow(dead_code))]
fn driver_key<'a>(args: &'a SdrArgs, key: &str) -> Option<&'a str> {
    args.soapy.split(',').find_map(|part| part.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))
}

/// The device string without `driver=` and without the keys SoapyUHD
/// reads itself (`rx_subdev=`, `tx_subdev=`): what UHD takes as device
/// arguments.
#[cfg_attr(not(feature = "usrp"), allow(dead_code))]
fn uhd_device_args(args: &SdrArgs) -> String {
    args.soapy
        .split(',')
        .filter(|part| !["driver=", "rx_subdev=", "tx_subdev="].iter().any(|k| part.starts_with(k)))
        .collect::<Vec<_>>()
        .join(",")
}

/// The receive front end a USRP string selects: `set.subdev=`, or the
/// `rx_subdev=` key SoapyUHD takes for the same thing.
#[cfg_attr(not(feature = "usrp"), allow(dead_code))]
fn uhd_subdev(args: &SdrArgs) -> Option<String> {
    args.settings
        .iter()
        .rev()
        .find(|(k, _)| k == "subdev")
        .map(|(_, v)| v.clone())
        .or_else(|| driver_key(args, "rx_subdev").map(str::to_owned))
}

/// A Pluto's libiio URI from `uri=` or SoapyPlutoSDR's `hostname=`.
#[cfg_attr(not(feature = "pluto"), allow(dead_code))]
fn pluto_uri(args: &SdrArgs) -> Option<String> {
    driver_key(args, "uri")
        .map(str::to_owned)
        .or_else(|| driver_key(args, "hostname").map(|h| format!("ip:{h}")))
}

/// SoapySDR keys the native backend of `radio` has no use for, as the
/// warning names them.
fn ignored_keys(radio: Radio, args: &SdrArgs) -> Vec<String> {
    let mut keys = Vec::new();
    let usrp = radio == Radio::Usrp;
    if args.antenna.is_some() && !usrp {
        keys.push("antenna".to_owned());
    }
    if !usrp {
        keys.extend(args.gain_elements.iter().map(|(n, _)| format!("gain.{n}")));
    }
    keys.extend(
        args.settings
            .iter()
            .filter(|(k, _)| !(usrp && matches!(k.as_str(), "clock_source" | "subdev")))
            .map(|(k, _)| format!("set.{k}")),
    );
    keys
}

/// Open the radio `args` names on its native backend. `None` when the
/// driver is not one of these, its backend is not compiled in, or the
/// string says `backend=soapy`.
pub fn open(args: &SdrArgs, sample_rate: f64, center_hz: u64, gain: Option<f64>) -> Option<Opened> {
    let radio = native_radio(args)?;
    let ignored = ignored_keys(radio, args);
    if !ignored.is_empty() {
        tracing::warn!(
            "--sdr {} apply to SoapySDR devices only and are ignored by the native {} backend (add backend=soapy to use them)",
            ignored.join(", "),
            args.driver.as_deref().unwrap_or("")
        );
    }
    let _ = (sample_rate, center_hz, gain);
    match radio {
        #[cfg(feature = "bladerf")]
        Radio::Bladerf => Some(open_bladerf(args, sample_rate, center_hz, gain)),
        #[cfg(feature = "pluto")]
        Radio::Pluto => Some(open_pluto(args, sample_rate, center_hz, gain)),
        #[cfg(feature = "usrp")]
        Radio::Usrp => Some(open_usrp(args, sample_rate, center_hz, gain)),
        #[allow(unreachable_patterns)] // a radio whose feature is off never gets here
        _ => None,
    }
}

/// Behind a frequency converter the radio is tuned off the wanted frequency
/// and the source reports the wanted one.
#[cfg(any(feature = "bladerf", feature = "pluto", feature = "usrp"))]
fn finish<S: xng_sdr::IqSource + 'static>(
    src: S,
    args: &SdrArgs,
    center_hz: u64,
    tuned: u64,
    backend: &'static str,
) -> Opened {
    if args.offset_hz != 0 {
        tracing::info!(
            "frequency converter: offset {:+.3} MHz, {:.3} MHz is tuned at {:.3} MHz on the radio",
            args.offset_hz as f64 / 1e6,
            center_hz as f64 / 1e6,
            tuned as f64 / 1e6
        );
        return Ok((Box::new(xng_sdr::OffsetSource::new(src, args.offset_hz)), backend));
    }
    Ok((Box::new(src), backend))
}

#[cfg(feature = "bladerf")]
fn open_bladerf(args: &SdrArgs, sample_rate: f64, center_hz: u64, gain: Option<f64>) -> Opened {
    use xng_sdr::bladerf::{BladerfConfig, BladerfIqSource};
    let tuned = xng_sdr::converter_tuned_hz(center_hz, args.offset_hz)?;
    let src = BladerfIqSource::open(&BladerfConfig {
        serial: args.serial.clone(),
        sample_rate,
        center_freq_hz: tuned,
        gain_db: gain,
        bandwidth_hz: args.bandwidth_hz,
        bias: args.bias.unwrap_or(false),
        ppm: args.ppm.unwrap_or(0.0),
    })?;
    tracing::info!("bladerf (native): {}", src.summary);
    finish(src, args, center_hz, tuned, "bladerf")
}

#[cfg(feature = "pluto")]
fn open_pluto(args: &SdrArgs, sample_rate: f64, center_hz: u64, gain: Option<f64>) -> Opened {
    use xng_sdr::pluto::{PlutoConfig, PlutoIqSource};
    if args.bias == Some(true) {
        anyhow::bail!("--sdr bias=1: the Pluto has no bias tee");
    }
    let tuned = xng_sdr::converter_tuned_hz(center_hz, args.offset_hz)?;
    let src = PlutoIqSource::open(&PlutoConfig {
        uri: pluto_uri(args),
        serial: args.serial.clone(),
        sample_rate,
        center_freq_hz: tuned,
        gain_db: gain,
        bandwidth_hz: args.bandwidth_hz,
        ppm: args.ppm.unwrap_or(0.0),
    })?;
    tracing::info!("pluto (native): {}", src.summary);
    finish(src, args, center_hz, tuned, "pluto")
}

#[cfg(feature = "usrp")]
fn open_usrp(args: &SdrArgs, sample_rate: f64, center_hz: u64, gain: Option<f64>) -> Opened {
    use xng_sdr::usrp::{UsrpConfig, UsrpIqSource};
    if args.bias == Some(true) {
        anyhow::bail!("--sdr bias=1: the native usrp backend has no bias tee setting");
    }
    let setting = |key: &str| args.settings.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let tuned = xng_sdr::converter_tuned_hz(center_hz, args.offset_hz)?;
    let src = UsrpIqSource::open(&UsrpConfig {
        device_args: uhd_device_args(args),
        sample_rate,
        center_freq_hz: tuned,
        gain_db: gain,
        gain_elements: args.gain_elements.clone(),
        antenna: args.antenna.clone(),
        bandwidth_hz: args.bandwidth_hz,
        clock_source: setting("clock_source"),
        subdev: uhd_subdev(args),
        ppm: args.ppm.unwrap_or(0.0),
    })?;
    tracing::info!("usrp (native): {}", src.summary);
    finish(src, args, center_hz, tuned, "usrp")
}

/// The sample rates the radio `args` names can do, when its native backend
/// can say: a bladeRF is asked (briefly opened), a Pluto's are the
/// AD9361's. A USRP's depend on its master clock and are left to the open.
pub fn rate_caps(args: &SdrArgs) -> Option<crate::commands::scan::RateCaps> {
    #[cfg(any(feature = "bladerf", feature = "pluto"))]
    use crate::commands::scan::RateCaps;
    match native_radio(args)? {
        #[cfg(feature = "bladerf")]
        Radio::Bladerf => xng_sdr::bladerf::device_rates(args.serial.as_deref())
            .ok()
            .map(|(lo, hi)| RateCaps::Ranges(vec![(lo, hi, 0.0)])),
        #[cfg(feature = "pluto")]
        Radio::Pluto => {
            Some(RateCaps::Ranges(vec![(xng_sdr::pluto::MIN_RATE.ceil(), xng_sdr::pluto::MAX_RATE, 0.0)]))
        }
        _ => None,
    }
}

/// `(--sdr selector, label, backend)` of every radio the compiled-in
/// backends here can see, for `xng devices`.
pub fn list() -> Vec<(String, String, &'static str)> {
    #[allow(unused_mut)]
    let mut out: Vec<(String, String, &'static str)> = Vec::new();
    #[cfg(feature = "bladerf")]
    match xng_sdr::bladerf::enumerate() {
        Ok(serials) => out.extend(
            serials.into_iter().map(|sn| (format!("driver=bladerf,serial={sn}"), format!("bladeRF {sn}"), "bladerf")),
        ),
        Err(e) => tracing::warn!("bladeRF devices not listed: {e}"),
    }
    #[cfg(feature = "pluto")]
    match xng_sdr::pluto::enumerate() {
        Ok(found) => {
            out.extend(found.into_iter().map(|(uri, desc)| (format!("driver=plutosdr,uri={uri}"), desc, "pluto")))
        }
        Err(e) => tracing::warn!("Pluto devices not listed: {e}"),
    }
    #[cfg(feature = "usrp")]
    match xng_sdr::usrp::enumerate("") {
        Ok(found) => out.extend(found.into_iter().map(|a| (format!("driver=uhd,{a}"), format!("USRP {a}"), "usrp"))),
        Err(e) => tracing::warn!("USRP devices not listed: {e}"),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soapy_driver_names_select_the_radios() {
        for (driver, want) in [
            ("bladerf", Some(Radio::Bladerf)),
            ("plutosdr", Some(Radio::Pluto)),
            ("pluto", Some(Radio::Pluto)),
            ("uhd", Some(Radio::Usrp)),
            ("usrp", Some(Radio::Usrp)),
            ("UHD", Some(Radio::Usrp)),
            ("hackrf", None),
            ("rtlsdr", None),
        ] {
            assert_eq!(Radio::of(Some(driver)), want, "{driver}");
        }
        assert_eq!(Radio::of(None), None);
    }

    #[test]
    fn backend_soapy_keeps_a_radio_on_soapysdr() {
        for sdr in ["driver=bladerf,backend=soapy", "driver=plutosdr,backend=soapy", "driver=uhd,backend=soapy"] {
            assert_eq!(native_radio(&SdrArgs::parse(sdr)), None, "{sdr}");
        }
        let native = native_radio(&SdrArgs::parse("driver=bladerf"));
        assert_eq!(native.is_some(), cfg!(feature = "bladerf"));
    }

    #[test]
    fn a_pluto_is_found_by_uri_or_hostname() {
        assert_eq!(pluto_uri(&SdrArgs::parse("driver=plutosdr,uri=usb:1.2.5")).as_deref(), Some("usb:1.2.5"));
        assert_eq!(
            pluto_uri(&SdrArgs::parse("driver=plutosdr,hostname=192.168.2.1,ppm=1")).as_deref(),
            Some("ip:192.168.2.1")
        );
        assert_eq!(pluto_uri(&SdrArgs::parse("driver=plutosdr,gain.LNA=3")), None);
    }

    #[test]
    fn uhd_gets_the_device_string_without_the_driver_or_xng_keys() {
        let a = SdrArgs::parse("driver=uhd,type=b200,serial=31A6F9B,ppm=0.5,bias=0,antenna=RX2,offset=120M");
        assert_eq!(uhd_device_args(&a), "type=b200,serial=31A6F9B");
        assert_eq!(uhd_device_args(&SdrArgs::parse("driver=uhd")), "");
        let a = SdrArgs::parse("driver=uhd,type=x300,rx_subdev=B:0,tx_subdev=A:0");
        assert_eq!(uhd_device_args(&a), "type=x300");
        assert_eq!(uhd_subdev(&a).as_deref(), Some("B:0"));
        assert_eq!(uhd_subdev(&SdrArgs::parse("driver=uhd")), None);
    }

    #[test]
    fn only_keys_a_backend_cannot_use_are_reported() {
        let a = SdrArgs::parse("driver=x,antenna=RX2,gain.PGA=20,set.clock_source=external,set.foo=1");
        assert_eq!(ignored_keys(Radio::Usrp, &a), ["set.foo"]);
        assert_eq!(ignored_keys(Radio::Bladerf, &a), ["antenna", "gain.PGA", "set.clock_source", "set.foo"]);
        assert!(ignored_keys(Radio::Pluto, &SdrArgs::parse("driver=plutosdr,uri=usb:1.2.5,ppm=1")).is_empty());
    }
}
