//! The status screen: an AXS15231B panel on four data lines.
//!
//! The panel is written from its first row on, so every change sends a whole
//! picture. It goes out one strip per poll, about a millisecond each, to keep
//! the radios served.

use embassy_time::{Duration, Instant};
use esp_hal::delay::Delay;
use esp_hal::gpio::Output;
use esp_hal::spi::master::{Address, Command, DataMode, Spi};
use esp_hal::Blocking;
use esp_println::println;
use xng_mini_screen::{Picture, Strip};

const PANEL: (u16, u16) = (180, 640);
const ROWS: u16 = 16;
/// How often the card is looked at again.
const REFRESH: Duration = Duration::from_secs(1);

pub struct Pins {
    pub bus: Spi<'static, Blocking>,
    pub select: Output<'static>,
    pub reset: Output<'static>,
    pub backlight: Output<'static>,
}

pub struct Screen {
    pins: Pins,
    strip: [u8; PANEL.0 as usize * 2 * ROWS as usize],
    shown: Option<Picture>,
    /// Next row to send; `None` between pictures.
    row: Option<u16>,
    next: Instant,
    /// The last picture did not all arrive, so it is sent again.
    torn: bool,
    /// An error was reported; the next ones are not.
    failed: bool,
}

impl Screen {
    pub fn new(mut pins: Pins) -> Self {
        let delay = Delay::new();
        pins.reset.set_low();
        delay.delay_millis(130);
        pins.reset.set_high();
        delay.delay_millis(300);
        let mut screen = Self {
            pins,
            strip: [0; PANEL.0 as usize * 2 * ROWS as usize],
            shown: None,
            row: None,
            next: Instant::now(),
            torn: false,
            failed: false,
        };
        // Display off, sleep in, sleep out, display on. The panel keeps the
        // rest of its settings itself. Sleep in has no parameters by the
        // datasheet, but LilyGo's driver sends 32 zero bytes with it and does
        // not wait. Tried on the board: with a plain sleep in and a wait of
        // 20 ms, the panel stays blank.
        for (command, data, wait_ms) in
            [(0x28, &[][..], 20), (0x10, &[0; 32], 0), (0x11, &[], 200), (0x29, &[], 0)]
        {
            screen.command(command, data);
            delay.delay_millis(wait_ms);
        }
        screen
    }

    /// `picture` is asked for once a second, for the time to show it.
    pub fn poll(&mut self, picture: impl FnOnce() -> Picture) {
        if self.row.is_none() {
            if Instant::now() < self.next {
                return;
            }
            self.next = Instant::now() + REFRESH;
            let picture = picture();
            if self.shown.as_ref() == Some(&picture) && !self.torn {
                return;
            }
            self.shown = Some(picture);
            self.torn = false;
            self.command(0x2A, &span(PANEL.0));
            self.command(0x2B, &span(PANEL.1));
        }
        let (Some(picture), row) = (&self.shown, self.row.unwrap_or(0)) else { return };
        picture.draw(&mut Strip { panel: PANEL, row, bytes: &mut self.strip });
        // The first strip carries the command to write pixels; the others
        // continue it, with the panel still selected.
        let (command, address) = if row == 0 {
            self.pins.select.set_low();
            (Command::_8Bit(0x32, DataMode::Single), Address::_24Bit(0x2C00, DataMode::Single))
        } else {
            (Command::None, Address::None)
        };
        let sent = self.pins.bus.half_duplex_write(DataMode::Quad, command, address, 0, &self.strip);
        self.check(sent);
        self.row = Some(row + ROWS).filter(|r| *r < PANEL.1);
        if self.row.is_none() {
            self.pins.select.set_high();
            self.pins.backlight.set_high();
        }
    }

    fn command(&mut self, command: u8, data: &[u8]) {
        self.pins.select.set_low();
        let sent = self.pins.bus.half_duplex_write(
            DataMode::Single,
            Command::_8Bit(0x02, DataMode::Single),
            Address::_24Bit((command as u32) << 8, DataMode::Single),
            0,
            data,
        );
        self.pins.select.set_high();
        self.check(sent);
    }

    fn check(&mut self, sent: Result<(), esp_hal::spi::Error>) {
        if let Err(e) = sent {
            self.torn = true;
            if !self.failed {
                self.failed = true;
                println!("# screen error: {:?}", e);
            }
        }
    }
}

/// The parameters of a column or row range from 0.
fn span(length: u16) -> [u8; 4] {
    let [high, low] = (length - 1).to_be_bytes();
    [0, 0, high, low]
}
