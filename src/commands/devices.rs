//! `xng devices` — enumerate SDR hardware.
//!
//! Native backends (libairspy/libairspyhf, LimeSuite, SDRplay's API, librtlsdr, libfobos,
//! and the bladeRF, Pluto and USRP ones of `sdr_open_native`) are listed first when compiled in;
//! SoapySDR enumeration follows and honors the filter string. A device with
//! both a native backend and a Soapy module installed appears in both lists —
//! the native line shows the exact `--sdr` args that select the native path.

/// One SDR device xng can open.
#[derive(Clone, Debug, serde::Serialize)]
pub struct DeviceEntry {
    /// The exact `--sdr` selector that opens this device.
    pub selector: String,
    /// Human-readable name (the device's label, or its driver).
    pub label: String,
    /// Backend that serves it: "airspy", "airspyhf", "limesdr", "sdrplay",
    /// "bladerf", "pluto", "usrp", "rtlsdr", "fobos" or "soapysdr".
    pub backend: &'static str,
}

/// SoapySDR's devices. When SoapySDR cannot be used (not installed on
/// Windows, say) and a native backend already found devices, those are
/// kept: the problem is reported and SoapySDR contributes nothing. With
/// no native devices the error is the answer.
#[cfg(feature = "soapy")]
fn soapy_devices(filter: &str, have_native: bool) -> anyhow::Result<Vec<xng_sdr::soapy::DeviceSummary>> {
    soapy_or_native(xng_sdr::soapy::enumerate(filter).map_err(anyhow::Error::from), have_native)
}

#[cfg(feature = "soapy")]
fn soapy_or_native<T>(found: anyhow::Result<Vec<T>>, have_native: bool) -> anyhow::Result<Vec<T>> {
    match found {
        Err(e) if have_native => {
            tracing::warn!("SoapySDR devices not listed: {e}");
            Ok(Vec::new())
        }
        other => other,
    }
}

/// What tells one radio from another in a selector: its driver and its
/// serial number (or, for a Pluto, its libiio URI), lower-cased. `None`
/// when the selector has neither.
#[cfg_attr(not(feature = "soapy"), allow(dead_code))]
fn radio_key(selector: &str) -> Option<(String, String)> {
    let get = |key: &str| {
        selector
            .split(',')
            .filter_map(|p| p.split_once('='))
            .find(|(k, v)| k.trim() == key && !v.trim().is_empty())
            .map(|(_, v)| v.trim().to_ascii_lowercase())
    };
    Some((get("driver")?, get("serial").or_else(|| get("uri"))?))
}

/// RSPs the native SDRplay backend can open. Most machines have no SDRplay
/// API installed, or no service running: that is not an error here, just no
/// RSPs.
#[cfg(feature = "sdrplay")]
fn sdrplay_devices() -> Vec<xng_sdr::sdrplay::DeviceInfo> {
    if !xng_sdr::sdrplay::available() {
        return Vec::new();
    }
    xng_sdr::sdrplay::enumerate().unwrap_or_else(|e| {
        tracing::debug!("SDRplay RSPs not listed: {e}");
        Vec::new()
    })
}

/// The `--sdr` selector for an RTL-SDR: its serial, and its index too, since
/// dongles ship with the same serial (the index breaks the tie; a serial
/// that is unique finds its dongle whatever index it has today).
#[cfg(feature = "rtlsdr")]
fn rtlsdr_selector(d: &xng_sdr::rtlsdr::RtlDevice) -> String {
    if d.serial.is_empty() || d.serial.contains([',', '=']) {
        format!("driver=rtlsdr,rtl={}", d.index)
    } else {
        format!("driver=rtlsdr,serial={},rtl={}", d.serial, d.index)
    }
}

#[cfg(feature = "rtlsdr")]
fn rtlsdr_label(d: &xng_sdr::rtlsdr::RtlDevice) -> String {
    let name = if d.product.is_empty() { &d.name } else { &d.product };
    if d.serial.is_empty() { name.clone() } else { format!("{name} :: {}", d.serial) }
}

