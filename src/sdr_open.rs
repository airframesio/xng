//! Opening SDR devices from `--sdr`-style selector strings, and probing
//! what sample rates they can do. Shared by the CLI commands and anything
//! embedding the decode engine (e.g. the desktop app).

/// Open an SDR from `--sdr` args, returning the source and the backend that
/// served it. `driver=airspy` / `driver=airspyhf` / `driver=hackrf` /
/// `driver=lime` / `driver=rx888` / `driver=sdrplay` / `driver=rtlsdr` / `driver=fobos` use the native backends
/// when compiled in (falling through to SoapySDR otherwise, where a
/// module for the radio may exist); `backend=soapy` forces the fallthrough.
/// `driver=bladerf`, `driver=plutosdr` and `driver=uhd` do the same through
/// [`crate::sdr_open_native`].
pub fn open_sdr(
    sdr: &str,
    sample_rate: f64,
    center_hz: u64,
    gain: Option<f64>,
) -> anyhow::Result<(Box<dyn xng_sdr::IqSource>, &'static str)> {
    open_sdr_for(sdr, sample_rate, center_hz, gain, None)
}

/// [`open_sdr`] for a session of a known mode, so radios without AGC (the
/// HackRF) start at gains that suit it when none were given.
pub fn open_sdr_for(
    sdr: &str,
    sample_rate: f64,
    center_hz: u64,
    gain: Option<f64>,
    mode: Option<xng_types::Mode>,
) -> anyhow::Result<(Box<dyn xng_sdr::IqSource>, &'static str)> {
    let args = crate::sdr_args::SdrArgs::parse(sdr);
    if let Some(e) = args.errors.first() {
        anyhow::bail!("--sdr {e}");
    }
    #[cfg(any(feature = "airspy", feature = "airspyhf"))]
    if !args.force_soapy && matches!(args.driver.as_deref(), Some("airspy" | "airspyhf")) && args.has_soapy_setup() {
        tracing::warn!(
            "--sdr antenna/bandwidth/gain.*/set.* keys apply to SoapySDR devices only and are ignored by the native {} backend (add backend=soapy to use them)",
            args.driver.as_deref().unwrap_or("")
        );
    }
    if ppm_ignored(&args) {
        tracing::warn!("--sdr ppm is not supported on the Airspy HF+ and is ignored");
    }
    let native_airspy = cfg!(feature = "airspy") && !args.force_soapy && args.driver.as_deref() == Some("airspy");
    if args.airspy_gain.is_set() && !native_airspy {
        tracing::warn!(
            "--sdr linearity/sensitivity/lna/mixer/vga keys set the native Airspy R2/Mini backend's gain and are ignored here"
        );
    }
    match args.driver.as_deref() {
        Some("airspy") if !args.force_soapy => {
            #[cfg(feature = "airspy")]
            {
                let serial =
                    args.serial.as_deref().map(crate::sdr_args::parse_airspy_serial).transpose()?;
                let g = airspy_gain(&args.airspy_gain, gain);
                tracing::info!("airspy gain: {g}");
                let ppm = args.ppm.unwrap_or(0.0);
                let tuned = xng_sdr::converter_tuned_hz(center_hz, args.offset_hz)?;
                let src = xng_sdr::airspy::AirspyIqSource::open(
                    serial,
                    sample_rate,
                    tuned,
                    ppm,
                    g,
                    args.bias.unwrap_or(false),
                )?;
                if ppm != 0.0 {
                    tracing::info!("airspy tuning corrected {ppm:+.3} ppm");
                }
                if args.offset_hz != 0 {
                    log_offset(args.offset_hz, center_hz, tuned);
                    return Ok((Box::new(xng_sdr::OffsetSource::new(src, args.offset_hz)), "airspy"));
                }
                return Ok((Box::new(src), "airspy"));
            }
        }
        Some("hackrf") if !args.force_soapy => {
            #[cfg(feature = "hackrf")]
            {
                return open_hackrf(&args, sample_rate, center_hz, gain, mode);
            }
        }
        Some("fobos") if !args.force_soapy => {
            #[cfg(feature = "fobos")]
            {
                // Without libfobos, a SoapyFobosSDR module may still open it.
                #[cfg(feature = "soapy")]
                if let Err(e) = xng_sdr::fobos::require() {
                    tracing::warn!("{e}. Trying SoapySDR instead");
                    return open_soapy(&args, sample_rate, center_hz, gain, mode);
                }
                return open_fobos(&args, sample_rate, center_hz, gain);
            }
        }
        Some("rx888") if !args.force_soapy => {
            #[cfg(feature = "rx888")]
            {
                return open_rx888(&args, sample_rate, center_hz, gain);
            }
        }
        Some("sdrplay") if !args.force_soapy => {
            #[cfg(feature = "sdrplay")]
            if let Some(opened) = open_sdrplay(&args, sample_rate, center_hz, gain)? {
                return Ok(opened);
            }
        }
        Some("lime" | "limesdr") if !args.force_soapy => {
            #[cfg(feature = "limesdr")]
            {
                return open_limesdr(&args, sample_rate, center_hz, gain);
            }
        }
        Some("rtlsdr") if !args.force_soapy => {
            #[cfg(feature = "rtlsdr")]
            {
                return open_rtlsdr(&args, sample_rate, center_hz, gain);
            }
        }
        Some("airspyhf") if !args.force_soapy => {
            #[cfg(feature = "airspyhf")]
            {
                let serial =
                    args.serial.as_deref().map(crate::sdr_args::parse_airspy_serial).transpose()?;
                let tuned = xng_sdr::converter_tuned_hz(center_hz, args.offset_hz)?;
                if tuned > u32::MAX as u64 {
                    anyhow::bail!("airspyhf can't tune {tuned} Hz (offset={} Hz)", args.offset_hz);
                }
                let src = xng_sdr::airspyhf::AirspyHfIqSource::open(
                    serial,
                    sample_rate,
                    tuned,
                    gain,
                    args.bias.unwrap_or(false),
                )?;
                if args.offset_hz != 0 {
                    log_offset(args.offset_hz, center_hz, tuned);
                    return Ok((Box::new(xng_sdr::OffsetSource::new(src, args.offset_hz)), "airspyhf"));
                }
                return Ok((Box::new(src), "airspyhf"));
            }
        }
        // bladeRF, Pluto and USRP, where their backends are compiled in.
        _ => {
            if let Some(opened) = crate::sdr_open_native::open(&args, sample_rate, center_hz, gain) {
                return opened;
            }
        }
    }
    open_soapy(&args, sample_rate, center_hz, gain, mode)
}

/// Whether `ppm=` is set for a radio that can't apply it: the Airspy HF+. The
/// native backend has no such setting, and SoapyAirspyHF accepts the
/// correction without using it.
fn ppm_ignored(args: &crate::sdr_args::SdrArgs) -> bool {
    args.driver.as_deref() == Some("airspyhf") && args.ppm.is_some_and(|p| p != 0.0)
}

/// Antenna port power for the native HackRF backend: `bias=`, or
/// SoapyHackRF's own `set.bias_tx=` so a device string written for the
/// plugin powers the same antenna. The two may not disagree. Off when
/// neither is given, as on SoapyHackRF.
#[cfg_attr(not(feature = "hackrf"), allow(dead_code))]
fn hackrf_bias(args: &crate::sdr_args::SdrArgs) -> anyhow::Result<bool> {
    let soapy = match args.settings.iter().rev().find(|(k, _)| k == "bias_tx") {
        None => None,
        Some((_, v)) => match v.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" => Some(false),
            _ => anyhow::bail!("--sdr set.bias_tx={v}: use true or false (or bias=1 / bias=0)"),
        },
    };
    match (args.bias, soapy) {
        (Some(b), Some(s)) if b != s => {
            anyhow::bail!("--sdr bias={} and set.bias_tx={s} disagree: give one", u8::from(b))
        }
        (b, s) => Ok(b.or(s).unwrap_or(false)),
    }
}

/// The native HackRF backend: `gain.AMP` / `gain.LNA` / `gain.VGA` (or an
/// overall `gain`) set the stages, `ppm` corrects the radio's clock at the
/// source, `bandwidth` the baseband filter, `bias` the antenna power, and
/// `offset` a frequency converter. With no gain given, the per-mode
/// defaults of [`crate::sdr_defaults::hackrf_gains`] apply, as on SoapySDR.
#[cfg(feature = "hackrf")]
fn open_hackrf(
    args: &crate::sdr_args::SdrArgs,
    sample_rate: f64,
    center_hz: u64,
    gain: Option<f64>,
    mode: Option<xng_types::Mode>,
) -> anyhow::Result<(Box<dyn xng_sdr::IqSource>, &'static str)> {
    use xng_sdr::hackrf::{HackrfConfig, HackrfIqSource};
    let bias = hackrf_bias(args)?;
    if args.antenna.is_some() || args.settings.iter().any(|(k, _)| k != "bias_tx") {
        tracing::warn!("--sdr antenna/set.* keys are SoapySDR keys and are ignored by the native hackrf backend");
    }
    let hw_gain = hackrf_gain(args, gain, mode)?;
    let tuned = xng_sdr::converter_tuned_hz(center_hz, args.offset_hz)?;
    let cfg = HackrfConfig {
        serial: args.serial.clone(),
        sample_rate,
        center_freq_hz: tuned,
        gain: hw_gain.clone(),
        baseband_filter_hz: Some(args.bandwidth_hz.unwrap_or_else(|| crate::sdr_defaults::hackrf_filter_hz(sample_rate))),
        bias,
        ppm: args.ppm.unwrap_or(0.0),
    };
    let src = HackrfIqSource::open(&cfg)?;
    tracing::info!(
        "hackrf (native, libhackrf {}): {hw_gain}, filter {:.2} MHz{}{}",
        xng_sdr::hackrf::lib_version().0,
        HackrfIqSource::filter_for(cfg.baseband_filter_hz.unwrap_or(0.0)) as f64 / 1e6,
        if cfg.ppm != 0.0 { format!(", clock corrected {:+.3} ppm", cfg.ppm) } else { String::new() },
        if cfg.bias { ", bias tee on" } else { "" }
    );
    if args.offset_hz != 0 {
        log_offset(args.offset_hz, center_hz, tuned);
        return Ok((Box::new(xng_sdr::OffsetSource::new(src, args.offset_hz)), "hackrf"));
    }
    Ok((Box::new(src), "hackrf"))
}

