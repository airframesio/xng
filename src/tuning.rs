//! Tuning resolution: turning a mode plus optional rate / center / channel
//! choices into a concrete capture plan. Strict ([`parse_tune`], for
//! decode/listen) or zero-config ([`resolve_tune_auto`], deriving whatever
//! is omitted from the mode's built-in frequency plan).

/// What the user asked to tune, before resolution. Every field but `mode`
/// may be left empty; [`resolve_tune_auto`] fills the gaps.
#[derive(Clone, Debug, Default)]
pub struct Tune {
    /// Decode mode name (e.g. "acars", "vdl2", "ais").
    pub mode: String,
    /// Capture sample rate in Hz.
    pub sample_rate: Option<f64>,
    /// Capture center frequency (e.g. "131.500M").
    pub center_freq: Option<String>,
    /// Channel frequencies (e.g. "131.550").
    pub channels: Vec<String>,
    /// Receiver location as "lat,lon".
    pub receiver_pos: Option<String>,
    /// Only pass ACARS messages with these labels.
    pub filter_labels: Vec<String>,
    /// Drop ACARS messages with these labels.
    pub exclude_labels: Vec<String>,
    /// Demod effort override.
    pub demod_effort: Option<crate::runtime::DemodEffort>,
    /// VDL2 only: reject bursts beyond this carrier offset (ppm).
    pub max_ppm: Option<f64>,
}

impl Tune {
    /// The ACARS label filter this tune asks for.
    pub fn label_filter(&self) -> crate::runtime::LabelFilter {
        crate::runtime::LabelFilter {
            include: self.filter_labels.clone(),
            exclude: self.exclude_labels.clone(),
        }
    }
}

/// Parse `--receiver-pos` / `receiver-pos` ("lat,lon").
pub fn parse_receiver_pos(s: &Option<String>) -> anyhow::Result<Option<(f64, f64)>> {
    match s {
        None => Ok(None),
        Some(v) => {
            let (a, b) = v
                .split_once(',')
                .ok_or_else(|| anyhow::anyhow!("--receiver-pos wants lat,lon"))?;
            Ok(Some((a.trim().parse()?, b.trim().parse()?)))
        }
    }
}

/// Strict tune parsing for decode/listen: everything must be explicit.
pub fn parse_tune(tune: &Tune) -> anyhow::Result<(xng_types::Mode, f64, u64, Vec<u64>)> {
    let mode: xng_types::Mode = tune.mode.parse().map_err(|e: String| anyhow::anyhow!(e))?;
    let rate = tune
        .sample_rate
        .ok_or_else(|| anyhow::anyhow!("missing -r/--sample-rate"))?;
    let center = tune
        .center_freq
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing -c/--center-freq"))?;
    let center = crate::freq::parse_hz(center)?;
    // The FPV detector takes the whole capture: its one "channel" is the
    // capture centre.
    if mode == xng_types::Mode::Fpv {
        return Ok((mode, rate, center, vec![center]));
    }
    // Sonde sessions scan the band by default, so channels are optional.
    // Bluetooth 5 without --channels: every LE channel inside the capture.
    if mode == xng_types::Mode::Ble5 && tune.channels.is_empty() {
        let channels = xng_mode_ble5::channels_in_capture(center, rate);
        anyhow::ensure!(
            !channels.is_empty(),
            "no Bluetooth LE channel fits this capture: centre it on one (2402..2480 MHz, 2 MHz apart)"
        );
        return Ok((mode, rate, center, channels));
    }
    anyhow::ensure!(!tune.channels.is_empty() || mode == xng_types::Mode::Sonde, "missing --channels");
    let channels = parse_channels(&tune.channels)?;
    Ok((mode, rate, center, channels))
}

/// Parse a channel list, keeping each frequency once (in first-listed
/// order): every listed channel gets its own decoder, so a repeat would
/// decode and publish each transmission twice, and modes that skip the
/// cross-channel dedup (AIS, EOT) would pass both copies on.
pub fn parse_channels(channels: &[String]) -> anyhow::Result<Vec<u64>> {
    let mut out: Vec<u64> = Vec::with_capacity(channels.len());
    for c in channels {
        let hz = crate::freq::parse_hz(c)?;
        if out.contains(&hz) {
            tracing::warn!("channel {c} is listed more than once: decoding it once");
        } else {
            out.push(hz);
        }
    }
    Ok(out)
}

