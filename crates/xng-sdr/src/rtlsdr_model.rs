//! Which RTL-SDR this is, where it matters: the RTL-SDR Blog V4 and V4L.
//!
//! Most RTL-SDRs are an RTL2832U with an R820T/R860 tuner on the dongle's
//! 28.8 MHz crystal, and every librtlsdr drives them. Two RTL-SDR Blog models
//! need a library that knows them by their USB strings (manufacturer
//! `RTLSDRBlog`, product `Blog V4` or `Blog V4L`):
//!
//! - **V4** (R828D tuner). Its tuner runs from the 28.8 MHz crystal, where
//!   librtlsdr assumes 16 MHz for an R828D; it has three switched inputs
//!   (HF through a built-in 28.8 MHz upconverter, VHF, UHF). A library
//!   without V4 support programs the tuner's PLL for the wrong crystal, so
//!   every frequency is wrong and nothing is received. Support arrived in
//!   librtlsdr 2.0.0 (osmocom, November 2023) and in RTL-SDR Blog's own
//!   driver; Debian 12 and Ubuntu 22.04 ship 0.6.0, which has none.
//! - **V4L** ("V4 Lite", R828S tuner, which answers as an R820T). It works
//!   as an ordinary dongle above 28.8 MHz with any library; HF through its
//!   upconverter needs librtlsdr 2.0.3 (August 2026) or RTL-SDR Blog's
//!   driver.
//!
//! A library that supports the V4 reports the tuner's crystal as 28.8 MHz
//! from `rtlsdr_get_xtal_freq`; one that does not reports 16 MHz. That is
//! the check here (see [`v4_tuner_clock_ok`]): it reads what the library
//! will tune with, whatever its version number says.

/// The USB manufacturer string of RTL-SDR Blog's V4 family.
pub const BLOG_MANUFACTURER: &str = "RTLSDRBlog";

/// An RTL-SDR Blog model that needs a library which knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlogModel {
    /// RTL-SDR Blog V4 (R828D).
    V4,
    /// RTL-SDR Blog V4L, the "V4 Lite" (R828S).
    V4L,
}

impl BlogModel {
    /// The model the dongle's USB strings name, as librtlsdr tells it:
    /// both strings exactly.
    pub fn from_usb_strings(manufacturer: &str, product: &str) -> Option<Self> {
        if manufacturer != BLOG_MANUFACTURER {
            return None;
        }
        match product {
            "Blog V4" => Some(Self::V4),
            "Blog V4L" => Some(Self::V4L),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::V4 => "RTL-SDR Blog V4",
            Self::V4L => "RTL-SDR Blog V4L",
        }
    }
}

/// Below this the V4 and V4L receive through their upconverter (the library
/// adds the 28.8 MHz itself, so the frequency asked for is the one received).
pub const UPCONVERTER_BELOW_HZ: u64 = 28_800_000;

/// The crystal a V4's tuner runs from.
const V4_TUNER_XTAL_HZ: f64 = 28_800_000.0;

/// Whether the tuner crystal the library reports for a V4
/// (`rtlsdr_get_xtal_freq`) is the V4's 28.8 MHz. A library without V4
/// support reports the generic R828D's 16 MHz. (The value carries the ppm
/// correction set on the device, hence the margin.)
pub fn v4_tuner_clock_ok(tuner_xtal_hz: u32) -> bool {
    (tuner_xtal_hz as f64 - V4_TUNER_XTAL_HZ).abs() <= V4_TUNER_XTAL_HZ * 0.002
}

/// Set to `0`, `off` or `false` to open a V4 even when the library looks
/// too old for it (should the check ever be wrong about a library).
pub const V4_CHECK_ENV: &str = "XNG_RTLSDR_V4_CHECK";

/// Whether the V4 library check is on (see [`V4_CHECK_ENV`]).
pub fn v4_check_enabled() -> bool {
    !matches!(
        std::env::var(V4_CHECK_ENV).map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Ok("0" | "off" | "false" | "no")
    )
}