/// The native Fobos SDR backend: `gain.LNA` / `gain.VGA` (or an overall
/// gain, split LNA first), `ppm=`, `serial=`, `offset=` and
/// `set.clock=external` for the 10 MHz reference input. The radio has no
/// AGC and no bias tee; its filters follow the sample rate.
/// `antenna=HF1` / `antenna=HF2` take an HF input (direct sampling, fixed
/// gain) instead of the RF input.
#[cfg(feature = "fobos")]
fn open_fobos(
    args: &crate::sdr_args::SdrArgs,
    sample_rate: f64,
    center_hz: u64,
    gain: Option<f64>,
) -> anyhow::Result<(Box<dyn xng_sdr::IqSource>, &'static str)> {
    use xng_sdr::fobos::{FobosConfig, FobosIqSource};
    if args.bias == Some(true) {
        anyhow::bail!("--sdr bias=1: the Fobos SDR has no bias tee");
    }
    if args.bandwidth_hz.is_some() {
        tracing::warn!("--sdr bandwidth is ignored by the native fobos backend (its filter follows the sample rate)");
    }
    let input = fobos_input(args)?;
    let external_clock = fobos_clock(args)?;
    let hw_gain = fobos_gain(args, gain)?;
    if input.is_direct() && (gain.is_some() || !args.gain_elements.is_empty()) {
        tracing::warn!("the Fobos SDR's HF inputs have a fixed gain: the gain setting is ignored");
    }
    let tuned = xng_sdr::converter_tuned_hz(center_hz, args.offset_hz)?;
    let cfg = FobosConfig {
        serial: args.serial.clone(),
        input,
        sample_rate,
        center_freq_hz: tuned,
        gain: hw_gain,
        external_clock,
        ppm: args.ppm.unwrap_or(0.0),
    };
    let src = FobosIqSource::open(&cfg)?;
    let info = src.board_info();
    let front = match input {
        xng_sdr::fobos::FobosInput::Rf => hw_gain.to_string(),
        hf => format!(
            "{} input sampled directly at {} MS/s, fixed gain",
            if hf == xng_sdr::fobos::FobosInput::Hf1 { "HF1" } else { "HF2" },
            xng_sdr::fobos::DIRECT_ADC_RATE / 1_000_000
        ),
    };
    tracing::info!(
        "fobos (native, libfobos {}): serial {}, hw {}, fw {}; {front}{}{}",
        xng_sdr::fobos::lib_version()?,
        info.serial,
        info.hw_revision,
        info.fw_version,
        if external_clock { ", external clock" } else { "" },
        if cfg.ppm != 0.0 { format!(", tuning corrected {:+.3} ppm", cfg.ppm) } else { String::new() },
    );
    if args.offset_hz != 0 {
        log_offset(args.offset_hz, center_hz, tuned);
        return Ok((Box::new(xng_sdr::OffsetSource::new(src, args.offset_hz)), "fobos"));
    }
    Ok((Box::new(src), "fobos"))
}

/// The Fobos SDR connector `antenna=` names: `RF` (the default), `HF1` or
/// `HF2`.
#[cfg(feature = "fobos")]
fn fobos_input(args: &crate::sdr_args::SdrArgs) -> anyhow::Result<xng_sdr::fobos::FobosInput> {
    use xng_sdr::fobos::FobosInput;
    match args.antenna.as_deref().map(str::to_ascii_lowercase).as_deref() {
        None | Some("rf" | "rx") => Ok(FobosInput::Rf),
        Some("hf1") => Ok(FobosInput::Hf1),
        Some("hf2") => Ok(FobosInput::Hf2),
        Some(other) => anyhow::bail!("--sdr antenna={other}: the Fobos SDR has RF, HF1 and HF2"),
    }
}

/// `set.clock=external` / `set.clock=internal` for the native Fobos backend
/// (the only `set.*` key it has); anything else is refused so a typo, or a
/// SoapyFobosSDR setting it cannot do, is not silently dropped.
#[cfg_attr(not(feature = "fobos"), allow(dead_code))]
fn fobos_clock(args: &crate::sdr_args::SdrArgs) -> anyhow::Result<bool> {
    let mut external = false;
    for (k, v) in &args.settings {
        match (k.to_ascii_lowercase().as_str(), v.to_ascii_lowercase().as_str()) {
            ("clock", "external" | "ext") => external = true,
            ("clock", "internal" | "int") => external = false,
            ("clock", _) => anyhow::bail!("--sdr set.clock={v}: expected internal or external"),
            ("direct_samp", _) => anyhow::bail!(
                "--sdr set.direct_samp: on the native fobos backend, choose an HF input with antenna=HF1 or antenna=HF2"
            ),
            _ => anyhow::bail!("--sdr set.{k}: the native fobos backend has set.clock=internal|external only"),
        }
    }
    Ok(external)
}

/// The native Fobos SDR's stage gains for `--sdr` and `--gain`: named
/// stages win, a missing one comes from the overall gain, and with neither
/// the default is the LNA at its highest step and 20 dB in the VGA.
#[cfg(feature = "fobos")]
fn fobos_gain(args: &crate::sdr_args::SdrArgs, gain: Option<f64>) -> anyhow::Result<xng_sdr::fobos::FobosGain> {
    use xng_sdr::fobos::FobosGain;
    // The last of a repeated stage wins, as on the other native backends.
    let stage =
        |name: &str| args.gain_elements.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, db)| *db);
    let unknown: Vec<&str> = args
        .gain_elements
        .iter()
        .map(|(n, _)| n.as_str())
        .filter(|n| !["lna", "vga"].iter().any(|k| n.eq_ignore_ascii_case(k)))
        .collect();
    if !unknown.is_empty() {
        anyhow::bail!("--sdr gain.{}: the Fobos SDR has gain.LNA and gain.VGA", unknown.join(", gain."));
    }
    let base = gain.map(FobosGain::from_total).unwrap_or(FobosGain::from_stages(33.0, 20.0));
    Ok(FobosGain::from_stages(
        stage("LNA").unwrap_or(base.lna_db() as f64),
        stage("VGA").unwrap_or(base.vga_db() as f64),
    ))
}

/// The gain a LimeSDR starts at when none is given (it has no AGC): a
/// middling setting of its 0-73 dB, to be tuned per antenna with `--gain`.
#[cfg_attr(not(feature = "limesdr"), allow(dead_code))]
const LIMESDR_DEFAULT_GAIN_DB: u32 = 50;

/// The native LimeSDR's combined gain for `--gain`: whole dB within the
/// range LimeSuite takes, [`LIMESDR_DEFAULT_GAIN_DB`] when none is given.
#[cfg_attr(not(feature = "limesdr"), allow(dead_code))]
fn limesdr_gain(gain: Option<f64>, max_db: u32) -> u32 {
    match gain {
        Some(g) if g.is_finite() => (g.round().max(0.0) as u32).min(max_db),
        _ => LIMESDR_DEFAULT_GAIN_DB.min(max_db),
    }
}

/// The native LimeSDR backend (`driver=lime`, SoapyLMS7's name, or
/// `driver=limesdr`): an overall `gain` is spread over the LNA, TIA and PGA
/// by LimeSuite, `antenna` names the receive port, `bandwidth` the analog
/// low-pass filter, `ppm` corrects the radio's clock at the source, and
/// `offset` a frequency converter. `calibrate=0` skips the chip's
/// calibration at start.
#[cfg(feature = "limesdr")]
fn open_limesdr(
    args: &crate::sdr_args::SdrArgs,
    sample_rate: f64,
    center_hz: u64,
    gain: Option<f64>,
) -> anyhow::Result<(Box<dyn xng_sdr::IqSource>, &'static str)> {
    use xng_sdr::limesdr::{LimeConfig, LimeIqSource, GAIN_MAX_DB};
    if !args.gain_elements.is_empty() {
        anyhow::bail!(
            "--sdr gain.{}: the native LimeSDR backend takes one overall gain (0-{GAIN_MAX_DB} dB); add backend=soapy to set the stages through SoapyLMS7",
            args.gain_elements[0].0
        );
    }
    if !args.settings.is_empty() {
        tracing::warn!("--sdr set.* keys are SoapySDR keys and are ignored by the native limesdr backend");
    }
    if args.bias == Some(true) {
        tracing::warn!("--sdr bias=1: a LimeSDR has no bias tee; ignored");
    }
    if gain.is_none() {
        tracing::info!("LimeSDR: no gain set, using {LIMESDR_DEFAULT_GAIN_DB} dB (it has no AGC)");
    }
    let tuned = xng_sdr::converter_tuned_hz(center_hz, args.offset_hz)?;
    let cfg = LimeConfig {
        serial: args.serial.clone(),
        channel: args.channel.unwrap_or(0),
        sample_rate,
        center_freq_hz: tuned,
        gain_db: limesdr_gain(gain, GAIN_MAX_DB),
        lpf_hz: args.bandwidth_hz,
        antenna: args.antenna.clone(),
        ppm: args.ppm.unwrap_or(0.0),
        calibrate: args.calibrate.unwrap_or(true),
    };
    let src = LimeIqSource::open(&cfg)?;
    let set = src.setup();
    tracing::info!(
        "{} (native, LimeSuite {}): gain {} dB, port {}, filter {:.2} MHz{}{}",
        set.device,
        xng_sdr::limesdr::lib_version(),
        set.gain_db,
        set.antenna.as_deref().unwrap_or("unchanged"),
        set.lpf_hz / 1e6,
        if cfg.ppm != 0.0 { format!(", clock corrected {:+.3} ppm", cfg.ppm) } else { String::new() },
        match (cfg.calibrate, set.calibrated) {
            (true, false) => ", calibration FAILED (running uncalibrated)",
            (false, _) => ", not calibrated",
            _ => "",
        }
    );
    if args.offset_hz != 0 {
        log_offset(args.offset_hz, center_hz, tuned);
        return Ok((Box::new(xng_sdr::OffsetSource::new(src, args.offset_hz)), "limesdr"));
    }
    Ok((Box::new(src), "limesdr"))
}