/// Enumerate every device the compiled-in backends can see. Native
/// backends come first; SoapySDR results honour `filter` (e.g.
/// "driver=rtlsdr").
#[cfg(any(
    feature = "soapy",
    feature = "airspy",
    feature = "airspyhf",
    feature = "limesdr",
    feature = "sdrplay",
    feature = "bladerf",
    feature = "pluto",
    feature = "usrp",
    feature = "rtlsdr",
    feature = "fobos"
))]
pub fn list(filter: &str) -> anyhow::Result<Vec<DeviceEntry>> {
    let mut out = Vec::new();
    #[cfg(feature = "airspy")]
    for sn in xng_sdr::airspy::enumerate()? {
        out.push(DeviceEntry {
            selector: format!("driver=airspy,serial={sn:016X}"),
            label: format!("Airspy {sn:016X}"),
            backend: "airspy",
        });
    }
    #[cfg(feature = "airspyhf")]
    for sn in xng_sdr::airspyhf::enumerate()? {
        out.push(DeviceEntry {
            selector: format!("driver=airspyhf,serial={sn:016X}"),
            label: format!("Airspy HF+ {sn:016X}"),
            backend: "airspyhf",
        });
    }
    #[cfg(feature = "fobos")]
    for sn in xng_sdr::fobos::enumerate()? {
        out.push(DeviceEntry {
            selector: format!("driver=fobos,serial={sn}"),
            label: format!("Fobos SDR {sn}"),
            backend: "fobos",
        });
    }
    #[cfg(feature = "sdrplay")]
    for d in sdrplay_devices() {
        out.push(DeviceEntry {
            selector: format!("driver=sdrplay,serial={}", d.serial),
            label: format!("SDRplay {} {}", d.model.name(), d.serial),
            backend: "sdrplay",
        });
    }
    #[cfg(feature = "limesdr")]
    for d in xng_sdr::limesdr::enumerate()? {
        out.push(DeviceEntry {
            selector: format!("driver=lime,serial={}", d.serial),
            label: format!("{} {}", d.name, d.serial),
            backend: "limesdr",
        });
    }
    for (selector, label, backend) in crate::sdr_open_native::list() {
        out.push(DeviceEntry { selector, label, backend });
    }
    #[cfg(feature = "rtlsdr")]
    for d in xng_sdr::rtlsdr::enumerate() {
        out.push(DeviceEntry { selector: rtlsdr_selector(&d), label: rtlsdr_label(&d), backend: "rtlsdr" });
    }
    #[cfg(feature = "soapy")]
    let native: Vec<(String, String)> = out.iter().filter_map(|d| radio_key(&d.selector)).collect();
    #[cfg(feature = "soapy")]
    for d in soapy_devices(filter, !out.is_empty())? {
        // A radio a native backend already listed is one radio, not two:
        // callers that plan work per entry (`xng atc setup`) would
        // otherwise give it two jobs.
        if radio_key(&d.args).is_some_and(|k| native.contains(&k)) {
            continue;
        }
        let label = if d.label.is_empty() { d.driver.clone() } else { d.label.clone() };
        // `backend=soapy` pins the SoapySDR path, so an Airspy that Soapy
        // enumerates is opened by the backend this entry names rather than
        // being rerouted to the native one. (xng strips the key before the
        // args reach SoapySDR.)
        let selector = if d.args.is_empty() { "backend=soapy".to_owned() } else { format!("{},backend=soapy", d.args) };
        out.push(DeviceEntry { selector, label, backend: "soapysdr" });
    }
    #[cfg(not(feature = "soapy"))]
    let _ = filter;
    Ok(out)
}

/// Built without any SDR backend: nothing to list.
#[cfg(not(any(
    feature = "soapy",
    feature = "airspy",
    feature = "airspyhf",
    feature = "limesdr",
    feature = "sdrplay",
    feature = "bladerf",
    feature = "pluto",
    feature = "usrp",
    feature = "rtlsdr",
    feature = "fobos"
)))]
pub fn list(_filter: &str) -> anyhow::Result<Vec<DeviceEntry>> {
    Ok(Vec::new())
}

#[cfg(not(any(
    feature = "soapy",
    feature = "airspy",
    feature = "airspyhf",
    feature = "limesdr",
    feature = "sdrplay",
    feature = "bladerf",
    feature = "pluto",
    feature = "usrp",
    feature = "rtlsdr",
    feature = "fobos"
)))]
pub fn run(_filter: &str) -> anyhow::Result<()> {
    anyhow::bail!("xng was built without SDR device support; rebuild with --features soapy")
}