/// What to tell the owner of a V4 whose librtlsdr cannot drive it.
/// `library` is where the library was loaded from, when known.
pub fn v4_unsupported(tuner_xtal_hz: u32, library: Option<&str>) -> String {
    let which = match library {
        Some(path) => format!("the librtlsdr in use ({path})"),
        None => "the librtlsdr in use".to_owned(),
    };
    format!(
        "this is an RTL-SDR Blog V4, and {which} is too old for it: it runs the tuner as if from a \
         {:.1} MHz crystal (the V4's is 28.8 MHz), so every frequency would be wrong. Install librtlsdr 2.0 or \
         later, or RTL-SDR Blog's driver (https://github.com/rtlsdrblog/rtl-sdr-blog); Debian 12 and Ubuntu 22.04 \
         ship 0.6, which predates the V4. The xng Docker image has a library that supports it. \
         ({V4_CHECK_ENV}=0 skips this check.)",
        tuner_xtal_hz as f64 / 1e6
    )
}

/// A caution for the log when one of these models is asked for direct
/// sampling, or a V4L is tuned below 28.8 MHz: how it receives HF, and what
/// that needs.
pub fn hf_note(model: BlogModel, center_hz: u64, direct_sampling: bool) -> Option<String> {
    if direct_sampling {
        return Some(format!(
            "{} receives HF through its built-in upconverter, not by direct sampling: \
             drop set.direct_samp and tune the HF frequency itself",
            model.name()
        ));
    }
    if center_hz >= UPCONVERTER_BELOW_HZ {
        return None;
    }
    match model {
        // The library switches the V4's upconverter in by itself, and the
        // tuner clock check has already vouched for the library.
        BlogModel::V4 => None,
        BlogModel::V4L => Some(
            "RTL-SDR Blog V4L: below 28.8 MHz it receives through its built-in upconverter, which needs \
             librtlsdr 2.0.3 or later, or RTL-SDR Blog's driver; an older library tunes it as a plain R820T \
             and hears nothing there"
                .to_owned(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_usb_strings_name_the_model() {
        assert_eq!(BlogModel::from_usb_strings("RTLSDRBlog", "Blog V4"), Some(BlogModel::V4));
        assert_eq!(BlogModel::from_usb_strings("RTLSDRBlog", "Blog V4L"), Some(BlogModel::V4L));
        // The V3 and generic dongles need nothing special.
        assert_eq!(BlogModel::from_usb_strings("RTLSDRBlog", "Blog V3"), None);
        assert_eq!(BlogModel::from_usb_strings("Realtek", "RTL2838UHIDIR"), None);
        // librtlsdr compares both strings exactly; so does this.
        assert_eq!(BlogModel::from_usb_strings("Realtek", "Blog V4"), None);
        assert_eq!(BlogModel::from_usb_strings("RTLSDRBlog", "Blog V4 "), None);
        assert_eq!(BlogModel::V4.name(), "RTL-SDR Blog V4");
    }

    #[test]
    fn a_library_without_v4_support_shows_in_the_tuner_clock() {
        assert!(v4_tuner_clock_ok(28_800_000));
        // With a ppm correction already set on the device.
        assert!(v4_tuner_clock_ok(28_801_440));
        assert!(v4_tuner_clock_ok(28_798_000));
        // librtlsdr 0.6: the generic R828D crystal.
        assert!(!v4_tuner_clock_ok(16_000_000));
        assert!(!v4_tuner_clock_ok(0));
        let m = v4_unsupported(16_000_000, Some("/usr/lib/x86_64-linux-gnu/librtlsdr.so.0"));
        assert!(m.contains("16.0 MHz") && m.contains("librtlsdr 2.0") && m.contains("librtlsdr.so.0"), "{m}");
        assert!(v4_unsupported(16_000_000, None).contains("the librtlsdr in use is too old"));
    }

    #[test]
    fn hf_goes_through_the_upconverter() {
        assert_eq!(hf_note(BlogModel::V4, 131_550_000, false), None);
        assert_eq!(hf_note(BlogModel::V4L, 28_800_000, false), None);
        assert_eq!(hf_note(BlogModel::V4, 8_927_000, false), None);
        assert!(hf_note(BlogModel::V4L, 8_927_000, false).unwrap().contains("2.0.3"));
        assert!(hf_note(BlogModel::V4, 131_550_000, true).unwrap().contains("not by direct sampling"));
    }
}