/// The native HackRF's stage gains for `--sdr` and `--gain`: named
/// `gain.AMP`/`gain.LNA`/`gain.VGA` stages win; stages not named come from
/// the overall gain when there is one (as SoapySDR applies it, then the named
/// stages over it), else from the mode's defaults.
#[cfg(feature = "hackrf")]
fn hackrf_gain(
    args: &crate::sdr_args::SdrArgs,
    gain: Option<f64>,
    mode: Option<xng_types::Mode>,
) -> anyhow::Result<xng_sdr::hackrf::HackrfGain> {
    use xng_sdr::hackrf::HackrfGain;
    let stage = |name: &str| {
        args.gain_elements.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, db)| *db)
    };
    let unknown: Vec<&str> = args
        .gain_elements
        .iter()
        .map(|(n, _)| n.as_str())
        .filter(|n| !["amp", "lna", "vga"].iter().any(|k| n.eq_ignore_ascii_case(k)))
        .collect();
    if !unknown.is_empty() {
        anyhow::bail!("--sdr gain.{}: the HackRF has gain.AMP, gain.LNA and gain.VGA", unknown.join(", gain."));
    }
    Ok(if !args.gain_elements.is_empty() {
        let overall = gain.map(HackrfGain::from_total);
        let defaults = crate::sdr_defaults::hackrf_gains(mode, args.bias == Some(true));
        let def = |name: &str| match &overall {
            Some(g) => match name {
                "AMP" => if g.amp { xng_sdr::hackrf::AMP_DB as f64 } else { 0.0 },
                "LNA" => g.lna_db as f64,
                _ => g.vga_db as f64,
            },
            None => defaults.and_then(|d| d.iter().find(|(n, _)| *n == name).map(|(_, db)| *db)).unwrap_or(0.0),
        };
        HackrfGain::from_stages(
            stage("amp").unwrap_or_else(|| def("AMP")),
            stage("lna").unwrap_or_else(|| def("LNA")),
            stage("vga").unwrap_or_else(|| def("VGA")),
        )
    } else if let Some(g) = gain {
        HackrfGain::from_total(g)
    } else if let Some(d) = crate::sdr_defaults::hackrf_gains(mode, args.bias == Some(true)) {
        let g = HackrfGain::from_stages(d[0].1, d[1].1, d[2].1);
        tracing::info!("HackRF: no gain set, using {g} for {}", mode.map(|m| m.as_str()).unwrap_or("this mode"));
        g
    } else {
        HackrfGain::from_stages(0.0, 32.0, 20.0)
    })
}

/// The native RX-888 mkII backend (HF input). `gain.ATT` (dB of attenuation,
/// 0-31.5) and `gain.VGA` (dB, about -25 to +34) set the front end, or an
/// overall `gain`; `bias` powers the HF antenna port; `ppm` corrects the ADC
/// clock; `set.adc_rate=` raises or lowers the ADC rate from its 64 MS/s
/// floor; `set.dither=`, `set.randomize=` and `set.pga=` switch the ADC's
/// options; `set.firmware=PATH` names the firmware image to upload.
#[cfg(feature = "rx888")]
fn rx888_config(
    args: &crate::sdr_args::SdrArgs,
    sample_rate: f64,
    center_hz: u64,
    gain: Option<f64>,
) -> anyhow::Result<xng_sdr::rx888::Rx888Config> {
    use xng_sdr::rx888::{Rx888Config, Rx888Gain};
    let stage = |name: &str| {
        args.gain_elements.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, db)| *db)
    };
    if let Some((n, _)) =
        args.gain_elements.iter().find(|(n, _)| !["att", "vga"].iter().any(|k| n.eq_ignore_ascii_case(k)))
    {
        anyhow::bail!("--sdr gain.{n}: the RX-888 has gain.ATT (attenuation, 0-31.5 dB) and gain.VGA (-25 to +34 dB)");
    }
    let base = gain.map(Rx888Gain::from_total).unwrap_or(Rx888Gain::DEFAULT);
    let hw_gain = Rx888Gain::from_stages(
        stage("att").unwrap_or_else(|| base.att_db()),
        stage("vga").unwrap_or_else(|| base.vga_db()),
    );
    let mut cfg = Rx888Config {
        serial: args.serial.clone(),
        sample_rate,
        center_freq_hz: xng_sdr::converter_tuned_hz(center_hz, args.offset_hz)?,
        adc_rate_hz: None,
        gain: hw_gain,
        bias: args.bias.unwrap_or(false),
        dither: false,
        randomize: false,
        pga: false,
        ppm: args.ppm.unwrap_or(0.0),
        firmware: None,
    };
    for (k, v) in &args.settings {
        let flag = || match v.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(true),
            "false" | "0" | "no" | "off" => Ok(false),
            _ => Err(anyhow::anyhow!("--sdr set.{k}={v}: use true or false")),
        };
        match k.as_str() {
            "adc_rate" => match crate::freq::parse_hz(v) {
                Ok(hz) if hz > 0 => cfg.adc_rate_hz = Some(hz as f64),
                _ => anyhow::bail!("--sdr set.adc_rate={v}: not a rate (e.g. 128M)"),
            },
            "dither" => cfg.dither = flag()?,
            "randomize" | "rand" => cfg.randomize = flag()?,
            "pga" => cfg.pga = flag()?,
            "firmware" => cfg.firmware = Some(v.into()),
            _ => anyhow::bail!(
                "--sdr set.{k}: the RX-888 has set.adc_rate, set.dither, set.randomize, set.pga and set.firmware"
            ),
        }
    }
    Ok(cfg)
}

#[cfg(feature = "rx888")]
fn open_rx888(
    args: &crate::sdr_args::SdrArgs,
    sample_rate: f64,
    center_hz: u64,
    gain: Option<f64>,
) -> anyhow::Result<(Box<dyn xng_sdr::IqSource>, &'static str)> {
    let cfg = rx888_config(args, sample_rate, center_hz, gain)?;
    if args.antenna.is_some() || args.bandwidth_hz.is_some() {
        tracing::warn!("--sdr antenna/bandwidth keys are ignored by the native rx888 backend");
    }
    let src = xng_sdr::rx888::Rx888IqSource::open(&cfg)?;
    let plan = src.plan();
    tracing::info!(
        "rx888 (native): ADC at {:.3} MS/s, 1/{} of it kept around {:.3} MHz; {}{}{}",
        plan.adc_rate / 1e6,
        plan.decim,
        cfg.center_freq_hz as f64 / 1e6,
        cfg.gain,
        if cfg.ppm != 0.0 { format!(", clock corrected {:+.3} ppm", cfg.ppm) } else { String::new() },
        if cfg.bias { ", bias tee on" } else { "" }
    );
    if args.offset_hz != 0 {
        log_offset(args.offset_hz, center_hz, cfg.center_freq_hz);
        return Ok((Box::new(xng_sdr::OffsetSource::new(src, args.offset_hz)), "rx888"));
    }
    Ok((Box::new(src), "rx888"))
}

/// What a SoapySDRPlay3 on/off setting means: anything but `false` is on.
#[cfg(feature = "sdrplay")]
fn soapy_flag(v: &str) -> bool {
    !v.eq_ignore_ascii_case("false")
}

/// Whether the device string asks for an RSPduo mode only SoapySDRPlay3
/// has (`mode=DT`, `MA`, `MA8`, `SL`); the native backend is single tuner.
#[cfg(feature = "sdrplay")]
fn sdrplay_needs_soapy(args: &crate::sdr_args::SdrArgs) -> Option<&str> {
    args.soapy
        .split(',')
        .filter_map(|p| p.trim().split_once('='))
        .find(|(k, v)| *k == "mode" && !v.is_empty() && !v.eq_ignore_ascii_case("ST"))
        .map(|(_, v)| v)
}

/// The native SDRplay setup for a device string written for SoapySDRPlay3:
/// `gain.IFGR` / `gain.RFGR`, `antenna`, `bandwidth`, `bias`, `ppm`, and
/// the module's `set.rfnotch_ctrl`, `set.dabnotch_ctrl`, `set.biasT_ctrl`,
/// `set.hdr_ctrl`, `set.iqcorr_ctrl`, `set.agc_setpoint` and
/// `set.rfgain_sel` mean what they mean there.
#[cfg(feature = "sdrplay")]
fn sdrplay_config(
    args: &crate::sdr_args::SdrArgs,
    sample_rate: f64,
    tuned_hz: u64,
    gain: Option<f64>,
) -> anyhow::Result<xng_sdr::sdrplay::SdrplayConfig> {
    let mut cfg = xng_sdr::sdrplay::SdrplayConfig::new(sample_rate, tuned_hz);
    cfg.serial = args.serial.clone();
    cfg.antenna = args.antenna.clone();
    cfg.bandwidth_hz = args.bandwidth_hz;
    cfg.ppm = args.ppm.unwrap_or(0.0);
    let mut bias = args.bias;
    for (name, db) in &args.gain_elements {
        if db.fract() != 0.0 || *db < 0.0 {
            anyhow::bail!("--sdr gain.{name}={db}: a whole number, 0 or more");
        }
        match name.to_ascii_uppercase().as_str() {
            "IFGR" => cfg.if_gr_db = Some(*db as i32),
            "RFGR" => cfg.lna_state = Some(u8::try_from(*db as i64).map_err(|_| anyhow::anyhow!("--sdr gain.RFGR={db}: not an LNA state"))?),
            _ => anyhow::bail!(
                "--sdr gain.{name}: an RSP has gain.IFGR (IF gain reduction, 20-59 dB) and gain.RFGR (LNA state, 0 is the most gain)"
            ),
        }
    }
    for (key, value) in &args.settings {
        match key.as_str() {
            "rfnotch_ctrl" => cfg.rf_notch = soapy_flag(value),
            "dabnotch_ctrl" => cfg.dab_notch = soapy_flag(value),
            "hdr_ctrl" => cfg.hdr = soapy_flag(value),
            "iqcorr_ctrl" => cfg.iq_correction = soapy_flag(value),
            "biasT_ctrl" => {
                let b = soapy_flag(value);
                if bias.is_some_and(|x| x != b) {
                    anyhow::bail!("--sdr bias={} and set.biasT_ctrl={value} disagree: give one", u8::from(!b));
                }
                bias = Some(b);
            }
            "agc_setpoint" => {
                cfg.agc_setpoint_dbfs = Some(value.parse().map_err(|_| anyhow::anyhow!("--sdr set.agc_setpoint={value}: a whole number of dBFS (e.g. -30)"))?)
            }
            "rfgain_sel" => {
                cfg.lna_state = Some(value.parse().map_err(|_| anyhow::anyhow!("--sdr set.rfgain_sel={value}: an LNA state (0 is the most gain)"))?)
            }
            _ => tracing::warn!(
                "--sdr set.{key} is not a setting of the native sdrplay backend and is ignored (add backend=soapy to use SoapySDRPlay3)"
            ),
        }
    }
    cfg.bias = bias.unwrap_or(false);
    // An RSP has no overall gain: the IF AGC runs unless gain.IFGR is set.
    if let Some(g) = gain {
        if cfg.if_gr_db.is_none() {
            tracing::warn!(
                "SDRplay: an overall gain ({g} dB) does not map onto an RSP; using AGC. \
                 Set gain.IFGR (20-59 dB of IF gain reduction) and gain.RFGR (LNA state) instead"
            );
        }
    }
    Ok(cfg)
}

