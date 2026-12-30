//! xng-mini on an ESP32-P4. The board code in `../main` calls
//! [`firmware_start`] once Ethernet and USB are up.
#![cfg(target_os = "espidf")]

mod dongle;

use serde_json::{json, Value};
use std::ffi::{c_char, c_int, CStr, CString};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use xng_mini_sdr::device::{hostname, Device, Platform, Radio};
use xng_mini_sdr::{http, outputs::Outputs};

extern "C" {
    fn board_id(mac: *mut u8);
    fn board_version() -> *const c_char;
    fn board_restart();
    fn board_temperature() -> f32;
    fn board_free_memory() -> u32;
    fn board_save(data: *const u8, len: usize) -> bool;
    fn board_load(data: *mut u8, max: usize) -> usize;
    fn board_random(out: *mut u8, len: usize);
    fn board_read_console(out: *mut u8, max: usize) -> usize;
    fn board_announce(hostname: *const c_char, name: *const c_char);
    fn board_next_thread(core: c_int, priority: c_int, fast_stack: bool);
}

struct Board;

impl Platform for Board {
    fn board(&self) -> String {
        "ESP32-P4".into()
    }
    fn firmware(&self) -> String {
        unsafe { CStr::from_ptr(board_version()) }.to_string_lossy().into_owned()
    }
    fn device_id(&self) -> String {
        let mut mac = [0u8; 6];
        unsafe { board_id(mac.as_mut_ptr()) };
        mac.iter().map(|b| format!("{b:02x}")).collect()
    }
    fn open_radio(&self) -> Result<Box<dyn Radio>, String> {
        dongle::Dongle::open().map(|d| Box::new(d) as Box<dyn Radio>)
    }
    fn random(&self, out: &mut [u8]) {
        unsafe { board_random(out.as_mut_ptr(), out.len()) }
    }
    fn save(&self, stored: &str) -> Result<(), String> {
        match unsafe { board_save(stored.as_ptr(), stored.len()) } {
            true => Ok(()),
            false => Err("The settings could not be stored.".into()),
        }
    }
    fn restart(&self) {
        unsafe { board_restart() }
    }
    fn clock_set(&self) -> bool {
        // It starts at 1970 until a time server answers.
        SystemTime::now().duration_since(UNIX_EPOCH).is_ok_and(|t| t > Duration::from_secs(1_750_000_000))
    }
    fn readings(&self) -> Value {
        let (t, free) = unsafe { (board_temperature(), board_free_memory()) };
        json!({ "temperature_c": (t > -200.0).then_some(t.round()), "memory_free": free })
    }
    fn renamed(&self, name: &str) {
        let host = CString::new(hostname(&self.device_id())).unwrap_or_default();
        let name = CString::new(name.replace('\0', "")).unwrap_or_default();
        unsafe { board_announce(host.as_ptr(), name.as_ptr()) }
    }
    fn about_to_start(&self, thread: &str) {
        // Networking and USB run on core 0 ahead of the decoder. The radio
        // half has core 1 to itself. What serves the network comes ahead of
        // both, as it only needs moments.
        unsafe {
            match thread {
                "radio" => board_next_thread(1, 5, true),
                "decode" => board_next_thread(0, 4, true),
                _ => board_next_thread(-1, 6, false),
            }
        }
    }
}

struct Console;

impl log::Log for Console {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            println!("# {} {}: {}", r.level(), r.target(), r.args());
        }
    }
    fn flush(&self) {}
}

#[no_mangle]
pub extern "C" fn firmware_start() {
    let _ = log::set_logger(&Console).map(|()| log::set_max_level(log::LevelFilter::Info));
    let mut saved = vec![0u8; unsafe { board_load(std::ptr::null_mut(), 0) }];
    let n = unsafe { board_load(saved.as_mut_ptr(), saved.len()) };
    saved.truncate(n);
    let device = Device::new(Arc::new(Board), std::str::from_utf8(&saved).ok().filter(|s| !s.is_empty()));
    device.platform.renamed(&device.name());
    let run = || -> std::io::Result<()> {
        let listener = TcpListener::bind("0.0.0.0:80")?;
        device.start(Outputs::on_ports(15550, 30005))?;
        device.platform.about_to_start("http");
        let d = device.clone();
        std::thread::Builder::new().name("http".into()).stack_size(32 * 1024).spawn(move || http::serve(d, listener))?;
        let d = device.clone();
        std::thread::Builder::new().name("console".into()).stack_size(32 * 1024).spawn(move || {
            http::serve_console(&d, |buf| unsafe { board_read_console(buf.as_mut_ptr(), buf.len()) })
        })?;
        Ok(())
    };
    match run() {
        Ok(()) => log::info!("{} {} ready", device.name(), device.platform.firmware()),
        Err(e) => {
            log::error!("could not start: {e}");
            unsafe { board_restart() }
        }
    }
}
