//! Ask the librtlsdr that SoapyRTLSDR uses whether it can drive an RTL-SDR
//! Blog V4, before SoapySDR opens one.
//!
//! Through SoapySDR, xng never calls librtlsdr itself, and SoapyRTLSDR has no
//! way to say what its library makes of a V4. A library without V4 support
//! opens the dongle without complaint and then tunes every frequency wrong
//! (see [`crate::rtlsdr_model`]), which looks like an antenna problem. So
//! when the dongle about to be opened is a V4, the library is loaded here at
//! run time (the copy already in the process, once SoapyRTLSDR has loaded
//! it), the dongle opened for a moment, and its tuner clock read.
//!
//! Nothing here is needed to build xng, and nothing runs unless a V4 is the
//! dongle being opened. When the library cannot be found or the dongle is
//! busy there is no verdict, and the open goes ahead as before.

use crate::rtlsdr_model::{v4_tuner_clock_ok, BlogModel};
use libloading::Library;
use std::os::raw::{c_char, c_int, c_void};

/// One attached RTL-SDR, as the library lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dongle {
    pub index: u32,
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
}

impl Dongle {
    pub fn model(&self) -> Option<BlogModel> {
        BlogModel::from_usb_strings(&self.manufacturer, &self.product)
    }
}

/// What the library makes of a V4.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct V4Verdict {
    /// Whether the library runs the V4's tuner from the right clock.
    pub supported: bool,
    /// The tuner crystal the library reported, Hz.
    pub tuner_xtal_hz: u32,
    /// Where the library was loaded from (a path, or the name it was
    /// found under).
    pub library: String,
}

type CountFn = unsafe extern "C" fn() -> u32;
type StringsFn = unsafe extern "C" fn(u32, *mut c_char, *mut c_char, *mut c_char) -> c_int;
type OpenFn = unsafe extern "C" fn(*mut *mut c_void, u32) -> c_int;
type CloseFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type XtalFn = unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> c_int;

/// The librtlsdr files mapped into this process, from `/proc/self/maps`
/// text: the copy SoapyRTLSDR brought in, whichever of several installed
/// ones the loader chose.
fn mapped_libraries(maps: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in maps.lines() {
        // address perms offset dev inode path
        let Some(path) = line.splitn(6, ' ').nth(5).map(str::trim) else { continue };
        let file = path.rsplit('/').next().unwrap_or(path);
        if file.starts_with("librtlsdr.so") && !out.iter().any(|p| p == path) {
            out.push(path.to_owned());
        }
    }
    out
}

/// Where to look for librtlsdr: what is already loaded first, then the
/// names it is installed under.
fn candidates() -> Vec<String> {
    let mut names = Vec::new();
    if cfg!(target_os = "linux") {
        if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
            names.extend(mapped_libraries(&maps));
        }
        names.extend(["librtlsdr.so.0", "librtlsdr.so.2", "librtlsdr.so"].map(String::from));
    } else if cfg!(target_os = "macos") {
        for dir in ["", "/opt/homebrew/lib/", "/usr/local/lib/"] {
            for file in ["librtlsdr.0.dylib", "librtlsdr.2.dylib", "librtlsdr.dylib"] {
                names.push(format!("{dir}{file}"));
            }
        }
    } else if cfg!(windows) {
        names.extend(["rtlsdr.dll", "librtlsdr.dll"].map(String::from));
    }
    names
}

fn load() -> Option<(Library, String)> {
    candidates().into_iter().find_map(|name| {
        // SAFETY: librtlsdr's initialisers do nothing but set up libusb's
        // defaults; it is the library SoapyRTLSDR loads anyway.
        unsafe { Library::new(&name) }.ok().map(|lib| (lib, name))
    })
}