/// The native SDRplay backend. `None` when the device string asks for
/// something only SoapySDRPlay3 does (an RSPduo dual-tuner or master/slave
/// mode), which then opens through SoapySDR.
#[cfg(feature = "sdrplay")]
fn open_sdrplay(
    args: &crate::sdr_args::SdrArgs,
    sample_rate: f64,
    center_hz: u64,
    gain: Option<f64>,
) -> anyhow::Result<Option<(Box<dyn xng_sdr::IqSource>, &'static str)>> {
    use xng_sdr::sdrplay::{adc_bits, SdrplayIqSource};
    if let Some(mode) = sdrplay_needs_soapy(args) {
        tracing::info!("sdrplay mode={mode} is an RSPduo mode of SoapySDRPlay3: opening through SoapySDR");
        return Ok(None);
    }
    let tuned = xng_sdr::converter_tuned_hz(center_hz, args.offset_hz)?;
    let cfg = sdrplay_config(args, sample_rate, tuned, gain)?;
    let src = SdrplayIqSource::open(&cfg)?;
    let plan = src.rate_plan();
    tracing::info!(
        "sdrplay (native, API {:.2}): {} serial {}, ADC {:.3} MS/s ({} bit{}{}), {:.0} kHz IF filter, {}{}{}",
        src.api_version(),
        src.model().name(),
        src.serial(),
        plan.fs_hz / 1e6,
        adc_bits(plan.fs_hz),
        if plan.low_if { ", low IF" } else { "" },
        if plan.decimation > 1 { format!(", decimated by {}", plan.decimation) } else { String::new() },
        src.bandwidth_hz() / 1e3,
        match cfg.if_gr_db {
            Some(gr) => format!("IF gain reduction {gr} dB"),
            None => format!("IF AGC at {} dBFS", cfg.agc_setpoint_dbfs.unwrap_or(-30)),
        },
        cfg.lna_state.map(|s| format!(", LNA state {s}")).unwrap_or_default(),
        if cfg.bias { ", bias tee on" } else { "" }
    );
    if args.offset_hz != 0 {
        log_offset(args.offset_hz, center_hz, tuned);
        return Ok(Some((Box::new(xng_sdr::OffsetSource::new(src, args.offset_hz)), "sdrplay")));
    }
    Ok(Some((Box::new(src), "sdrplay")))
}

/// A SoapySDR-style boolean setting value.
#[cfg_attr(not(feature = "rtlsdr"), allow(dead_code))]
fn setting_bool(key: &str, v: &str) -> anyhow::Result<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => anyhow::bail!("--sdr set.{key}={v}: use true or false"),
    }
}

/// The native RTL-SDR backend's setup from a device string, so one written
/// for SoapyRTLSDR opens the same radio the same way: `serial=` and `rtl=N`
/// pick the dongle, `gain.TUNER` (or the overall gain) sets the tuner gain,
/// `ppm`, `bandwidth` and `bias` as elsewhere, and SoapyRTLSDR's settings
/// `set.direct_samp=0|1|2`, `set.offset_tune`, `set.digital_agc`,
/// `set.iq_swap` and `set.biastee` keep their meaning. Returns the config
/// and the keys it had to ignore.
#[cfg(feature = "rtlsdr")]
fn rtlsdr_config(
    args: &crate::sdr_args::SdrArgs,
    sample_rate: f64,
    tuned_hz: u64,
    gain: Option<f64>,
) -> anyhow::Result<(xng_sdr::rtlsdr::RtlsdrConfig, Vec<String>)> {
    use xng_sdr::rtlsdr::{DirectSampling, RtlsdrConfig};
    let mut ignored = Vec::new();
    let mut cfg = RtlsdrConfig {
        serial: args.serial.clone().filter(|s| !s.is_empty()),
        sample_rate,
        center_freq_hz: tuned_hz,
        gain_db: gain,
        bandwidth_hz: args.bandwidth_hz,
        ppm: args.ppm.unwrap_or(0.0),
        ..Default::default()
    };
    // SoapyRTLSDR's device index key.
    for part in args.soapy.split(',') {
        if let Some(v) = part.trim().strip_prefix("rtl=") {
            cfg.index = Some(v.parse().map_err(|_| anyhow::anyhow!("--sdr rtl={v}: not a device index"))?);
        }
    }
    for (name, db) in &args.gain_elements {
        if !name.eq_ignore_ascii_case("tuner") {
            anyhow::bail!("--sdr gain.{name}: the native RTL-SDR backend has gain.TUNER (add backend=soapy for a tuner's IF stages)");
        }
        cfg.gain_db = Some(*db);
    }
    let mut biastee = None;
    for (k, v) in &args.settings {
        match k.as_str() {
            "direct_samp" => {
                cfg.direct_sampling = match v.to_ascii_lowercase().as_str() {
                    "0" | "off" | "false" => DirectSampling::Off,
                    "1" | "i" => DirectSampling::I,
                    "2" | "q" => DirectSampling::Q,
                    _ => anyhow::bail!("--sdr set.direct_samp={v}: use 0 (off), 1 (I branch) or 2 (Q branch)"),
                }
            }
            "offset_tune" => cfg.offset_tuning = setting_bool(k, v)?,
            "digital_agc" => cfg.digital_agc = setting_bool(k, v)?,
            "iq_swap" => cfg.iq_swap = setting_bool(k, v)?,
            "biastee" => biastee = Some(setting_bool(k, v)?),
            _ => ignored.push(format!("set.{k}")),
        }
    }
    cfg.bias = match (args.bias, biastee) {
        (Some(b), Some(s)) if b != s => {
            anyhow::bail!("--sdr bias={} and set.biastee={s} disagree: give one", u8::from(b))
        }
        (b, s) => b.or(s),
    };
    if args.antenna.is_some() {
        ignored.push("antenna".into());
    }
    Ok((cfg, ignored))
}

/// The native RTL-SDR backend (see [`rtlsdr_config`] for the keys).
#[cfg(feature = "rtlsdr")]
fn open_rtlsdr(
    args: &crate::sdr_args::SdrArgs,
    sample_rate: f64,
    center_hz: u64,
    gain: Option<f64>,
) -> anyhow::Result<(Box<dyn xng_sdr::IqSource>, &'static str)> {
    let tuned = xng_sdr::converter_tuned_hz(center_hz, args.offset_hz)?;
    let (cfg, ignored) = rtlsdr_config(args, sample_rate, tuned, gain)?;
    if !ignored.is_empty() {
        tracing::warn!(
            "--sdr {} not used by the native rtlsdr backend (add backend=soapy to use SoapyRTLSDR)",
            ignored.join(", ")
        );
    }
    let src = xng_sdr::rtlsdr::RtlsdrIqSource::open(&cfg)?;
    tracing::info!("rtlsdr (native, librtlsdr): {}", src.summary());
    if let Some(note) = src.note() {
        tracing::warn!("{note}");
    }
    if args.offset_hz != 0 {
        log_offset(args.offset_hz, center_hz, tuned);
        return Ok((Box::new(xng_sdr::OffsetSource::new(src, args.offset_hz)), "rtlsdr"));
    }
    Ok((Box::new(src), "rtlsdr"))
}

/// Say where a frequency converter puts the radio, once at open.
fn log_offset(offset_hz: i64, wanted_hz: u64, tuned_hz: u64) {
    tracing::info!(
        "frequency converter: offset {:+.3} MHz, {:.3} MHz is tuned at {:.3} MHz on the radio",
        offset_hz as f64 / 1e6,
        wanted_hz as f64 / 1e6,
        tuned_hz as f64 / 1e6
    );
}

/// SoapySDR setup for `args`, with the per-radio defaults of
/// [`crate::sdr_defaults`] filled in where the user set nothing. Returns the
/// tuning and the overall gain to apply.
#[cfg(feature = "soapy")]
pub fn soapy_tuning(
    args: &crate::sdr_args::SdrArgs,
    sample_rate: f64,
    gain: Option<f64>,
    mode: Option<xng_types::Mode>,
) -> (xng_sdr::soapy::SoapyTuning, Option<f64>) {
    use crate::sdr_defaults::{family, hackrf_filter_hz, hackrf_gains, Family};
    let mut gain_elements = args.gain_elements.clone();
    let mut bandwidth_hz = args.bandwidth_hz;
    let mut gain = gain;
    match family(args.driver.as_deref()) {
        Family::HackRf => {
            if bandwidth_hz.is_none() {
                bandwidth_hz = Some(hackrf_filter_hz(sample_rate));
            }
            if gain.is_none() && gain_elements.is_empty() {
                if let Some(stages) = hackrf_gains(mode, args.bias == Some(true)) {
                    tracing::info!(
                        "HackRF: no gain set, using AMP {} dB, LNA {} dB, VGA {} dB for {}",
                        stages[0].1,
                        stages[1].1,
                        stages[2].1,
                        mode.map(|m| m.as_str()).unwrap_or("this mode")
                    );
                    gain_elements = stages.iter().map(|(n, db)| (n.to_string(), *db)).collect();
                }
            }
        }
        Family::SdrPlay => {
            // SoapySDRPlay3 has no overall gain: SoapySDR would split the
            // number across IFGR and RFGR, which are gain *reductions*.
            if let Some(g) = gain {
                if gain_elements.is_empty() {
                    tracing::warn!(
                        "SDRplay: an overall gain ({g} dB) does not map onto an RSP; using AGC. \
                         Set gain.IFGR (20-59 dB of IF gain reduction) and gain.RFGR (LNA state) instead"
                    );
                }
                gain = None;
            }
        }
        Family::Other => {}
    }
    let tuning = xng_sdr::soapy::SoapyTuning {
        antenna: args.antenna.clone(),
        ppm: args.ppm,
        offset_hz: args.offset_hz,
        gain_elements,
        settings: args.settings.clone(),
        bias: args.bias,
        bandwidth_hz,
    };
    (tuning, gain)
}

