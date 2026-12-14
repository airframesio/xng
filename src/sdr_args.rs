//! `--sdr` argument parsing: SoapySDR-style comma-separated `key=value` pairs.
//!
//! The same string serves both backends. `driver=airspy` / `driver=airspyhf`
//! route to the native libairspy/libairspyhf backends when compiled in (and
//! fall through to SoapySDR otherwise); `backend=soapy` forces SoapySDR even
//! when a native backend exists.

pub struct SdrArgs {
    pub driver: Option<String>,
    pub serial: Option<String>,
    /// `bias=1` / `bias=0`: antenna bias tee on or off. The native backends
    /// and SoapySDR (HackRF, SDRplay, RTL-SDR, Airspy modules) all honor it;
    /// `None` leaves the radio's own default (off).
    pub bias: Option<bool>,
    /// `bandwidth=FREQ`: analog baseband / IF filter width (SoapySDR), e.g.
    /// `bandwidth=8M`. Unset: the driver's choice for the sample rate.
    pub bandwidth_hz: Option<f64>,
    /// `backend=soapy` — skip native routing.
    pub force_soapy: bool,
    /// `antenna=NAME`: RX antenna port (SoapySDR).
    pub antenna: Option<String>,
    /// `ppm=N`: frequency correction in ppm (SoapySDR).
    pub ppm: Option<f64>,
    /// `offset=FREQ`: added to every tuned frequency, for an upconverter
    /// (e.g. `offset=120M` for a SpyVerter, `offset=125M` for a Ham It Up;
    /// `offset=-125M` for a downconverter). `upconverter=120M` and
    /// `downconverter=1998M` say the same with the sign implied. All
    /// backends, native Airspy included.
    pub offset_hz: i64,
    /// `gain.NAME=dB`: a named gain stage (e.g. `gain.IFGR=40`). SoapySDR.
    pub gain_elements: Vec<(String, f64)>,
    /// `set.KEY=VALUE`: a driver setting (e.g. `set.rfnotch_ctrl=true`). SoapySDR.
    pub settings: Vec<(String, String)>,
    /// Keys above whose value could not be read.
    pub errors: Vec<String>,
    /// The argument string with xng-only keys stripped, for SoapySDR.
    pub soapy: String,
}

impl SdrArgs {
    pub fn parse(s: &str) -> Self {
        let mut out = Self {
            driver: None,
            serial: None,
            bias: None,
            bandwidth_hz: None,
            force_soapy: false,
            antenna: None,
            ppm: None,
            offset_hz: 0,
            gain_elements: Vec::new(),
            settings: Vec::new(),
            errors: Vec::new(),
            soapy: String::new(),
        };
        let mut soapy_parts: Vec<&str> = Vec::new();
        for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            match k {
                "driver" => out.driver = Some(v.to_owned()),
                "serial" => out.serial = Some(v.to_owned()),
                "bias" | "bias_tee" | "biastee" => {
                    match v.to_ascii_lowercase().as_str() {
                        "1" | "true" | "yes" | "on" | "" => out.bias = Some(true),
                        "0" | "false" | "no" | "off" => out.bias = Some(false),
                        _ => out.errors.push(format!("{k}={v}: expected 1 or 0")),
                    }
                    continue; // applied by xng, not a SoapySDR device argument
                }
                "bandwidth" | "bw" => {
                    match crate::freq::parse_hz(v) {
                        Ok(hz) if hz > 0 => out.bandwidth_hz = Some(hz as f64),
                        _ => out.errors.push(format!("{k}={v}: not a bandwidth (e.g. 8M)")),
                    }
                    continue;
                }
                "backend" => {
                    out.force_soapy = v == "soapy";
                    continue; // xng-only key; never forward
                }
                "antenna" => {
                    out.antenna = Some(v.to_owned());
                    continue;
                }
                "ppm" => {
                    match v.parse::<f64>() {
                        Ok(p) if p.is_finite() => out.ppm = Some(p),
                        _ => out.errors.push(format!("ppm={v}: not a number")),
                    }
                    continue;
                }
                "offset" | "freq_offset" | "upconverter" | "downconverter" => {
                    let (neg, mag) = match v.strip_prefix('-') {
                        Some(m) => (true, m),
                        None => (false, v.strip_prefix('+').unwrap_or(v)),
                    };
                    // A downconverter's LO is subtracted: downconverter=1998M
                    // is offset=-1998M.
                    let neg = neg != (k == "downconverter");
                    match crate::freq::parse_hz(mag) {
                        Ok(hz) => out.offset_hz = if neg { -(hz as i64) } else { hz as i64 },
                        Err(_) => out.errors.push(format!("{k}={v}: not a frequency (e.g. 120M)")),
                    }
                    continue;
                }
                _ if k.starts_with("gain.") && k.len() > 5 => {
                    match v.parse::<f64>() {
                        Ok(db) if db.is_finite() => out.gain_elements.push((k[5..].to_owned(), db)),
                        _ => out.errors.push(format!("{k}={v}: not a gain in dB")),
                    }
                    continue;
                }
                _ if k.starts_with("set.") && k.len() > 4 => {
                    out.settings.push((k[4..].to_owned(), v.to_owned()));
                    continue;
                }
                _ => {}
            }
            soapy_parts.push(part);
        }
        out.soapy = soapy_parts.join(",");
        out
    }
}

