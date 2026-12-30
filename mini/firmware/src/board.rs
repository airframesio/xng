//! What each board is and how its radios are wired.

#[cfg(not(any(
    feature = "board-esp32-c5-devkitc-1",
    feature = "board-esp32-s3-devkitc-1",
    feature = "board-lilygo-t-display-s3-long",
    feature = "board-heltec-wifi-lora-32-v3",
    feature = "board-esp32-p4-function-ev",
)))]
compile_error!("choose a board: build with one `board-*` feature, or use mini/build.sh");

pub const NAME: &str = if cfg!(feature = "board-esp32-c5-devkitc-1") {
    "ESP32-C5-DevKitC-1"
} else if cfg!(feature = "board-esp32-s3-devkitc-1") {
    "ESP32-S3-DevKitC-1"
} else if cfg!(feature = "board-lilygo-t-display-s3-long") {
    "LilyGo T-Display S3 Long"
} else if cfg!(feature = "board-heltec-wifi-lora-32-v3") {
    "Heltec WiFi LoRa 32 V3"
} else {
    "ESP32-P4-Function-EV-Board"
};

/// Its image in `mini/images.json`, which is how it knows an update for it.
pub const IMAGE: &str = if cfg!(feature = "board-esp32-c5-devkitc-1") {
    "esp32-c5-devkitc-1"
} else if cfg!(feature = "board-esp32-s3-devkitc-1") {
    "esp32-s3-devkitc-1"
} else if cfg!(feature = "board-lilygo-t-display-s3-long") {
    "lilygo-t-display-s3-long"
} else if cfg!(feature = "board-heltec-wifi-lora-32-v3") {
    "heltec-wifi-lora-32-v3"
} else {
    "esp32-p4-function-ev"
};

/// What it has.
pub const RADIOS: xng_mini_core::Radios = xng_mini_core::Radios {
    wifi: cfg!(feature = "wifi"),
    wifi_5ghz: cfg!(feature = "esp32c5"),
    bluetooth: cfg!(feature = "wifi"),
    sx1262: cfg!(feature = "sx1262"),
    screen: cfg!(feature = "axs15231b"),
};

/// Where commands arrive: the chip's own USB port, and the UART the boot
/// loader talks on, which a USB bridge may be wired to.
macro_rules! console {
    ($p:ident) => {{
        #[cfg(feature = "esp32c5")]
        let (dm, dp, rx) = ($p.GPIO13, $p.GPIO14, $p.GPIO12);
        #[cfg(feature = "esp32s3")]
        let (dm, dp, rx) = ($p.GPIO19, $p.GPIO20, $p.GPIO44);
        #[cfg(feature = "esp32p4")]
        let (dm, dp, rx) = ($p.GPIO24, $p.GPIO25, $p.GPIO38);
        crate::console::Console::new($p.USB_DEVICE, dp, dm, $p.UART0, rx)
    }};
}
pub(crate) use console;

/// The BOOT button, low while pressed.
#[cfg(feature = "wifi")]
macro_rules! button {
    ($p:ident) => {{
        use esp_hal::gpio::{Input, InputConfig, Pull};
        #[cfg(feature = "esp32c5")]
        let pin = $p.GPIO28;
        #[cfg(feature = "esp32s3")]
        let pin = $p.GPIO0;
        Input::new(pin, InputConfig::default().with_pull(Pull::Up))
    }};
}
#[cfg(feature = "wifi")]
pub(crate) use button;

#[cfg(feature = "sx1262")]
mod wiring {
    use embedded_hal_bus::spi::ExclusiveDevice;
    use esp_hal::gpio::{Input, Output};
    use esp_hal::{delay::Delay, spi::master::Spi, Blocking};

    type Bus = ExclusiveDevice<Spi<'static, Blocking>, Output<'static>, Delay>;
    pub type Sx1262 = xng_mini_sx1262::Sx1262<Bus, Output<'static>, Input<'static>, Delay>;