/// The gain an Airspy R2/Mini device string sets on its own
/// (`linearity=`, `sensitivity=`, or `lna=,mixer=,vga=`), as the log names it.
/// That gain wins over any dB gain. `None` when the string sets none, or when
/// the native Airspy backend won't open it (the keys are ignored there).
pub fn device_gain(sdr: &str) -> Option<String> {
    #[cfg(feature = "airspy")]
    {
        let args = crate::sdr_args::SdrArgs::parse(sdr);
        if args.errors.is_empty()
            && !args.force_soapy
            && args.driver.as_deref() == Some("airspy")
            && args.airspy_gain.is_set()
        {
            return Some(airspy_gain(&args.airspy_gain, None).to_string());
        }
    }
    // The native HackRF with all three stages named: an overall gain then
    // sets nothing.
    #[cfg(feature = "hackrf")]
    {
        let args = crate::sdr_args::SdrArgs::parse(sdr);
        let named = |k: &str| args.gain_elements.iter().any(|(n, _)| n.eq_ignore_ascii_case(k));
        if args.errors.is_empty()
            && !args.force_soapy
            && args.driver.as_deref() == Some("hackrf")
            && ["amp", "lna", "vga"].iter().all(|k| named(k))
        {
            return hackrf_gain(&args, None, None).ok().map(|g| g.to_string());
        }
    }
    // The native Fobos SDR with both stages named, likewise; and on its HF
    // inputs, whose gain is fixed, no gain setting does anything.
    #[cfg(feature = "fobos")]
    {
        let args = crate::sdr_args::SdrArgs::parse(sdr);
        let named = |k: &str| args.gain_elements.iter().any(|(n, _)| n.eq_ignore_ascii_case(k));
        if args.errors.is_empty() && !args.force_soapy && args.driver.as_deref() == Some("fobos") {
            match fobos_input(&args) {
                Ok(i) if i.is_direct() => return Some("the HF input's fixed gain".to_owned()),
                Ok(_) if ["lna", "vga"].iter().all(|k| named(k)) => {
                    return fobos_gain(&args, None).ok().map(|g| g.to_string());
                }
                _ => {}
            }
        }
    }
    // The native RTL-SDR with its tuner gain named: an overall gain then
    // sets nothing.
    #[cfg(feature = "rtlsdr")]
    {
        let args = crate::sdr_args::SdrArgs::parse(sdr);
        if args.errors.is_empty() && !args.force_soapy && args.driver.as_deref() == Some("rtlsdr") {
            if let Some((_, db)) = args.gain_elements.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case("tuner")) {
                return Some(format!("tuner {db} dB"));
            }
        }
    }
    let _ = sdr;
    None
}

/// The Airspy gain: the device string's keys when given (they win over a
/// gain in dB), else what the gain in dB has always meant.
#[cfg(feature = "airspy")]
fn airspy_gain(arg: &crate::sdr_args::AirspyGainArg, gain_db: Option<f64>) -> xng_sdr::airspy::AirspyGain {
    use xng_sdr::airspy::AirspyGain;
    let g = match (arg.linearity, arg.sensitivity, arg.lna, arg.mixer, arg.vga) {
        (Some(i), ..) => AirspyGain::Linearity(i),
        (_, Some(i), ..) => AirspyGain::Sensitivity(i),
        (_, _, Some(lna), Some(mixer), Some(vga)) => AirspyGain::Manual { lna, mixer, vga },
        _ => return AirspyGain::from_db(gain_db),
    };
    if let Some(db) = gain_db {
        tracing::warn!("airspy: using {g} from the device string; the gain of {db} dB is ignored");
    }
    g
}

#[cfg(feature = "soapy")]
fn open_soapy(
    args: &crate::sdr_args::SdrArgs,
    sample_rate: f64,
    center_hz: u64,
    gain: Option<f64>,
    mode: Option<xng_types::Mode>,
) -> anyhow::Result<(Box<dyn xng_sdr::IqSource>, &'static str)> {
    let (tuning, gain) = soapy_tuning(args, sample_rate, gain, mode);
    if args.offset_hz != 0 {
        log_offset(args.offset_hz, center_hz, (center_hz as i64 + args.offset_hz).max(0) as u64);
    }
    rtlsdr_blog_check(args, center_hz)?;
    let src = xng_sdr::soapy::SoapyIqSource::open_with(&args.soapy, sample_rate, center_hz, gain, &tuning)?;
    Ok((Box::new(src), "soapysdr"))
}

/// Before SoapyRTLSDR opens an RTL-SDR Blog V4 or V4L: say which dongle it
/// is, how it receives HF, and refuse a V4 on a librtlsdr that cannot tune
/// it (see `xng_sdr::rtlsdr_model`). Any other dongle is left alone: the
/// library is only asked to list what is attached.
#[cfg(feature = "soapy")]
fn rtlsdr_blog_check(args: &crate::sdr_args::SdrArgs, center_hz: u64) -> anyhow::Result<()> {
    use xng_sdr::rtlsdr_model::{self as model, BlogModel};
    use xng_sdr::rtlsdr_probe as probe;

    if args.driver.as_deref() != Some("rtlsdr") {
        return Ok(());
    }
    // On Windows this puts SoapySDR's own folder, where rtlsdr.dll lives,
    // on the search path the probe uses. A failure is the open's to report.
    let _ = xng_sdr::soapy_runtime::ensure();
    let Some(dongles) = probe::dongles() else {
        return Ok(());
    };
    // Usually one dongle. Two when the device string has rtl=N (or only a
    // label), which SoapyRTLSDR 0.3.0 goes by and later versions ignore.
    let chosen = probe::soapy_choices(&dongles, probe::Selector::parse(&args.soapy));
    let certain = chosen.len() == 1;
    let direct = args.settings.iter().any(|(k, v)| k == "direct_samp" && !matches!(v.as_str(), "0" | "false"));
    let tuned = (center_hz as i64 + args.offset_hz).max(0) as u64;
    let mut soapy_loaded = false;
    for dongle in chosen {
        let Some(kind) = dongle.model() else { continue };
        let which = if certain { String::new() } else { format!(" (if dongle {} is the one opened)", dongle.index) };
        tracing::info!("rtlsdr: {}{which}", kind.name());
        if let Some(note) = model::hf_note(kind, tuned, direct) {
            tracing::warn!("{note}{which}");
        }
        if kind != BlogModel::V4 {
            continue;
        }
        // Listing devices makes SoapySDR load SoapyRTLSDR, and with it the
        // librtlsdr it will open the dongle with: that copy is the one to ask.
        if !std::mem::replace(&mut soapy_loaded, true) {
            let _ = xng_sdr::soapy::enumerate("driver=rtlsdr");
        }
        match probe::v4_verdict(dongle.index) {
            Some(v) if !v.supported => {
                let why = model::v4_unsupported(v.tuner_xtal_hz, Some(&v.library));
                // Refuse only the dongle that is certainly the one opened.
                if certain && model::v4_check_enabled() {
                    anyhow::bail!("--sdr driver=rtlsdr: {why}");
                }
                tracing::warn!("rtlsdr: {why}{which}");
            }
            Some(v) => tracing::debug!("rtlsdr: {} drives the V4 (tuner clock {} Hz)", v.library, v.tuner_xtal_hz),
            None => tracing::debug!("rtlsdr: could not check librtlsdr's V4 support"),
        }
    }
    Ok(())
}

#[cfg(not(feature = "soapy"))]
fn open_soapy(
    _args: &crate::sdr_args::SdrArgs,
    _sample_rate: f64,
    _center_hz: u64,
    _gain: Option<f64>,
    _mode: Option<xng_types::Mode>,
) -> anyhow::Result<(Box<dyn xng_sdr::IqSource>, &'static str)> {
    anyhow::bail!("built without SDR support; use --file or rebuild with --features soapy")
}