/// Zero-config tuning for the tui: anything omitted is derived from the
/// mode's built-in frequency plan — sample rate from the plan (checked
/// against the device's advertised rates where a native backend can
/// tell us), channels from the densest capture window that fits it
/// (trimmed to a CPU budget, core channels first), center from the
/// chosen channels.
pub fn resolve_tune_auto(
    tune: &Tune,
    sdr: &str,
) -> anyhow::Result<(xng_types::Mode, f64, u64, Vec<u64>)> {
    let mode: xng_types::Mode = tune.mode.parse().map_err(|e: String| anyhow::anyhow!(e))?;
    let (plan_rate, plan_channels) = crate::commands::scan::plan(mode);
    // Explicit channels wider than the plan's capture (airband on an Airspy,
    // say) need a faster rate: ask the device for one that holds them, so an
    // Airspy Mini takes 6 MS/s and an R2 10 MS/s by themselves.
    let floor = match explicit_span_hz(&tune.channels)? {
        Some(span) => plan_rate.max(rate_for_span(span, crate::commands::scan::passband(mode))),
        None if sonde_wide(mode, tune, sdr) => SONDE_WIDE_RATE,
        None => plan_rate,
    };
    // HackRF and SDRplay need wider captures than the plan's (aliasing,
    // IF filter steps): see sdr_defaults.
    let floor = crate::sdr_defaults::auto_rate_floor(sdr, mode, floor);
    let rate = match tune.sample_rate {
        Some(r) => r,
        None => {
            let caps = crate::sdr_open::probe_rate_caps(sdr);
            let r = crate::commands::scan::choose_rate(&caps, mode, floor);
            if r < floor - 1e-6 {
                tracing::warn!(
                    "auto-tune: the channels span more than this radio can capture ({} S/s at most); \
                     some will be refused",
                    r as u64
                );
            }
            if r != plan_rate && r == floor && floor > plan_rate {
                tracing::info!(
                    "auto-tune: {} S/s for this radio (its filters need captures this wide)",
                    r as u64
                );
            } else if r != plan_rate {
                tracing::info!(
                    "auto-tune: {}",
                    crate::commands::scan::rate_change_reason(&caps, mode, r, plan_rate)
                );
            }
            if let Some(hint) = crate::commands::scan::rate_choice_hint(mode, r, plan_rate) {
                tracing::info!("auto-tune: {hint}");
            }
            r
        }
    };

    // FPV: one detector over the whole capture, centred where asked (the
    // first listed channel when no centre is given, else Fat Shark 4).
    if mode == xng_types::Mode::Fpv {
        let center = match (&tune.center_freq, tune.channels.first()) {
            (Some(c), _) => crate::freq::parse_hz(c)?,
            (None, Some(c)) => crate::freq::parse_hz(c)?,
            (None, None) => plan_channels[0],
        };
        return Ok((mode, rate, center, vec![center]));
    }

    // Explicit channels: only the center may need deriving.
    if !tune.channels.is_empty() {
        let channels = parse_channels(&tune.channels)?;
        let center = match &tune.center_freq {
            Some(c) => crate::freq::parse_hz(c)?,
            None => centroid_off_dc(&channels, crate::commands::scan::passband(mode) > 0.0),
        };
        return Ok((mode, rate, center, channels));
    }

    // Sonde scanning on a fast radio: center the capture on the band so
    // the scanner watches as much of 400-406 MHz as the rate holds.
    if sonde_wide(mode, tune, sdr) && rate > 2_400_000.0 {
        let center = SONDE_BAND_CENTER;
        let half = (rate * 0.4) as i64;
        let channels: Vec<u64> =
            plan_channels.iter().copied().filter(|f| (*f as i64 - center as i64).abs() <= half).collect();
        tracing::info!(
            "auto-tune: sonde scan over {:.3} to {:.3} MHz at {} S/s",
            (center as i64 - half) as f64 / 1e6,
            (center as i64 + half) as f64 / 1e6,
            rate as u64
        );
        return Ok((mode, rate, center, channels));
    }

    // Iridium on a wide capture: one wideband burst hunter at the capture
    // centre (a channel at zero offset), placed to hear the ring alert and
    // as many duplex channels as fit.
    // The wideband decoder takes whole multiples of 250 kS/s; other rates
    // keep the per-channel plan, whose DDCs resample.
    if mode == xng_types::Mode::Iridium
        && tune.center_freq.is_none()
        && (rate as u64) % 250_000 == 0
        && rate.fract() == 0.0
    {
        let usable = crate::sdr_defaults::usable_width(sdr, rate);
        if let Some(center) = crate::sdr_defaults::iridium_wide_center(rate, usable) {
            let half = usable / 2.0;
            tracing::info!(
                "auto-tune: Iridium wideband over {:.3} to {:.3} MHz at {} S/s",
                (center as f64 - half) / 1e6,
                (center as f64 + half) / 1e6,
                rate as u64
            );
            return Ok((mode, rate, center, vec![center]));
        }
    }

    // Explicit center, channels from the plan: keep plan channels that
    // fit the capture around that center.
    if let Some(c) = &tune.center_freq {
        let center = crate::freq::parse_hz(c)?;
        let half = (rate * 0.4) as i64; // 80% usable width, half each side
        let channels: Vec<u64> = plan_channels
            .iter()
            .copied()
            .filter(|f| (*f as i64 - center as i64).abs() <= half)
            .collect();
        anyhow::ensure!(
            !channels.is_empty(),
            "no {mode} plan channels within the capture around {:.3} MHz; pass --channels",
            center as f64 / 1e6
        );
        return Ok((mode, rate, center, channels));
    }

    // Fully automatic. DDC-per-channel is cheap, but a small box should
    // not be saddled with a worldwide plan: budget ~4 channels per core.
    let budget = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) * 4;
    let (center, channels) = crate::commands::scan::auto_window(mode, rate, budget)
        .ok_or_else(|| {
            anyhow::anyhow!("mode {mode} has no built-in frequency plan; pass --channels")
        })?;
    tracing::info!(
        "auto-tune: {} channel(s) around {:.3} MHz at {} S/s (budget {budget})",
        channels.len(),
        center as f64 / 1e6,
        rate as u64
    );
    Ok((mode, rate, center, channels))
}

