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
    let name = match d.model() {
        Some(m) => m.name(),
        None if d.product.is_empty() => &d.name,
        None => &d.product,
    };
    if d.serial.is_empty() { name.to_owned() } else { format!("{name} :: {}", d.serial) }
}

/// One value of a SoapySDR device string ("driver=rtlsdr, serial=1, ...").
#[cfg(feature = "soapy")]
fn soapy_arg<'a>(args: &'a str, key: &str) -> Option<&'a str> {
    args.split(',').filter_map(|p| p.split_once('=')).find(|(k, _)| k.trim() == key).map(|(_, v)| v.trim())
}

/// The line `xng devices` prints for a SoapySDR device: what to give
/// `--sdr` to open this one (its driver, and its serial when it has one a
/// device string can carry), then its label. An RTL-SDR Blog V4 or V4L is
/// named, since SoapyRTLSDR's label calls every dongle by its chipset.
#[cfg(feature = "soapy")]
fn soapy_line(d: &xng_sdr::soapy::DeviceSummary) -> String {
    let label = if d.label.is_empty() { &d.args } else { &d.label };
    let serial = soapy_arg(&d.args, "serial").filter(|s| !s.is_empty() && !s.contains(' '));
    // Where a native backend would take this driver's selector instead,
    // `backend=soapy` keeps the line true to the device it describes.
    let pin = if cfg!(feature = "rtlsdr") && d.driver == "rtlsdr" { ",backend=soapy" } else { "" };
    let selector = match serial {
        Some(sn) => format!("driver={},serial={sn}{pin}", d.driver),
        None => format!("driver={}{pin}", d.driver),
    };
    let model = xng_sdr::rtlsdr_model::BlogModel::from_usb_strings(
        soapy_arg(&d.args, "manufacturer").unwrap_or(""),
        soapy_arg(&d.args, "product").unwrap_or(""),
    )
    .filter(|_| d.driver == "rtlsdr");
    match model {
        Some(m) => format!("{selector} {label} [{}] (soapysdr)", m.name()),
        None => format!("{selector} {label} (soapysdr)"),
    }
}

/// Advice when several RTL-SDRs carry the same serial (they ship that way):
/// through SoapySDR only the first of them can be opened.
#[cfg(feature = "soapy")]
fn shared_rtlsdr_serials(devices: &[xng_sdr::soapy::DeviceSummary]) -> Option<String> {
    let serials: Vec<&str> =
        devices.iter().filter(|d| d.driver == "rtlsdr").filter_map(|d| soapy_arg(&d.args, "serial")).collect();
    let shared = serials.iter().find(|s| serials.iter().filter(|t| t == s).count() > 1)?;
    Some(format!(
        "{} RTL-SDRs share the serial {shared}, so serial={shared} opens only the first of them. \
         Give each its own, e.g. `rtl_eeprom -d 1 -s 00000002` (-d is the dongle's index in rtl_eeprom's \
         list), then unplug and replug it and pick it with --sdr driver=rtlsdr,serial=00000002.",
        serials.iter().filter(|t| t == &shared).count()
    ))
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
    let mut advice = None;
    #[cfg(feature = "soapy")]
    {
        let found = soapy_devices(filter, !lines.is_empty())?;
        lines.extend(found.iter().map(soapy_line));
        advice = shared_rtlsdr_serials(&found).or(advice);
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
    // A selector with a space in it (a serial can have one) cannot be read
    // back out of its line: then the hint goes without an example.
    match first_selector(&lines[0]) {
        Some(sel) => println!("Open one with --sdr and the text before its name, e.g. --sdr {sel}"),
        None => println!("Open one with --sdr and the text before its name (in quotes if it has a space)."),
    }
    #[cfg(feature = "soapy")]
    if let Some(advice) = advice {
        println!("{advice}");
    }
    Ok(())
}

/// The `--sdr` value a line of the list starts with.
#[cfg_attr(
    not(any(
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
    )),
    allow(dead_code)
)]
fn first_selector(line: &str) -> Option<&str> {
    let first = line.split(' ').next()?;
    // Every selector's last key is serial=, rtl=, uri= or backend=, or it is
    // a bare driver=: a first word that ends inside a serial is followed by
    // more of the selector, which shows as a second word holding `=`.
    let second = line.split(' ').nth(1).unwrap_or("");
    (!second.contains('=')).then_some(first)
}

