//! Windows: link SoapySDR delay-loaded, so `xng.exe` starts on a machine
//! without PothosSDR and only needs it once an SDR is used
//! (`xng_sdr::soapy_runtime` loads it, or says what to install).
//!
//! macOS: put an Info.plist into `xng`, which says why it uses Bluetooth
//! (`--display`). macOS ends a program that does not say so.

fn main() {
    let target = |k: &str, v: &str| std::env::var(k).is_ok_and(|x| x == v);
    if std::env::var_os("CARGO_FEATURE_SOAPY").is_some()
        && target("CARGO_CFG_TARGET_OS", "windows")
        && target("CARGO_CFG_TARGET_ENV", "msvc")
    {
        println!("cargo:rustc-link-arg=/DELAYLOAD:SoapySDR.dll");
    }
    if target("CARGO_CFG_TARGET_OS", "macos") {
        let plist = format!("{}/packaging/macos/Info.plist", std::env::var("CARGO_MANIFEST_DIR").unwrap());
        println!("cargo:rerun-if-changed={plist}");
        println!("cargo:rustc-link-arg-bins=-Wl,-sectcreate,__TEXT,__info_plist,{plist}");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