/// Probe what sample rates the device `--sdr` selects can do. Native backends
/// report an exact discrete set; SoapySDR devices (RTL-SDR, HackRF, SDRplay…)
/// report advertised ranges; otherwise [`RateCaps::Unknown`] so callers fall
/// back to the mode's plan rate.
pub fn probe_rate_caps(sdr: &str) -> crate::commands::scan::RateCaps {
    use crate::commands::scan::RateCaps;
    let args = crate::sdr_args::SdrArgs::parse(sdr);
    // A device string with errors never opens the radio: leave it to the open,
    // which reports them, rather than probe hardware for it here.
    if !args.errors.is_empty() {
        return RateCaps::Unknown;
    }
    let serial = || args.serial.as_deref().and_then(|s| crate::sdr_args::parse_airspy_serial(s).ok());
    let _ = &serial; // used only by the cfg'd arms below
    if !args.force_soapy {
        match args.driver.as_deref() {
            #[cfg(feature = "airspy")]
            Some("airspy") => {
                if let Ok(r) = xng_sdr::airspy::device_rates(serial()) {
                    return RateCaps::Discrete(r);
                }
            }
            #[cfg(feature = "airspyhf")]
            Some("airspyhf") => {
                if let Ok(r) = xng_sdr::airspyhf::device_rates(serial()) {
                    return RateCaps::Discrete(r);
                }
            }
            // The Fobos SDR's rates are fixed tables, one for the RF input
            // and one for the HF inputs: no need to open the radio for them.
            #[cfg(feature = "fobos")]
            Some("fobos") => {
                let input = fobos_input(&args).unwrap_or_default();
                return RateCaps::Discrete(xng_sdr::fobos::rates_for(input).to_vec());
            }
            // Any rate: the ADC runs at a power-of-two multiple of it. Up to
            // 32 MS/s the ADC stays at its 64 MS/s floor; a wider capture is
            // there for the asking (`-r`), not picked automatically.
            #[cfg(feature = "rx888")]
            Some("rx888") => {
                return RateCaps::Ranges(vec![(8_000.0, xng_sdr::rx888::ADC_DEFAULT_MIN_HZ / 2.0, 0.0)]);
            }
            // Every rate the ADC and the API's decimation reach, with no
            // need to ask the radio. (An RSPduo mode of SoapySDRPlay3 is
            // asked through SoapySDR below.)
            #[cfg(feature = "sdrplay")]
            Some("sdrplay") if sdrplay_needs_soapy(&args).is_none() && xng_sdr::sdrplay::available() => {
                return RateCaps::Ranges(vec![(xng_sdr::sdrplay::RATE_MIN_HZ, xng_sdr::sdrplay::FS_MAX_HZ, 0.0)]);
            }
            // The RTL2832U's ranges are the chip's: no need to open it.
            #[cfg(feature = "rtlsdr")]
            Some("rtlsdr") => return RateCaps::Ranges(xng_sdr::rtlsdr::RATE_RANGES.to_vec()),
            #[cfg(feature = "limesdr")]
            Some("lime" | "limesdr") => {
                if let Ok((min, max)) = xng_sdr::limesdr::device_rate_range(args.serial.as_deref()) {
                    return RateCaps::Ranges(vec![(min, max, 0.0)]);
                }
            }
            _ => {
                if let Some(caps) = crate::sdr_open_native::rate_caps(&args) {
                    return caps;
                }
            }
        }
    }
    #[cfg(feature = "soapy")]
    {
        let ranges = xng_sdr::soapy::sample_rate_ranges(&args.soapy);
        if !ranges.is_empty() {
            return RateCaps::Ranges(ranges);
        }
    }
    RateCaps::Unknown
}

/// A rate every Airspy Mini runs at but none lists. Its firmware keeps 10 MS/s
/// (and 4.096) in a second table that it searches when asked for a rate, and
/// leaves out of the list it reports.
pub const AIRSPY_MINI_UNLISTED_RATE: u32 = 10_000_000;

/// Whether `sdr` is an Airspy Mini, going by the rates it reported (`caps`):
/// 6 and 3 MS/s, where an R2 lists 10 and 2.5. The rates look the same
/// through the native backend and SoapyAirspy.
fn is_airspy_mini(sdr: &str, caps: &crate::commands::scan::RateCaps) -> bool {
    use crate::commands::scan::RateCaps;
    let mut rates: Vec<f64> = match caps {
        RateCaps::Discrete(r) => r.iter().map(|&x| f64::from(x)).collect(),
        RateCaps::Ranges(r) if r.iter().all(|&(lo, hi, _)| lo == hi) => r.iter().map(|&(lo, ..)| lo).collect(),
        _ => return false,
    };
    rates.sort_by(f64::total_cmp);
    rates == [3e6, 6e6]
        && crate::sdr_args::SdrArgs::parse(sdr).driver.is_some_and(|d| d.eq_ignore_ascii_case("airspy"))
}

/// `caps` plus the 10 MS/s an Airspy Mini has but doesn't list; `None` for any
/// other radio. For a rate the user asks for: automatic rates come from the
/// list alone, so a Mini keeps choosing 3 or 6 MS/s by itself.
pub fn with_unlisted_rates(
    sdr: &str,
    caps: &crate::commands::scan::RateCaps,
) -> Option<crate::commands::scan::RateCaps> {
    is_airspy_mini(sdr, caps)
        .then(|| crate::commands::scan::RateCaps::Discrete(vec![3_000_000, 6_000_000, AIRSPY_MINI_UNLISTED_RATE]))
}

#[cfg(test)]
mod unlisted_rate_tests {
    use super::with_unlisted_rates;
    use crate::commands::scan::RateCaps;

    #[test]
    fn only_an_airspy_mini_gains_10_msps() {
        let has_10 = |sdr: &str, caps: RateCaps| match with_unlisted_rates(sdr, &caps) {
            Some(RateCaps::Discrete(r)) => r.contains(&10_000_000),
            _ => false,
        };
        let mini = || RateCaps::Discrete(vec![6_000_000, 3_000_000]);
        assert!(has_10("driver=airspy", mini()));
        assert!(has_10("driver=airspy,serial=0123456789ABCDEF", mini()));
        // SoapyAirspy reports each rate as a range of one.
        assert!(has_10("driver=airspy", RateCaps::Ranges(vec![(6e6, 6e6, 0.0), (3e6, 3e6, 0.0)])));

        assert!(!has_10("driver=airspy", RateCaps::Discrete(vec![10_000_000, 2_500_000])));
        assert!(!has_10("driver=airspy", RateCaps::Unknown));
        assert!(!has_10("driver=airspy", RateCaps::Ranges(vec![(3e6, 6e6, 0.0)])));
        assert!(!has_10("driver=airspyhf", mini()));
    }
}

#[cfg(all(test, feature = "soapy"))]
mod tests {
    use super::{hackrf_bias, soapy_tuning};
    use crate::sdr_args::SdrArgs;
    use xng_types::Mode;

    #[test]
    fn a_soapyhackrf_bias_setting_powers_the_antenna_on_the_native_path() {
        for (sdr, want) in [
            ("driver=hackrf", Some(false)),
            ("driver=hackrf,bias=1", Some(true)),
            ("driver=hackrf,set.bias_tx=true", Some(true)),
            ("driver=hackrf,set.bias_tx=false", Some(false)),
            ("driver=hackrf,bias=1,set.bias_tx=true", Some(true)),
            ("driver=hackrf,bias=0,set.bias_tx=true", None),
            ("driver=hackrf,set.bias_tx=maybe", None),
        ] {
            assert_eq!(hackrf_bias(&SdrArgs::parse(sdr)).ok(), want, "{sdr}");
        }
    }

    #[test]
    fn hackrf_without_gain_gets_mode_defaults_and_a_filter() {
        let a = SdrArgs::parse("driver=hackrf");
        let (t, g) = soapy_tuning(&a, 10e6, None, Some(Mode::Iridium));
        assert_eq!(g, None);
        assert_eq!(t.bandwidth_hz, Some(7e6));
        assert_eq!(t.gain_elements[0], ("AMP".to_string(), 14.0));
        // Anything the user set wins.
        let a = SdrArgs::parse("driver=hackrf,gain.LNA=24,bandwidth=9M,bias=1");
        let (t, _) = soapy_tuning(&a, 10e6, None, Some(Mode::Iridium));
        assert_eq!(t.gain_elements, [("LNA".to_string(), 24.0)]);
        assert_eq!(t.bandwidth_hz, Some(9e6));
        assert_eq!(t.bias, Some(true));
        let (t, g) = soapy_tuning(&SdrArgs::parse("driver=hackrf"), 10e6, Some(40.0), Some(Mode::Iridium));
        assert!(t.gain_elements.is_empty());
        assert_eq!(g, Some(40.0));
    }

    #[test]
    fn sdrplay_overall_gain_falls_back_to_agc() {
        let (t, g) = soapy_tuning(&SdrArgs::parse("driver=sdrplay"), 6e6, Some(40.0), Some(Mode::Vdl2));
        assert_eq!(g, None);
        assert!(t.gain_elements.is_empty());
        assert_eq!(t.bandwidth_hz, None);
        let (t, _) = soapy_tuning(&SdrArgs::parse("driver=sdrplay,gain.IFGR=40,gain.RFGR=3"), 6e6, None, None);
        assert_eq!(t.gain_elements.len(), 2);
    }

    #[test]
    fn other_radios_are_left_alone() {
        let (t, g) = soapy_tuning(&SdrArgs::parse("driver=rtlsdr,bias=1"), 2.4e6, Some(40.0), Some(Mode::AcarsPoa));
        assert_eq!(g, Some(40.0));
        assert_eq!(t.bandwidth_hz, None);
        assert!(t.gain_elements.is_empty());
        assert_eq!(t.bias, Some(true));
    }
}

#[cfg(all(test, feature = "airspy"))]
mod airspy_tests {
    use super::airspy_gain;
    use crate::sdr_args::SdrArgs;
    use xng_sdr::airspy::AirspyGain;

    fn g(sdr: &str, db: Option<f64>) -> AirspyGain {
        airspy_gain(&SdrArgs::parse(sdr).airspy_gain, db)
    }

    #[test]
    fn device_gain_names_what_the_string_sets() {
        use super::device_gain;
        assert_eq!(device_gain("driver=airspy,sensitivity=18").as_deref(), Some("sensitivity 18"));
        assert_eq!(device_gain("driver=airspy,lna=9,mixer=6,vga=7").as_deref(), Some("LNA 9, mixer 6, VGA 7"));
        assert_eq!(device_gain("driver=airspy"), None);
        assert_eq!(device_gain("driver=airspy,backend=soapy,sensitivity=18"), None);
        assert_eq!(device_gain("driver=airspy,sensitivity=22"), None);
        assert_eq!(device_gain("driver=rtlsdr,sensitivity=18"), None);
    }

    /// A device string with errors is never probed (the probe can open the
    /// radio); the open that follows reports the errors.
    #[test]
    fn bad_device_string_is_not_probed() {
        assert!(matches!(
            super::probe_rate_caps("driver=airspy,sensitivity=22"),
            crate::commands::scan::RateCaps::Unknown
        ));
    }

    #[test]
    fn device_string_gain_wins_over_db() {
        assert_eq!(g("driver=airspy", None), AirspyGain::Agc);
        assert_eq!(g("driver=airspy", Some(38.6)), AirspyGain::Linearity(18));
        assert_eq!(g("driver=airspy,sensitivity=18", Some(38.6)), AirspyGain::Sensitivity(18));
        assert_eq!(g("driver=airspy,linearity=12", None), AirspyGain::Linearity(12));
        assert_eq!(
            g("driver=airspy,lna=14,mixer=12,vga=10", None),
            AirspyGain::Manual { lna: 14, mixer: 12, vga: 10 }
        );
    }
}