/// Rate a fast radio is asked for when a sonde session scans with nothing
/// tuned by hand: 6 MS/s holds 400.6-405.4 MHz (Airspy Mini, HackRF,
/// SDRplay); an Airspy R2 takes 10 MS/s and holds the whole band.
const SONDE_WIDE_RATE: f64 = 6_000_000.0;
const SONDE_BAND_CENTER: u64 = 403_000_000;

/// A sonde session with no rate, center or channels given, on a radio that
/// is not an RTL-SDR (those drop samples above 2.4 MS/s, so they keep the
/// plan's narrower capture).
fn sonde_wide(mode: xng_types::Mode, tune: &Tune, sdr: &str) -> bool {
    mode == xng_types::Mode::Sonde
        && tune.channels.is_empty()
        && tune.center_freq.is_none()
        && tune.sample_rate.is_none()
        && !sdr.to_ascii_lowercase().contains("rtlsdr")
}

/// Spread of explicitly listed channels in Hz (lowest to highest), or None
/// when there are fewer than two.
fn explicit_span_hz(channels: &[String]) -> anyhow::Result<Option<f64>> {
    if channels.len() < 2 {
        return Ok(None);
    }
    let hz = channels.iter().map(|c| crate::freq::parse_hz(c)).collect::<anyhow::Result<Vec<u64>>>()?;
    let (lo, hi) = (*hz.iter().min().unwrap(), *hz.iter().max().unwrap());
    Ok(Some((hi - lo) as f64))
}

/// Smallest sample rate that holds channels spread over `span` Hz, each
/// `passband` Hz wide either side, with 50 kHz for the centre being nudged
/// off a channel and 10% kept clear of the band edges. A 2 MHz airband
/// spread stays within 2.4 MS/s; 4.8 MHz needs 6 MS/s (Airspy Mini).
pub fn rate_for_span(span: f64, passband: f64) -> f64 {
    (span + 2.0 * passband + 50_000.0) / 0.9
}

/// Midpoint of a channel set. For DDC modes (`avoid_dc`) the midpoint is
/// nudged off any exact channel so no carrier sits at DC; whole-capture
/// modes (Mode S) require the channel AT the center, so they pass
/// `avoid_dc = false`.
pub fn centroid_off_dc(channels: &[u64], avoid_dc: bool) -> u64 {
    let center =
        (channels.iter().min().unwrap() + channels.iter().max().unwrap()) / 2;
    if avoid_dc && channels.contains(&center) { center + 25_000 } else { center }
}