#[cfg(any(
    feature = "soapy",
    feature = "airspy",
    feature = "airspyhf",
    feature = "limesdr",
    feature = "sdrplay",
    feature = "bladerf",
    feature = "pluto",
    feature = "usrp",
    feature = "rtlsdr",
    feature = "fobos"
))]
pub fn run(filter: &str) -> anyhow::Result<()> {
    let mut lines: Vec<String> = Vec::new();

    #[cfg(feature = "airspy")]
    for sn in xng_sdr::airspy::enumerate()? {
        lines.push(format!("driver=airspy,serial={sn:016X} (native libairspy)"));
    }
    #[cfg(feature = "airspyhf")]
    for sn in xng_sdr::airspyhf::enumerate()? {
        lines.push(format!("driver=airspyhf,serial={sn:016X} (native libairspyhf)"));
    }
    #[cfg(feature = "fobos")]
    for sn in xng_sdr::fobos::enumerate()? {
        lines.push(format!("driver=fobos,serial={sn} (native libfobos)"));
    }
    #[cfg(feature = "sdrplay")]
    for d in sdrplay_devices() {
        lines.push(format!("driver=sdrplay,serial={} ({}, native SDRplay API)", d.serial, d.model.name()));
    }
    #[cfg(feature = "limesdr")]
    for d in xng_sdr::limesdr::enumerate()? {
        lines.push(format!("driver=lime,serial={} {} (native LimeSuite)", d.serial, d.name));
    }
    for (selector, label, backend) in crate::sdr_open_native::list() {
        lines.push(format!("{selector} {label} (native {backend})"));
    }
    #[cfg(feature = "rtlsdr")]
    for d in xng_sdr::rtlsdr::enumerate() {
        lines.push(format!("{} {} (native librtlsdr)", rtlsdr_selector(&d), rtlsdr_label(&d)));
    }
    #[cfg(feature = "soapy")]
    for d in soapy_devices(filter, !lines.is_empty())? {
        let label = if d.label.is_empty() { &d.args } else { &d.label };
        lines.push(format!("driver={} {} (soapysdr)", d.driver, label));
    }
    #[cfg(not(feature = "soapy"))]
    let _ = filter;

    if lines.is_empty() {
        println!(
            "No SDR devices found{}.",
            if filter.is_empty() { String::new() } else { format!(" matching '{filter}'") }
        );
        return Ok(());
    }
    println!("{} device(s):", lines.len());
    for (i, line) in lines.iter().enumerate() {
        println!("  [{i}] {line}");
    }
    Ok(())
}

#[cfg(all(test, feature = "soapy"))]
mod tests {
    use super::*;

    #[test]
    fn a_radio_is_known_by_driver_and_serial_or_uri() {
        let key = |d: &str, s: &str| Some((d.to_owned(), s.to_owned()));
        assert_eq!(radio_key("driver=bladerf,serial=ABC123"), key("bladerf", "abc123"));
        assert_eq!(radio_key("driver=bladerf,label=x,serial=abc123,backend=soapy"), key("bladerf", "abc123"));
        assert_eq!(radio_key("driver=uhd,type=b200,serial=31A6F9B"), key("uhd", "31a6f9b"));
        assert_eq!(radio_key("driver=plutosdr,uri=usb:1.2.5"), key("plutosdr", "usb:1.2.5"));
        assert_ne!(radio_key("driver=rtlsdr,serial=abc123"), radio_key("driver=bladerf,serial=abc123"));
        assert_eq!(radio_key("driver=rtlsdr"), None);
        assert_eq!(radio_key("driver=rtlsdr,serial="), None);
    }

    #[test]
    fn a_soapy_failure_keeps_native_devices_but_is_the_answer_without_them() {
        let fail = || -> anyhow::Result<Vec<u8>> { Err(anyhow::anyhow!("SoapySDR is not installed")) };
        assert!(soapy_or_native(fail(), true).unwrap().is_empty());
        assert!(soapy_or_native(fail(), false).unwrap_err().to_string().contains("not installed"));
        assert_eq!(soapy_or_native(Ok(vec![1u8]), true).unwrap(), vec![1]);
    }

    #[cfg(feature = "rtlsdr")]
    #[test]
    fn an_rtlsdr_selector_carries_serial_and_index() {
        let d = |serial: &str| xng_sdr::rtlsdr::RtlDevice {
            index: 1,
            name: "Generic RTL2832U OEM".into(),
            manufacturer: "Realtek".into(),
            product: "RTL2838UHIDIR".into(),
            serial: serial.into(),
        };
        assert_eq!(rtlsdr_selector(&d("978uat")), "driver=rtlsdr,serial=978uat,rtl=1");
        assert_eq!(rtlsdr_label(&d("978uat")), "RTL2838UHIDIR :: 978uat");
        // SoapyRTLSDR's entry for the same dongle is the same radio.
        assert_eq!(
            radio_key(&rtlsdr_selector(&d("978uat"))),
            radio_key("driver=rtlsdr,label=Generic RTL2832U OEM :: 978uat,serial=978uat")
        );
        // No readable serial, or one a device string can't carry: the index.
        assert_eq!(rtlsdr_selector(&d("")), "driver=rtlsdr,rtl=1");
        assert_eq!(rtlsdr_selector(&d("a,b=c")), "driver=rtlsdr,rtl=1");
        assert_eq!(rtlsdr_label(&d("")), "RTL2838UHIDIR");
    }
}