#[cfg(all(test, feature = "soapy"))]
mod tests {
    use super::*;

    fn soapy_rtl(product: &str, serial: &str) -> xng_sdr::soapy::DeviceSummary {
        let manufacturer = if product.starts_with("Blog") { "RTLSDRBlog" } else { "Realtek" };
        xng_sdr::soapy::DeviceSummary {
            driver: "rtlsdr".into(),
            label: format!("Generic RTL2832U OEM :: {serial}"),
            args: format!(
                "driver=rtlsdr, label=Generic RTL2832U OEM :: {serial}, manufacturer={manufacturer}, \
                 product={product}, serial={serial}, tuner=Rafael Micro R828D"
            ),
        }
    }

    #[test]
    fn a_soapy_line_starts_with_what_opens_the_device_and_names_a_v4() {
        let v4 = soapy_line(&soapy_rtl("Blog V4", "00000004"));
        // With the native RTL-SDR backend compiled in, the line pins SoapySDR.
        let pinned = |sel: &str| Some(if cfg!(feature = "rtlsdr") { format!("{sel},backend=soapy") } else { sel.to_owned() });
        let sel = pinned("driver=rtlsdr,serial=00000004").unwrap();
        assert_eq!(v4, format!("{sel} Generic RTL2832U OEM :: 00000004 [RTL-SDR Blog V4] (soapysdr)"));
        assert_eq!(first_selector(&v4), pinned("driver=rtlsdr,serial=00000004").as_deref());
        // A serial with a space: the first word is not the whole selector.
        assert_eq!(first_selector("driver=rtlsdr,serial=air band,rtl=1 RTL2838UHIDIR (native librtlsdr)"), None);
        assert_eq!(first_selector("driver=airspy,serial=AB (native libairspy)"), Some("driver=airspy,serial=AB"));
        let plain = soapy_line(&soapy_rtl("RTL2838UHIDIR", "978uat"));
        assert_eq!(plain, format!("{} Generic RTL2832U OEM :: 978uat (soapysdr)", pinned("driver=rtlsdr,serial=978uat").unwrap()));
        assert!(soapy_line(&soapy_rtl("Blog V4L", "1")).contains("[RTL-SDR Blog V4L]"));
        // No serial, or none a device string can carry: the driver alone.
        let bare = xng_sdr::soapy::DeviceSummary { driver: "audio".into(), label: String::new(), args: "driver=audio".into() };
        assert_eq!(soapy_line(&bare), "driver=audio driver=audio (soapysdr)");
        // Another driver's product string is not an RTL-SDR's.
        let other = xng_sdr::soapy::DeviceSummary { driver: "hackrf".into(), ..soapy_rtl("Blog V4", "1") };
        assert!(!soapy_line(&other).contains("Blog V4]"));
    }

    #[test]
    fn dongles_that_share_a_serial_get_advice() {
        let three = [soapy_rtl("RTL2832U", "00000001"), soapy_rtl("Blog V4", "00000001"), soapy_rtl("RTL2838UHIDIR", "77")];
        let advice = shared_rtlsdr_serials(&three).unwrap();
        assert!(advice.starts_with("2 RTL-SDRs share the serial 00000001"), "{advice}");
        assert!(advice.contains("rtl_eeprom"), "{advice}");
        assert_eq!(shared_rtlsdr_serials(&three[1..]), None);
        assert_eq!(shared_rtlsdr_serials(&[]), None);
    }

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
