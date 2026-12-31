//! Per-radio defaults for SoapySDR devices that need more than "open it and
//! let the driver decide": the HackRF (no AGC, an 8-bit ADC that aliases
//! below 8 MS/s, and a driver default gain of 32 dB that leaves weak L-band
//! signals in the noise) and SDRplay RSPs (an IF filter that steps from
//! 1.536 to 5 MHz, so a 2.4 MS/s capture keeps only its middle 1.5 MHz).
//!
//! Everything here applies only when the user set nothing: an explicit rate,
//! `gain`, `gain.*` stage or `bandwidth=` always wins.

use xng_types::Mode;

/// The radio families these defaults know, from the `driver=` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    HackRf,
    SdrPlay,
    Other,
}

pub fn family(driver: Option<&str>) -> Family {
    match driver.map(str::to_ascii_lowercase).as_deref() {
        Some("hackrf") => Family::HackRf,
        Some("sdrplay") => Family::SdrPlay,
        _ => Family::Other,
    }
}

/// Family of the radio an `--sdr` string selects.
pub fn family_of(sdr: &str) -> Family {
    family(crate::sdr_args::SdrArgs::parse(sdr).driver.as_deref())
}

/// L-band satellite modes: weak signals far from any broadcast transmitter,
/// where a HackRF needs its RF amplifier.
fn l_band(mode: Mode) -> bool {
    matches!(mode, Mode::Iridium | Mode::StdC | Mode::AeroL | Mode::AeroC)
}

