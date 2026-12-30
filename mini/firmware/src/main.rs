//! xng-mini: receives drone Remote ID (Wi-Fi beacon and NAN) with the chip's
//! own radio, and FANET with an SX1262, and prints one line per frame for
//! `xng extern --format mini`. See `mini/README.md`.
//!
//! The boards differ only in `board.rs`; `wifi.rs` and `lora.rs` are compiled
//! in for boards that have those radios.

#![no_std]
#![no_main]

extern crate alloc;

mod board;
#[cfg(feature = "sx1262")]
mod lora;
#[cfg(feature = "axs15231b")]
mod screen;
#[cfg(feature = "wifi")]
mod wifi;

use embassy_time::{Duration, Instant, Timer};
use esp_backtrace as _;
use esp_hal::timer::timg::TimerGroup;
use esp_println::println;

esp_bootloader_esp_idf::esp_app_desc!();

/// How often to look for received frames. The SX1262 holds one packet, and
/// the shortest FANET packet takes longer than this on the air.
const POLL: Duration = Duration::from_millis(5);
const STATUS_PERIOD: Duration = Duration::from_secs(60);

#[esp_hal::main]
async fn main(_spawner: embassy_executor::Spawner) {
    let p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(esp_hal::clock::CpuClock::max()));
    esp_alloc::heap_allocator!(size: 128 * 1024);
    esp_rtos::start(TimerGroup::new(p.TIMG0).timer0);

    println!("# xng-mini {} {}", env!("CARGO_PKG_VERSION"), board::NAME);

    #[cfg(feature = "wifi")]
    let mut wifi = wifi::Receiver::new(p.WIFI);
    #[cfg(feature = "sx1262")]
    let mut lora = lora::Receiver::new(board::sx1262!(p));

    #[cfg(feature = "axs15231b")]
    let mut screen = screen::Screen::new(board::screen!(p));

    let mut next_status = Instant::now() + STATUS_PERIOD;
    loop {
        #[cfg(feature = "wifi")]
        wifi.poll();
        #[cfg(feature = "sx1262")]
        lora.poll();
        #[cfg(feature = "axs15231b")]
        screen.poll(|| wifi.card(lora.packets()));
        if Instant::now() >= next_status {
            next_status += STATUS_PERIOD;
            println!("# up {} s", Instant::now().as_secs());
            #[cfg(feature = "wifi")]
            wifi.status();
            #[cfg(feature = "sx1262")]
            lora.status();
        }
        Timer::after(POLL).await;
    }
}

/// After a panic has been printed: start over. A receiver on a roof has
/// nobody to press its reset button.
#[unsafe(no_mangle)]
extern "Rust" fn custom_halt() -> ! {
    esp_hal::delay::Delay::new().delay_millis(1000);
    esp_hal::system::software_reset()
}