fn text(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn list(lib: &Library) -> Option<Vec<Dongle>> {
    // SAFETY: the signatures are librtlsdr's (rtl-sdr.h), unchanged since 0.5.
    unsafe {
        let count = lib.get::<CountFn>(b"rtlsdr_get_device_count\0").ok()?;
        let strings = lib.get::<StringsFn>(b"rtlsdr_get_device_usb_strings\0").ok()?;
        Some(
            (0..count())
                .map(|index| {
                    // librtlsdr writes up to 256 bytes into each.
                    let (mut m, mut p, mut s) = ([0 as c_char; 256], [0 as c_char; 256], [0 as c_char; 256]);
                    let ok = strings(index, m.as_mut_ptr(), p.as_mut_ptr(), s.as_mut_ptr()) == 0;
                    let get = |b: &[c_char]| if ok { text(b) } else { String::new() };
                    Dongle { index, manufacturer: get(&m), product: get(&p), serial: get(&s) }
                })
                .collect(),
        )
    }
}

/// The attached RTL-SDRs as librtlsdr lists them (it opens none of them),
/// or `None` when no librtlsdr can be loaded.
pub fn dongles() -> Option<Vec<Dongle>> {
    list(&load()?.0)
}

/// What a SoapyRTLSDR device string says about which dongle to open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selector<'a> {
    pub serial: Option<&'a str>,
    /// `rtl=N`, the device index.
    pub index: Option<u32>,
    /// `label=NAME :: SERIAL`, as SoapyRTLSDR's own listing gives it.
    pub label: Option<&'a str>,
}

impl<'a> Selector<'a> {
    /// The selecting keys of a device string (`driver=rtlsdr,serial=1,rtl=0`).
    pub fn parse(args: &'a str) -> Self {
        let get = |key: &str| {
            args.split(',').filter_map(|p| p.split_once('=')).find(|(k, _)| k.trim() == key).map(|(_, v)| v.trim())
        };
        Self { serial: get("serial"), index: get("rtl").and_then(|v| v.parse().ok()), label: get("label") }
    }
}

/// The dongles a device string may open. SoapyRTLSDR 0.3.1 and later open
/// the first dongle with the `serial=` asked for (the first of all without
/// one) and ignore the rest; 0.3.0 and earlier go by `rtl=N` first, then
/// the serial, then the label. Which SoapyRTLSDR is installed is not
/// known here, so when the two rules pick different dongles both are
/// returned, the newer rule's first.
pub fn soapy_choices<'a>(dongles: &'a [Dongle], sel: Selector<'_>) -> Vec<&'a Dongle> {
    let by_serial = |sn: &str| dongles.iter().find(|d| d.serial == sn);
    let newer = match sel.serial {
        Some(sn) => by_serial(sn),
        None => dongles.first(),
    };
    // A label names the dongle by librtlsdr's device name and its serial.
    // Only the serial is known here, so dongles that share it all count.
    let older: Vec<&Dongle> = match (sel.index, sel.serial, sel.label) {
        (Some(i), _, _) => dongles.iter().filter(|d| d.index == i).collect(),
        (None, Some(sn), _) => by_serial(sn).into_iter().collect(),
        (None, None, Some(label)) => match label.rsplit_once(" :: ") {
            Some((_, sn)) => dongles.iter().filter(|d| d.serial == sn).collect(),
            None => Vec::new(),
        },
        (None, None, None) => dongles.first().into_iter().collect(),
    };
    let mut out: Vec<&Dongle> = newer.into_iter().collect();
    for o in older {
        if !out.iter().any(|d| d.index == o.index) {
            out.push(o);
        }
    }
    out
}

fn verdict(lib: &Library, library: &str, index: u32) -> Option<V4Verdict> {
    // SAFETY: as in `list`; the handle is closed before returning.
    unsafe {
        let open = lib.get::<OpenFn>(b"rtlsdr_open\0").ok()?;
        let close = lib.get::<CloseFn>(b"rtlsdr_close\0").ok()?;
        let xtal = lib.get::<XtalFn>(b"rtlsdr_get_xtal_freq\0").ok()?;
        let mut dev: *mut c_void = std::ptr::null_mut();
        if open(&mut dev, index) != 0 || dev.is_null() {
            return None;
        }
        let mut tuner_xtal_hz = 0u32;
        let got = xtal(dev, std::ptr::null_mut(), &mut tuner_xtal_hz);
        close(dev);
        (got == 0).then(|| V4Verdict {
            supported: v4_tuner_clock_ok(tuner_xtal_hz),
            tuner_xtal_hz,
            library: library.to_owned(),
        })
    }
}