#[cfg(all(test, feature = "fobos"))]
mod fobos_tests {
    use super::{fobos_clock, fobos_gain, fobos_input, open_fobos, probe_rate_caps};
    use crate::sdr_args::SdrArgs;

    fn g(sdr: &str, gain: Option<f64>) -> String {
        fobos_gain(&SdrArgs::parse(sdr), gain).unwrap().to_string()
    }

    #[test]
    fn named_stages_win_and_the_overall_gain_fills_in_the_rest() {
        assert_eq!(g("driver=fobos", None), "LNA 33 dB, VGA 20 dB");
        assert_eq!(g("driver=fobos", Some(40.0)), "LNA 33 dB, VGA 6 dB");
        assert_eq!(g("driver=fobos", Some(10.0)), "LNA 0 dB, VGA 10 dB");
        assert_eq!(g("driver=fobos,gain.VGA=30", Some(40.0)), "LNA 33 dB, VGA 30 dB");
        assert_eq!(g("driver=fobos,gain.lna=17", None), "LNA 17 dB, VGA 20 dB");
        assert_eq!(g("driver=fobos,gain.LNA=0,gain.VGA=62", Some(5.0)), "LNA 0 dB, VGA 62 dB");
        assert!(fobos_gain(&SdrArgs::parse("driver=fobos,gain.AMP=14"), None).is_err());
    }

    #[test]
    fn both_named_stages_are_a_device_gain() {
        use super::device_gain;
        assert_eq!(device_gain("driver=fobos,gain.LNA=33,gain.VGA=20").as_deref(), Some("LNA 33 dB, VGA 20 dB"));
        assert!(device_gain("driver=fobos,gain.VGA=20").is_none());
        assert!(device_gain("driver=fobos,backend=soapy,gain.LNA=33,gain.VGA=20").is_none());
    }

    #[test]
    fn antenna_picks_the_input_and_the_input_picks_the_rates() {
        use xng_sdr::fobos::FobosInput::{Hf1, Hf2, Rf};
        let input = |sdr: &str| fobos_input(&SdrArgs::parse(sdr)).ok();
        assert_eq!(input("driver=fobos"), Some(Rf));
        assert_eq!(input("driver=fobos,antenna=RF"), Some(Rf));
        assert_eq!(input("driver=fobos,antenna=HF1"), Some(Hf1));
        assert_eq!(input("driver=fobos,antenna=hf2"), Some(Hf2));
        assert_eq!(input("driver=fobos,antenna=HF3"), None);
        match probe_rate_caps("driver=fobos,antenna=HF1") {
            crate::commands::scan::RateCaps::Discrete(r) => {
                assert_eq!((r.iter().min(), r.iter().max()), (Some(&250_000), Some(&2_500_000)))
            }
            _ => panic!("the HF inputs list their rates"),
        }
        // HFDL auto-tune on an HF input: the smallest rate that holds the
        // plan's 768 kS/s.
        let caps = probe_rate_caps("driver=fobos,antenna=HF1");
        assert_eq!(crate::commands::scan::choose_rate(&caps, xng_types::Mode::Hfdl, 768_000.0), 1_000_000.0);
        let err = |sdr: &str, rate: f64, hz: u64| open_fobos(&SdrArgs::parse(sdr), rate, hz, None).err().unwrap().to_string();
        assert!(err("driver=fobos,antenna=HF1", 8e6, 8_927_000).contains("on an HF input"));
        assert!(err("driver=fobos,antenna=HF1", 1e6, 131_550_000).contains("up to 25 MHz"));
        assert!(err("driver=fobos,antenna=HF9", 1e6, 8_927_000).contains("RF, HF1 and HF2"));
        // Named gains are no device gain there: the HF inputs ignore them.
        assert_eq!(super::device_gain("driver=fobos,antenna=HF1").as_deref(), Some("the HF input's fixed gain"));
        assert_eq!(
            super::fobos_gain(&crate::sdr_args::SdrArgs::parse("driver=fobos,gain.VGA=0,gain.VGA=30"), None)
                .unwrap()
                .vga_db(),
            30
        );
    }

    #[test]
    fn the_clock_setting_is_the_only_one_and_typos_are_refused() {
        let clock = |sdr: &str| fobos_clock(&SdrArgs::parse(sdr)).ok();
        assert_eq!(clock("driver=fobos"), Some(false));
        assert_eq!(clock("driver=fobos,set.clock=external"), Some(true));
        assert_eq!(clock("driver=fobos,set.clock=internal"), Some(false));
        assert_eq!(clock("driver=fobos,set.clock=gps"), None);
        assert_eq!(clock("driver=fobos,set.direct_samp=1"), None);
        assert_eq!(clock("driver=fobos,set.rfnotch_ctrl=true"), None);
    }

    #[test]
    fn rates_come_from_the_table_and_bad_requests_fail_before_the_radio_opens() {
        match probe_rate_caps("driver=fobos") {
            crate::commands::scan::RateCaps::Discrete(r) => {
                assert_eq!((r.iter().min(), r.iter().max()), (Some(&8_000_000), Some(&80_000_000)))
            }
            _ => panic!("the native backend lists its rates"),
        }
        let err = |sdr: &str, rate: f64, hz: u64| open_fobos(&SdrArgs::parse(sdr), rate, hz, None).err().unwrap().to_string();
        assert!(err("driver=fobos,bias=1", 8e6, 131_550_000).contains("no bias tee"));
        assert!(err("driver=fobos", 2.4e6, 131_550_000).contains("its rates there are 8, 10"));
        assert!(err("driver=fobos", 8e6, 8_927_000).contains("antenna=HF1"));
        // An upconverter brings HF inside the tuner's range: the open gets
        // as far as looking for the radio (skipped when one is attached, or
        // without libfobos).
        if xng_sdr::fobos::require().is_ok() && xng_sdr::fobos::enumerate().unwrap().is_empty() {
            let e = err("driver=fobos,offset=120M", 8e6, 8_927_000);
            assert!(e.contains("no Fobos SDR could be opened"), "{e}");
        }
    }
}

#[cfg(all(test, feature = "hackrf"))]
mod hackrf_tests {
    use super::{device_gain, hackrf_gain};
    use crate::sdr_args::SdrArgs;
    use xng_types::Mode;

    fn g(sdr: &str, gain: Option<f64>) -> String {
        hackrf_gain(&SdrArgs::parse(sdr), gain, Some(Mode::AcarsPoa)).unwrap().to_string()
    }

    #[test]
    fn an_overall_gain_fills_the_stages_the_device_string_leaves_out() {
        // As SoapySDR does: the overall gain spread first, the named stage over it.
        assert_eq!(g("driver=hackrf", Some(40.0)), "AMP 14 dB, LNA 24 dB, VGA 2 dB");
        assert_eq!(g("driver=hackrf,gain.VGA=10", Some(40.0)), "AMP 14 dB, LNA 24 dB, VGA 10 dB");
        // So each step of a gain sweep still moves the unnamed stages.
        assert_eq!(g("driver=hackrf,gain.VGA=10", Some(20.0)), "AMP 14 dB, LNA 0 dB, VGA 10 dB");
        // With no overall gain, unnamed stages keep the mode's defaults.
        assert_eq!(g("driver=hackrf,gain.VGA=10", None), "AMP 0 dB, LNA 32 dB, VGA 10 dB");
        assert!(hackrf_gain(&SdrArgs::parse("driver=hackrf,gain.IFGR=20"), None, None).is_err());
    }

    #[test]
    fn all_three_named_stages_are_a_device_gain() {
        assert!(device_gain("driver=hackrf,gain.AMP=0,gain.LNA=24,gain.VGA=20").is_some());
        assert!(device_gain("driver=hackrf,gain.LNA=24,gain.VGA=20").is_none());
        assert!(device_gain("driver=hackrf,backend=soapy,gain.AMP=0,gain.LNA=24,gain.VGA=20").is_none());
    }
}

#[cfg(all(test, feature = "rx888"))]
mod rx888_tests {
    use super::rx888_config;
    use crate::sdr_args::SdrArgs;

    fn cfg(sdr: &str, gain: Option<f64>) -> anyhow::Result<xng_sdr::rx888::Rx888Config> {
        rx888_config(&SdrArgs::parse(sdr), 768_000.0, 10_060_000, gain)
    }

    #[test]
    fn the_device_string_sets_the_front_end_and_the_adc() {
        let c = cfg("driver=rx888", None).unwrap();
        assert_eq!(c.gain.to_string(), "ATT 0.0 dB, VGA +1.0 dB");
        assert!(!c.bias && !c.dither && !c.randomize && c.adc_rate_hz.is_none() && c.firmware.is_none());
        let c = cfg(
            "driver=rx888,serial=0009,gain.ATT=10,gain.VGA=20,bias=1,ppm=-0.4,set.adc_rate=128M,set.dither=true,set.rand=1,set.firmware=/tmp/SDDC_FX3.img",
            None,
        )
        .unwrap();
        assert_eq!(c.gain.att_steps, 20);
        assert!((c.gain.vga_db() - 20.0).abs() < 0.4);
        assert_eq!((c.serial.as_deref(), c.bias, c.ppm, c.adc_rate_hz), (Some("0009"), true, -0.4, Some(128e6)));
        assert!(c.dither && c.randomize);
        assert_eq!(c.firmware.as_deref(), Some(std::path::Path::new("/tmp/SDDC_FX3.img")));
    }

    #[test]
    fn an_overall_gain_fills_the_stage_the_device_string_leaves_out() {
        let c = cfg("driver=rx888", Some(-30.0)).unwrap();
        assert!((c.gain.vga_db() - c.gain.att_db() + 30.0).abs() < 0.3, "{}", c.gain);
        let c = cfg("driver=rx888,gain.ATT=6", Some(20.0)).unwrap();
        assert_eq!(c.gain.att_steps, 12);
        assert!((c.gain.vga_db() - 20.0).abs() < 0.4);
    }

    #[test]
    fn keys_the_radio_does_not_have_are_refused() {
        assert!(cfg("driver=rx888,gain.LNA=20", None).unwrap_err().to_string().contains("gain.ATT"));
        assert!(cfg("driver=rx888,set.bias_tx=true", None).unwrap_err().to_string().contains("set.adc_rate"));
        assert!(cfg("driver=rx888,set.dither=maybe", None).is_err());
        assert!(cfg("driver=rx888,set.adc_rate=fast", None).is_err());
    }