impl SdrArgs {
    /// True when any SoapySDR-only setup key was given.
    /// (`offset=` is not one: native backends apply it too.)
    pub fn has_soapy_setup(&self) -> bool {
        self.antenna.is_some()
            || self.bandwidth_hz.is_some()
            || self.ppm.is_some()
            || !self.gain_elements.is_empty()
            || !self.settings.is_empty()
    }
}

/// Airspy serials are 64-bit values conventionally printed as 16 hex digits
/// (as by `airspy_info` and `xng devices`).
#[cfg_attr(not(any(feature = "airspy", feature = "airspyhf")), allow(dead_code))]
pub fn parse_airspy_serial(s: &str) -> anyhow::Result<u64> {
    let t = s.trim().trim_start_matches("0x").trim_start_matches("0X");
    u64::from_str_radix(t, 16)
        .map_err(|_| anyhow::anyhow!("invalid Airspy serial '{s}' (expected hex, e.g. 644064DC2B583BD3)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_driver_serial_and_bias() {
        let a = SdrArgs::parse("driver=airspy,serial=644064DC2B583BD3,bias=1");
        assert_eq!(a.driver.as_deref(), Some("airspy"));
        assert_eq!(a.serial.as_deref(), Some("644064DC2B583BD3"));
        assert_eq!(a.bias, Some(true));
        assert!(!a.force_soapy);
        assert_eq!(a.soapy, "driver=airspy,serial=644064DC2B583BD3");
    }

    #[test]
    fn bias_and_bandwidth_are_read_and_not_forwarded() {
        let a = SdrArgs::parse("driver=hackrf,serial=0000000000000000a06063c8234e6a5f,bias=0,bandwidth=8M");
        assert_eq!(a.bias, Some(false));
        assert_eq!(a.bandwidth_hz, Some(8_000_000.0));
        assert_eq!(a.soapy, "driver=hackrf,serial=0000000000000000a06063c8234e6a5f");
        assert!(a.has_soapy_setup());
        assert_eq!(SdrArgs::parse("driver=sdrplay,bias_tee=on").bias, Some(true));
        assert_eq!(SdrArgs::parse("driver=sdrplay").bias, None);
        assert_eq!(SdrArgs::parse("driver=hackrf,bias=maybe,bw=wide").errors.len(), 2);
    }

    #[test]
    fn backend_soapy_is_stripped_from_forwarded_args() {
        let a = SdrArgs::parse("driver=airspy,backend=soapy,serial=AA");
        assert!(a.force_soapy);
        assert_eq!(a.soapy, "driver=airspy,serial=AA");
    }

    #[test]
    fn empty_and_plain_soapy_args_pass_through() {
        let a = SdrArgs::parse("");
        assert!(a.driver.is_none());
        assert_eq!(a.soapy, "");
        let b = SdrArgs::parse("driver=rtlsdr,rtl=0");
        assert_eq!(b.driver.as_deref(), Some("rtlsdr"));
        assert_eq!(b.soapy, "driver=rtlsdr,rtl=0");
    }

    #[test]
    fn device_setup_keys_are_read_and_not_forwarded() {
        let a = SdrArgs::parse(
            "driver=sdrplay,antenna=Antenna B,ppm=0.5,offset=125M,gain.IFGR=40,gain.RFGR=2,set.rfnotch_ctrl=true,serial=12",
        );
        assert_eq!(a.antenna.as_deref(), Some("Antenna B"));
        assert_eq!(a.ppm, Some(0.5));
        assert_eq!(a.offset_hz, 125_000_000);
        assert_eq!(a.gain_elements, [("IFGR".to_string(), 40.0), ("RFGR".to_string(), 2.0)]);
        assert_eq!(a.settings, [("rfnotch_ctrl".to_string(), "true".to_string())]);
        assert!(a.errors.is_empty());
        assert!(a.has_soapy_setup());
        assert_eq!(a.soapy, "driver=sdrplay,serial=12");
        assert_eq!(SdrArgs::parse("offset=-125000k").offset_hz, -125_000_000);
        assert!(!SdrArgs::parse("driver=rtlsdr").has_soapy_setup());
    }

    #[test]
    fn converter_aliases_imply_the_sign() {
        // SpyVerter on an RTL-SDR, as Airwaves OS writes it.
        let a = SdrArgs::parse("driver=rtlsdr,serial=978uat,offset=120M");
        assert_eq!(a.offset_hz, 120_000_000);
        assert_eq!(a.soapy, "driver=rtlsdr,serial=978uat");
        assert!(!a.has_soapy_setup(), "offset alone must not warn on native backends");
        assert_eq!(SdrArgs::parse("upconverter=125M").offset_hz, 125_000_000);
        assert_eq!(SdrArgs::parse("downconverter=1998M").offset_hz, -1_998_000_000);
        assert_eq!(SdrArgs::parse("freq_offset=+120M").offset_hz, 120_000_000);
        assert_eq!(SdrArgs::parse("upconverter=far").errors.len(), 1);
    }

    #[test]
    fn unreadable_setup_values_are_reported() {
        let a = SdrArgs::parse("driver=rtlsdr,ppm=lots,offset=far,gain.LNA=high");
        assert_eq!(a.errors.len(), 3, "{:?}", a.errors);
        assert_eq!(a.soapy, "driver=rtlsdr");
    }

    #[test]
    fn serial_parses_as_hex() {
        assert_eq!(parse_airspy_serial("0x10").unwrap(), 16);
        assert_eq!(parse_airspy_serial("644064DC2B583BD3").unwrap(), 0x644064DC2B583BD3);
        assert!(parse_airspy_serial("not-a-serial").is_err());
    }
}