#[cfg(test)]
mod channel_tests {
    use super::parse_channels;

    #[test]
    fn repeated_channels_are_decoded_once() {
        let list = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // The same frequency written two ways, and a third time.
        let got = parse_channels(&list(&["457.9375", "452.9375", "457.9375M", "457937500"])).unwrap();
        assert_eq!(got, vec![457_937_500, 452_937_500]);
        assert!(parse_channels(&list(&["nope"])).is_err());
    }
}

#[cfg(test)]
mod rate_tests {
    use super::rate_for_span;
    use crate::commands::scan::{choose_rate, passband, RateCaps};
    use xng_types::Mode;

    fn floor(span_mhz: f64) -> f64 {
        2_400_000f64.max(rate_for_span(span_mhz * 1e6, passband(Mode::Airband)))
    }

    #[test]
    fn two_mhz_of_airband_keeps_the_plan_rate() {
        assert_eq!(floor(2.0), 2_400_000.0);
        let rtl = RateCaps::Ranges(vec![(225_001.0, 300_000.0, 0.0), (900_001.0, 3_200_000.0, 0.0)]);
        assert_eq!(choose_rate(&rtl, Mode::Airband, floor(2.0)), 2_400_000.0);
    }

    #[test]
    fn wide_airband_takes_the_airspy_fast_rate() {
        let mini = RateCaps::Discrete(vec![6_000_000, 3_000_000]);
        let r2 = RateCaps::Discrete(vec![10_000_000, 2_500_000]);
        // Narrow lists stay on the slow rate.
        assert_eq!(choose_rate(&mini, Mode::Airband, floor(2.0)), 3_000_000.0);
        assert_eq!(choose_rate(&r2, Mode::Airband, floor(2.0)), 2_500_000.0);
        // 4.8 MHz (the Mini's usable span) needs 6 MS/s; 8 MHz needs 10.
        assert_eq!(choose_rate(&mini, Mode::Airband, floor(4.8)), 6_000_000.0);
        assert_eq!(choose_rate(&r2, Mode::Airband, floor(4.8)), 10_000_000.0);
        assert_eq!(choose_rate(&r2, Mode::Airband, floor(8.0)), 10_000_000.0);
    }
}

#[cfg(test)]
mod radio_default_tests {
    use super::{resolve_tune_auto, Tune};

    fn tune(mode: &str) -> Tune {
        Tune {
            mode: mode.into(),
            sample_rate: None,
            center_freq: None,
            channels: Vec::new(),
            receiver_pos: None,
            filter_labels: Vec::new(),
            exclude_labels: Vec::new(),
            demod_effort: None,
            max_ppm: None,
        }
    }

    // No radio is attached, so the rate probe comes back empty and the
    // floor decides, as it does when the driver can't be asked.
    #[test]
    fn iridium_on_a_hackrf_hunts_a_wide_capture() {
        let (_, rate, center, channels) = resolve_tune_auto(&tune("iridium"), "driver=hackrf,serial=none").unwrap();
        assert_eq!(rate, 10_000_000.0);
        assert_eq!(center, 1_623_333_333);
        assert_eq!(channels, vec![center]);
    }

    #[test]
    fn hackrf_acars_runs_at_8_msps() {
        let (_, rate, _, channels) = resolve_tune_auto(&tune("acars"), "driver=hackrf,serial=none").unwrap();
        assert_eq!(rate, 8_000_000.0);
        assert!(!channels.is_empty());
    }

    // Airspy R2 and RTL-SDR run Iridium at 2.5 MS/s: one wideband hunter
    // centred between channels, not per-channel decoders around 1626.271
    // MHz, which ran 6x slower than real time on a busy band.
    #[test]
    fn iridium_at_2_5_msps_hunts_the_whole_capture() {
        let mut t = tune("iridium");
        t.sample_rate = Some(2_500_000.0);
        let (_, rate, center, channels) = resolve_tune_auto(&t, "driver=airspy,serial=none").unwrap();
        assert_eq!(rate, 2_500_000.0);
        assert_eq!(center, 1_625_583_333);
        assert_eq!(channels, vec![center]);
    }

    #[test]
    fn rtl_iridium_keeps_the_plan() {
        let (_, rate, _, channels) = resolve_tune_auto(&tune("iridium"), "driver=rtlsdr,serial=none").unwrap();
        assert!(rate < 3_000_000.0);
        assert!(channels.len() > 1 || rate < 6e6);
    }
}