/// HackRF gain stages (SoapyHackRF names `AMP`, `LNA`, `VGA`, in dB) for a
/// session that set no gain. `None` keeps the driver's own LNA 16 / VGA 16
/// (the drone and Wi-Fi modes were tuned against those).
///
/// L-band: LNA 40, VGA 20 and the 14 dB amplifier, the settings Iridium
/// receivers commonly run a HackRF with on a passive patch antenna. With the
/// bias tee on there is an active antenna (its own LNA) in front, so the
/// amplifier stays off to keep from overloading.
/// Everything else below 2 GHz: LNA 32, VGA 20, amplifier off.
pub fn hackrf_gains(mode: Option<Mode>, bias: bool) -> Option<[(&'static str, f64); 3]> {
    let mode = mode?;
    if l_band(mode) {
        let amp = if bias { 0.0 } else { 14.0 };
        return Some([("AMP", amp), ("LNA", 40.0), ("VGA", 20.0)]);
    }
    if crate::commands::scan::plan(mode).0 > 10_000_000.0 {
        // Drone links, Wi-Fi Remote ID, FPV: keep what they were tested with.
        return None;
    }
    Some([("AMP", 0.0), ("LNA", 32.0), ("VGA", 20.0)])
}

/// Baseband filter widths of the HackRF's MAX2837 / MAX2839 / MAX2831, Hz.
const HACKRF_FILTERS: [f64; 16] = [
    1.75e6, 2.5e6, 3.5e6, 5e6, 5.5e6, 6e6, 7e6, 8e6, 9e6, 10e6, 12e6, 14e6, 15e6, 20e6, 24e6, 28e6,
];

/// The HackRF baseband filter for a sample rate: the widest filter no wider
/// than 3/4 of the rate (what hackrf_transfer and current firmware pick).
/// Older firmware leaves the filter where the last program put it, so xng
/// always sets it.
pub fn hackrf_filter_hz(rate: f64) -> f64 {
    let want = rate * 0.75;
    HACKRF_FILTERS
        .iter()
        .copied()
        .filter(|&f| f <= want + 1.0)
        .last()
        .unwrap_or(HACKRF_FILTERS[0])
}

/// Lowest auto-chosen capture rate for this radio and mode, raised from the
/// plan's `floor` where the hardware needs it:
/// - HackRF: 8 MS/s at least (Great Scott Gadgets recommends it; below it
///   the anti-alias filters let strong out-of-band signals fold in), and
///   10 MS/s for Iridium, which then hears most of the band.
/// - SDRplay: 6 MS/s for captures of 1.5 MS/s or more. The RSP's IF filter
///   is 1.536 MHz below 5 MS/s, which would cut a 2.4 MS/s channel plan to
///   its middle; at 6 MS/s it is 6 MHz.
pub fn auto_rate_floor(sdr: &str, mode: Mode, floor: f64) -> f64 {
    match family_of(sdr) {
        Family::HackRf => {
            let min = if mode == Mode::Iridium {
                10_000_000.0
            } else {
                8_000_000.0
            };
            floor.max(min)
        }
        Family::SdrPlay if floor >= 1_500_000.0 => floor.max(6_000_000.0),
        _ => floor,
    }
}

/// Iridium on a capture of 2 MS/s or more: one wideband burst hunter
/// centred so the top of the band (1626.5 MHz, where the ring alert and
/// messaging channels are) sits inside the capture's usable width with a
/// margin, reaching as far down the 1616-1626.5 MHz duplex channels as the
/// rate allows. `usable_hz` is the width the radio passes cleanly: 80% of
/// the rate, or a HackRF's baseband filter. 14.6 MHz of usable width holds
/// the whole band.
///
/// The hunter is the only Iridium decoder fast enough for a busy band: three
/// per-channel decoders around the ring alert channel ran 6x slower than
/// real time at 2.5 MS/s (an Airspy R2 then drops most of its samples),
/// where the hunter runs about 14x faster than real time and hears every
/// channel in the capture.
///
/// The centre sits halfway between two channels (they are 41.667 kHz apart,
/// centred 20.833 kHz above multiples of 41.667 kHz from 1616 MHz), so no
/// channel lands in the hunter's DC notch.
pub fn iridium_wide_center(rate: f64, usable_hz: f64) -> Option<u64> {
    if rate < 2_000_000.0 {
        return None;
    }
    const TOP: f64 = 1_626_500_000.0;
    const MID: f64 = 1_621_250_000.0;
    const BASE: f64 = 1_616_000_000.0;
    const SPACING: f64 = 1e9 / 24_000.0; // 41.667 kHz
    let usable = usable_hz.min(rate * 0.8);
    let c = (TOP - usable * 0.45).max(MID);
    let c = BASE + ((c - BASE) / SPACING).round() * SPACING;
    Some(c.round() as u64)
}

/// The width a radio passes cleanly at `rate`, for [`iridium_wide_center`].
pub fn usable_width(sdr: &str, rate: f64) -> f64 {
    let auto = match family_of(sdr) {
        Family::HackRf => hackrf_filter_hz(rate),
        _ => rate * 0.8,
    };
    // A filter set with `bandwidth=` replaces the default one.
    match crate::sdr_args::SdrArgs::parse(sdr).bandwidth_hz {
        Some(bw) if bw > 0.0 => bw.min(rate * 0.8),
        _ => auto,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_filter_limits_the_usable_width() {
        assert_eq!(usable_width("driver=hackrf", 10e6), hackrf_filter_hz(10e6));
        assert_eq!(usable_width("driver=hackrf,bandwidth=1.75M", 10e6), 1.75e6);
        // Wider than the default filter, up to what the rate allows.
        assert_eq!(usable_width("driver=hackrf,bandwidth=7.5M", 10e6), 7.5e6);
        assert_eq!(usable_width("driver=hackrf,bandwidth=9M", 10e6), 8e6);
    }

    #[test]
    fn families_come_from_the_driver() {
        assert_eq!(family_of("driver=hackrf,serial=1"), Family::HackRf);
        assert_eq!(family_of("driver=sdrplay"), Family::SdrPlay);
        assert_eq!(family_of("driver=rtlsdr"), Family::Other);
        assert_eq!(family_of(""), Family::Other);
    }

    #[test]
    fn hackrf_l_band_gets_the_amp_unless_an_active_antenna_is_powered() {
        let g = hackrf_gains(Some(Mode::Iridium), false).unwrap();
        assert_eq!(g, [("AMP", 14.0), ("LNA", 40.0), ("VGA", 20.0)]);
        assert_eq!(
            hackrf_gains(Some(Mode::Iridium), true).unwrap()[0],
            ("AMP", 0.0)
        );
        assert_eq!(
            hackrf_gains(Some(Mode::AcarsPoa), false).unwrap(),
            [("AMP", 0.0), ("LNA", 32.0), ("VGA", 20.0)]
        );
        assert!(hackrf_gains(Some(Mode::DroneLink), false).is_none());
        assert!(hackrf_gains(None, false).is_none());
    }

    #[test]
    fn hackrf_filter_follows_the_rate() {
        assert_eq!(hackrf_filter_hz(10e6), 7e6);
        assert_eq!(hackrf_filter_hz(8e6), 6e6);
        assert_eq!(hackrf_filter_hz(20e6), 15e6);
        assert_eq!(hackrf_filter_hz(2e6), 1.75e6);
    }

    #[test]
    fn rate_floors_follow_the_hardware() {
        assert_eq!(
            auto_rate_floor("driver=hackrf", Mode::AcarsPoa, 2_400_000.0),
            8_000_000.0
        );
        assert_eq!(
            auto_rate_floor("driver=hackrf", Mode::Iridium, 2_400_000.0),
            10_000_000.0
        );
        assert_eq!(
            auto_rate_floor("driver=hackrf", Mode::DroneLink, 20_000_000.0),
            20_000_000.0
        );
        assert_eq!(
            auto_rate_floor("driver=sdrplay", Mode::Vdl2, 2_400_000.0),
            6_000_000.0
        );
        assert_eq!(
            auto_rate_floor("driver=sdrplay", Mode::Hfdl, 768_000.0),
            768_000.0
        );
        assert_eq!(
            auto_rate_floor("driver=rtlsdr", Mode::Iridium, 2_400_000.0),
            2_400_000.0
        );
    }

    #[test]
    fn iridium_wide_capture_reaches_down_from_the_top_of_the_band() {
        assert_eq!(iridium_wide_center(1_000_000.0, 800_000.0), None);
        // Airspy R2 / RTL-SDR at 2.5 MS/s: 2 MHz usable, ring alert channel
        // (1626.271) 688 kHz above the centre.
        assert_eq!(iridium_wide_center(2_500_000.0, 2_000_000.0), Some(1_625_583_333));
        // HackRF at 10 MS/s: 7 MHz filter, ring alert channels 3.1 MHz up.
        let hackrf = usable_width("driver=hackrf", 10_000_000.0);
        assert_eq!(hackrf, 7_000_000.0);
        assert_eq!(
            iridium_wide_center(10_000_000.0, hackrf),
            Some(1_623_333_333)
        );
        // SDRplay at 6 MS/s: 4.8 MHz usable.
        assert_eq!(
            iridium_wide_center(6_000_000.0, usable_width("driver=sdrplay", 6e6)),
            Some(1_624_333_333)
        );
        assert_eq!(
            iridium_wide_center(20_000_000.0, 15_000_000.0),
            Some(1_621_250_000)
        );
    }
}
