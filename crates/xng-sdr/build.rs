
//! Link the native radio libraries when the corresponding features are on.
//! pkg-config emits the search paths and link directives; the fallback covers
//! installs without .pc files (plain `make install` to a standard prefix).

fn link(feature_env: &str, pc_name: &str, lib: &str) {
    if std::env::var_os(feature_env).is_none() {
        return;
    }
    if pkg_config::probe_library(pc_name).is_ok() {
        return;
    }
    for dir in ["/opt/homebrew/lib", "/usr/local/lib"] {
        if std::path::Path::new(dir).is_dir() {
            println!("cargo:rustc-link-search=native={dir}");
        }
    }
    println!("cargo:rustc-link-lib={lib}");
}

/// As [`link`], but taking only the library's directory from pkg-config:
/// uhd.pc also lists the Boost libraries UHD itself was built against, which
/// a program calling UHD's C interface neither needs nor always has.
fn link_alone(feature_env: &str, pc_name: &str, lib: &str) {
    if std::env::var_os(feature_env).is_none() {
        return;
    }
    let dirs = match pkg_config::Config::new().cargo_metadata(false).probe(pc_name) {
        Ok(found) => found.link_paths,
        Err(_) => ["/opt/homebrew/lib", "/usr/local/lib"].iter().map(std::path::PathBuf::from).collect(),
    };
    for dir in dirs.iter().filter(|d| d.is_dir()) {
        println!("cargo:rustc-link-search=native={}", dir.display());
    }
    println!("cargo:rustc-link-lib={lib}");
}

fn main() {
    // Windows: SoapySDR is delay-loaded (see src/soapy_runtime.rs), which
    // needs MSVC's delay-load helper. The /DELAYLOAD switch itself has to
    // come from each program's own build script.
    let target = |k: &str, v: &str| std::env::var(k).is_ok_and(|x| x == v);
    if std::env::var_os("CARGO_FEATURE_SOAPY").is_some()
        && target("CARGO_CFG_TARGET_OS", "windows")
        && target("CARGO_CFG_TARGET_ENV", "msvc")
    {
        println!("cargo:rustc-link-lib=delayimp");
    }
    link("CARGO_FEATURE_AIRSPY", "libairspy", "airspy");
    link("CARGO_FEATURE_AIRSPYHF", "libairspyhf", "airspyhf");
    link("CARGO_FEATURE_HACKRF", "libhackrf", "hackrf");
    // LimeSuiteNG ships the same C API in its own library; it has no .pc
    // file for it, so the fallback paths (or RUSTFLAGS -L) find it.
    if std::env::var_os("CARGO_FEATURE_LIMESDR_NG").is_some() {
        link("CARGO_FEATURE_LIMESDR_NG", "limesuiteng-legacyapi", "limesuiteng-legacyapi");
    } else {
        link("CARGO_FEATURE_LIMESDR", "LimeSuite", "LimeSuite");
    }
    link("CARGO_FEATURE_BLADERF", "libbladeRF", "bladeRF");
    link("CARGO_FEATURE_PLUTO", "libiio", "iio");
    link_alone("CARGO_FEATURE_USRP", "uhd", "uhd");
    link("CARGO_FEATURE_RTLSDR", "librtlsdr", "rtlsdr");
    link("CARGO_FEATURE_FOBOS", "libfobos", "fobos");
}