/// Whether the librtlsdr in use can drive the RTL-SDR Blog V4 at this
/// index (from [`dongles`]). `None` when that dongle is not a V4 (nothing
/// is opened then), or when there is no verdict: no library found, or the
/// dongle could not be opened.
pub fn v4_verdict(index: u32) -> Option<V4Verdict> {
    let (lib, library) = load()?;
    let dongles = list(&lib)?;
    let chosen = dongles.iter().find(|d| d.index == index)?;
    if chosen.model() != Some(BlogModel::V4) {
        return None;
    }
    verdict(&lib, &library, chosen.index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dongle(index: u32, product: &str, serial: &str) -> Dongle {
        let manufacturer = if product.starts_with("Blog") { "RTLSDRBlog" } else { "Realtek" };
        Dongle { index, manufacturer: manufacturer.into(), product: product.into(), serial: serial.into() }
    }

    #[test]
    fn the_loaded_library_is_found_in_the_process_map() {
        let maps = "\
7f1c2a400000-7f1c2a428000 r--p 00000000 fd:01 1311 /usr/lib/x86_64-linux-gnu/libc.so.6
7f1c2b000000-7f1c2b004000 r--p 00000000 fd:01 2212 /usr/local/lib/librtlsdr.so.0.6git
7f1c2b004000-7f1c2b010000 r-xp 00004000 fd:01 2212 /usr/local/lib/librtlsdr.so.0.6git
7f1c2b100000-7f1c2b104000 r--p 00000000 fd:01 2290 /usr/lib/x86_64-linux-gnu/SoapySDR/modules0.8/librtlsdrSupport.so
7ffd3c1e0000-7ffd3c201000 rw-p 00000000 00:00 0 [stack]
7f1c2c000000-7f1c2c001000 rw-p 00000000 00:00 0
";
        // Once, and not SoapyRTLSDR's own module (librtlsdrSupport.so).
        assert_eq!(mapped_libraries(maps), ["/usr/local/lib/librtlsdr.so.0.6git"]);
        assert!(mapped_libraries("").is_empty());
    }

    #[test]
    fn the_dongle_checked_is_the_one_soapyrtlsdr_would_open() {
        // The three dongles of the report this came from: a V4 and two others.
        let three = [dongle(0, "RTL2838UHIDIR", "00000001"), dongle(1, "Blog V4", "00000001"), dongle(2, "RTL2832U", "77")];
        let pick = |args: &str| -> Vec<u32> {
            soapy_choices(&three, Selector::parse(args)).iter().map(|d| d.index).collect()
        };
        assert_eq!(pick("driver=rtlsdr"), [0]);
        // A shared serial opens the first that has it.
        assert_eq!(pick("driver=rtlsdr,serial=00000001"), [0]);
        assert_eq!(pick("driver=rtlsdr, serial=77"), [2]);
        assert!(pick("driver=rtlsdr,serial=nope").is_empty());
        // rtl=N decides for SoapyRTLSDR 0.3.0 and is ignored by later ones:
        // either dongle may be the one opened.
        assert_eq!(pick("driver=rtlsdr,rtl=1"), [0, 1]);
        assert_eq!(pick("driver=rtlsdr,serial=77,rtl=1"), [2, 1]);
        assert_eq!(pick("driver=rtlsdr,serial=77,rtl=2"), [2]);
        assert_eq!(pick("driver=rtlsdr,rtl=9"), [0]);
        assert_eq!(pick("driver=rtlsdr,rtl=x"), [0]);
        // A label alone: its serial for the older ones, the first for the newer.
        assert_eq!(pick("driver=rtlsdr,label=Generic RTL2832U OEM :: 77"), [0, 2]);
        // Two dongles carry the label's serial: either may be the one meant.
        assert_eq!(pick("driver=rtlsdr,label=Generic RTL2832U OEM :: 00000001"), [0, 1]);
        assert!(soapy_choices(&[], Selector::default()).is_empty());
        assert_eq!(three[1].model(), Some(BlogModel::V4));
        assert_eq!(three[0].model(), None);
    }

    #[test]
    fn no_v4_attached_means_no_verdict() {
        // Whatever this machine has: without a V4 as the chosen dongle,
        // nothing is opened and there is nothing to say.
        if dongles().is_some_and(|d| d.iter().any(|d| d.model().is_some())) {
            return;
        }
        assert_eq!(v4_verdict(0), None);
    }
}