    /// Build the driver from a SPI peripheral and pins.
    macro_rules! wire {
        ($spi:expr, sck: $sck:expr, mosi: $mosi:expr, miso: $miso:expr, nss: $nss:expr, reset: $reset:expr, busy: $busy:expr) => {{
            use esp_hal::gpio::{Input, InputConfig, Level, Output, OutputConfig};
            use esp_hal::{delay::Delay, spi::master, time::Rate};
            // The radio takes up to 16 MHz; 2 MHz is plenty and kind to
            // jumper wires. SPI mode 0 is the default.
            let bus = master::Spi::new($spi, master::Config::default().with_frequency(Rate::from_mhz(2)))
                .expect("SPI")
                .with_sck($sck)
                .with_mosi($mosi)
                .with_miso($miso);
            let output = |pin: esp_hal::gpio::AnyPin<'static>| Output::new(pin, Level::High, OutputConfig::default());
            let device = embedded_hal_bus::spi::ExclusiveDevice::new(bus, output($nss.into()), Delay::new()).expect("NSS");
            let busy = Input::new($busy, InputConfig::default());
            xng_mini_sx1262::Sx1262::new(device, output($reset.into()), busy, Delay::new())
        }};
    }
    pub(crate) use wire;
}
#[cfg(feature = "sx1262")]
pub use wiring::Sx1262;
#[cfg(feature = "sx1262")]
pub(crate) use wiring::wire;

/// The on-board radio.
#[cfg(feature = "board-heltec-wifi-lora-32-v3")]
macro_rules! sx1262 {
    ($p:ident) => {
        crate::board::wire!($p.SPI2, sck: $p.GPIO9, mosi: $p.GPIO10, miso: $p.GPIO11, nss: $p.GPIO8, reset: $p.GPIO12, busy: $p.GPIO13)
    };
}
/// A module on the 30-pin header; the wiring is ours and is given in
/// mini/README.md. GPIO4 to 9 go nowhere else on the board, with or without
/// the SD slot. The screen has GPIO12 to 14, 16 to 18 and 21, its backlight
/// GPIO1, the touch panel GPIO10, 11 and 15.
#[cfg(feature = "board-lilygo-t-display-s3-long")]
macro_rules! sx1262 {
    ($p:ident) => {
        crate::board::wire!($p.SPI3, sck: $p.GPIO9, mosi: $p.GPIO8, miso: $p.GPIO7, nss: $p.GPIO6, reset: $p.GPIO5, busy: $p.GPIO4)
    };
}
/// The board's own screen.
#[cfg(feature = "board-lilygo-t-display-s3-long")]
macro_rules! screen {
    ($p:ident) => {{
        use esp_hal::gpio::{Level, Output, OutputConfig};
        use esp_hal::{spi::master, time::Rate};
        let bus = master::Spi::new($p.SPI2, master::Config::default().with_frequency(Rate::from_mhz(32)))
            .expect("SPI")
            .with_sck($p.GPIO17)
            .with_sio0($p.GPIO13)
            .with_sio1($p.GPIO18)
            .with_sio2($p.GPIO21)
            .with_sio3($p.GPIO14);
        crate::screen::Pins {
            bus,
            select: Output::new($p.GPIO12, Level::High, OutputConfig::default()),
            reset: Output::new($p.GPIO16, Level::High, OutputConfig::default()),
            backlight: Output::new($p.GPIO1, Level::Low, OutputConfig::default()),
        }
    }};
}
#[cfg(feature = "axs15231b")]
pub(crate) use screen;

/// A module on header J1; the wiring is ours and is given in mini/README.md.
#[cfg(feature = "board-esp32-p4-function-ev")]
macro_rules! sx1262 {
    ($p:ident) => {
        crate::board::wire!($p.SPI2, sck: $p.GPIO20, mosi: $p.GPIO21, miso: $p.GPIO22, nss: $p.GPIO23, reset: $p.GPIO32, busy: $p.GPIO33)
    };
}
#[cfg(feature = "sx1262")]
pub(crate) use sx1262;