    #[test]
    fn an_upconverter_offset_moves_the_tuning() {
        let c = cfg("driver=rx888,offset=1M", None).unwrap();
        assert_eq!(c.center_freq_hz, 11_060_000);
    }

    #[test]
    fn any_rate_up_to_half_the_adc_floor_is_offered_without_asking_the_radio() {
        match super::probe_rate_caps("driver=rx888") {
            crate::commands::scan::RateCaps::Ranges(r) => assert_eq!(r, [(8_000.0, 32e6, 0.0)]),
            other => panic!("{other:?}"),
        }
    }
}

#[cfg(test)]
mod limesdr_tests {
    use super::{limesdr_gain, LIMESDR_DEFAULT_GAIN_DB};

    #[test]
    fn the_overall_gain_is_whole_db_within_the_range() {
        assert_eq!(limesdr_gain(Some(38.6), 73), 39);
        assert_eq!(limesdr_gain(Some(200.0), 73), 73);
        assert_eq!(limesdr_gain(Some(-3.0), 73), 0);
        assert_eq!(limesdr_gain(None, 73), LIMESDR_DEFAULT_GAIN_DB);
        assert_eq!(limesdr_gain(Some(f64::NAN), 73), LIMESDR_DEFAULT_GAIN_DB);
    }
}

#[cfg(all(test, feature = "sdrplay"))]
mod sdrplay_tests {
    use super::{sdrplay_config, sdrplay_needs_soapy};
    use crate::sdr_args::SdrArgs;

    fn cfg(sdr: &str, gain: Option<f64>) -> anyhow::Result<xng_sdr::sdrplay::SdrplayConfig> {
        sdrplay_config(&SdrArgs::parse(sdr), 6e6, 136_000_000, gain)
    }

    #[test]
    fn a_soapysdrplay3_device_string_means_the_same_natively() {
        let c = cfg(
            "driver=sdrplay,serial=2305039634,antenna=Antenna B,ppm=0.5,bandwidth=5M,gain.IFGR=40,gain.RFGR=2,\
             set.rfnotch_ctrl=true,set.dabnotch_ctrl=false,set.biasT_ctrl=true,set.agc_setpoint=-25,set.iqcorr_ctrl=false",
            None,
        )
        .unwrap();
        assert_eq!(c.serial.as_deref(), Some("2305039634"));
        assert_eq!(c.antenna.as_deref(), Some("Antenna B"));
        assert_eq!((c.ppm, c.bandwidth_hz), (0.5, Some(5e6)));
        assert_eq!((c.if_gr_db, c.lna_state), (Some(40), Some(2)));
        assert_eq!((c.rf_notch, c.dab_notch, c.bias, c.iq_correction), (true, false, true, false));
        assert_eq!(c.agc_setpoint_dbfs, Some(-25));
        assert_eq!((c.sample_rate, c.center_freq_hz), (6e6, 136_000_000));
    }

    #[test]
    fn with_nothing_set_the_agc_runs() {
        let c = cfg("driver=sdrplay", None).unwrap();
        assert_eq!((c.if_gr_db, c.lna_state, c.bias, c.iq_correction), (None, None, false, true));
        // An overall gain has no meaning on an RSP: AGC, as on SoapySDR.
        assert_eq!(cfg("driver=sdrplay", Some(40.0)).unwrap().if_gr_db, None);
        assert_eq!(cfg("driver=sdrplay,bias=1", None).unwrap().bias, true);
        assert_eq!(cfg("driver=sdrplay,set.rfgain_sel=4", None).unwrap().lna_state, Some(4));
    }

    #[test]
    fn mistakes_are_named() {
        for bad in [
            "driver=sdrplay,gain.LNA=3",
            "driver=sdrplay,gain.IFGR=40.5",
            "driver=sdrplay,gain.RFGR=-1",
            "driver=sdrplay,gain.RFGR=300",
            "driver=sdrplay,set.agc_setpoint=loud",
            "driver=sdrplay,bias=0,set.biasT_ctrl=true",
        ] {
            assert!(cfg(bad, None).is_err(), "{bad}");
        }
        // A setting the native backend doesn't have is ignored with a warning.
        assert!(cfg("driver=sdrplay,set.extref_ctrl=true", None).is_ok());
    }

    #[test]
    fn rspduo_modes_of_soapysdrplay3_stay_on_soapysdr() {
        let needs = |sdr: &str| sdrplay_needs_soapy(&SdrArgs::parse(sdr)).map(str::to_owned);
        assert_eq!(needs("driver=sdrplay"), None);
        assert_eq!(needs("driver=sdrplay,mode=ST"), None);
        assert_eq!(needs("driver=sdrplay,mode=DT").as_deref(), Some("DT"));
        assert_eq!(needs("driver=sdrplay,serial=1,mode=MA8").as_deref(), Some("MA8"));
    }

    #[test]
    fn rates_need_no_radio_to_be_known() {
        // Without the API installed the probe leaves it to the open to say so.
        let caps = super::probe_rate_caps("driver=sdrplay");
        if xng_sdr::sdrplay::available() {
            assert!(matches!(caps, crate::commands::scan::RateCaps::Ranges(r) if r == [(62_500.0, 10_660_000.0, 0.0)]));
        }
    }
}

#[cfg(all(test, feature = "rtlsdr"))]
mod rtlsdr_tests {
    use super::rtlsdr_config;
    use crate::sdr_args::SdrArgs;
    use xng_sdr::rtlsdr::DirectSampling;

    fn cfg(sdr: &str, gain: Option<f64>) -> anyhow::Result<(xng_sdr::rtlsdr::RtlsdrConfig, Vec<String>)> {
        rtlsdr_config(&SdrArgs::parse(sdr), 2_400_000.0, 131_550_000, gain)
    }

    #[test]
    fn a_soapyrtlsdr_device_string_means_the_same_natively() {
        let (c, ignored) = cfg("driver=rtlsdr,serial=978uat,ppm=-0.4,bias=1,bandwidth=1.5M", Some(40.2)).unwrap();
        assert!(ignored.is_empty());
        assert_eq!(c.serial.as_deref(), Some("978uat"));
        assert_eq!((c.ppm, c.bias, c.bandwidth_hz, c.gain_db), (-0.4, Some(true), Some(1.5e6), Some(40.2)));
        assert_eq!((c.sample_rate, c.center_freq_hz, c.index), (2_400_000.0, 131_550_000, None));
        // As `xng devices` and SoapySDR write it, label and all.
        let (c, _) = cfg("driver=rtlsdr,label=Generic RTL2832U OEM :: 00000002,rtl=1,serial=00000002", None).unwrap();
        assert_eq!((c.index, c.serial.as_deref(), c.gain_db), (Some(1), Some("00000002"), None));
        assert!(c.bias.is_none() && c.direct_sampling == DirectSampling::Off);
    }

    #[test]
    fn soapyrtlsdr_settings_keep_their_meaning() {
        let (c, ignored) = cfg(
            "driver=rtlsdr,set.direct_samp=2,set.digital_agc=true,set.iq_swap=1,set.biastee=true,set.testmode=false,antenna=RX",
            None,
        )
        .unwrap();
        assert_eq!(c.direct_sampling, DirectSampling::Q);
        assert!(c.digital_agc && c.iq_swap && c.bias == Some(true) && !c.offset_tuning);
        assert_eq!(ignored, ["set.testmode", "antenna"]);
        assert!(cfg("driver=rtlsdr,set.offset_tune=true", None).unwrap().0.offset_tuning);
        // An explicit off is passed on: the dongle keeps its last setting.
        assert_eq!(cfg("driver=rtlsdr,bias=0", None).unwrap().0.bias, Some(false));
        assert_eq!(cfg("driver=rtlsdr,set.biastee=false", None).unwrap().0.bias, Some(false));
        assert!(cfg("driver=rtlsdr,set.direct_samp=3", None).is_err());
        assert!(cfg("driver=rtlsdr,set.digital_agc=maybe", None).is_err());
        assert!(cfg("driver=rtlsdr,bias=0,set.biastee=true", None).is_err());
        assert!(cfg("driver=rtlsdr,rtl=first", None).is_err());
    }

    #[test]
    fn the_named_tuner_gain_wins_over_the_overall_gain() {
        assert_eq!(cfg("driver=rtlsdr,gain.TUNER=28", Some(40.0)).unwrap().0.gain_db, Some(28.0));
        assert_eq!(cfg("driver=rtlsdr,gain.tuner=28", None).unwrap().0.gain_db, Some(28.0));
        assert!(cfg("driver=rtlsdr,gain.IF1=6", None).is_err());
    }

    #[test]
    fn a_named_tuner_gain_is_a_device_gain() {
        use super::device_gain;
        assert_eq!(device_gain("driver=rtlsdr,gain.TUNER=28").as_deref(), Some("tuner 28 dB"));
        assert_eq!(device_gain("driver=rtlsdr"), None);
        assert_eq!(device_gain("driver=rtlsdr,backend=soapy,gain.TUNER=28"), None);
    }

    #[test]
    fn rates_are_known_without_opening_the_dongle() {
        use crate::commands::scan::RateCaps;
        match super::probe_rate_caps("driver=rtlsdr,serial=none") {
            RateCaps::Ranges(r) => assert_eq!(r, xng_sdr::rtlsdr::RATE_RANGES),
            other => panic!("{other:?}"),
        }
    }
}

#[cfg(test)]
mod ppm_tests {
    use super::ppm_ignored;
    use crate::sdr_args::SdrArgs;

    #[test]
    fn only_the_airspy_hf_plus_ignores_ppm() {
        for (sdr, want) in [
            ("driver=airspyhf,ppm=-0.5", true),
            ("driver=airspyhf,ppm=-0.5,backend=soapy", true),
            ("driver=airspyhf", false),
            ("driver=airspy,ppm=-0.34", false),
            ("driver=hackrf,ppm=-0.51", false),
            ("driver=rtlsdr,ppm=1", false),
        ] {
            assert_eq!(ppm_ignored(&SdrArgs::parse(sdr)), want, "{sdr}");
        }
    }
}
