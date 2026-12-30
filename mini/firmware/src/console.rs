//! Commands over the serial port: a line in, a line out. See `mini/API.md`.

use alloc::vec::Vec;
use esp_hal::peripherals::{UART0, USB_DEVICE};
use esp_hal::uart::{self, UartRx};
use esp_hal::usb::usb_serial_jtag::{self as usb, UsbSerialJtag, UsbSerialJtagPin, UsbSerialJtagRx};
use esp_hal::Blocking;
use esp_println::println;

use crate::state::State;

const LONGEST: usize = xng_mini_core::http::MAX_REQUEST;

pub struct Console {
    usb: Option<UsbSerialJtagRx<'static, Blocking>>,
    uart: Option<UartRx<'static, Blocking>>,
    /// Each port's line so far.
    lines: [Line; 2],
}

#[derive(Default)]
struct Line {
    bytes: Vec<u8>,
    /// It is too long: ignored up to its end.
    skip: bool,
}

impl Console {
    pub fn new(
        usb: USB_DEVICE<'static>,
        dp: impl UsbSerialJtagPin + 'static,
        dm: impl UsbSerialJtagPin + 'static,
        uart: UART0<'static>,
        rx: impl esp_hal::gpio::interconnect::PeripheralInput<'static>,
    ) -> Self {
        // Without one of them the board still receives and prints.
        let usb = UsbSerialJtag::new(usb, dp, dm, usb::Config::default()).map(|u| u.split().0);
        let uart = UartRx::new(uart, uart::Config::default()).map(|u| u.with_rx(rx));
        if usb.is_err() || uart.is_err() {
            println!("# console: {:?} {:?}", usb.as_ref().err(), uart.as_ref().err());
        }
        Self { usb: usb.ok(), uart: uart.ok(), lines: Default::default() }
    }

    pub fn poll(&mut self, state: &State) {
        let mut buf = [0; 64];
        for port in 0..2 {
            loop {
                let n = match port {
                    0 => self.usb.as_mut().and_then(|u| u.read_buffered(&mut buf).ok()),
                    _ => self.uart.as_mut().and_then(|u| u.read_buffered(&mut buf).ok()),
                };
                let Some(n) = n.filter(|n| *n > 0) else { break };
                for b in &buf[..n] {
                    if let Some(answer) = self.lines[port].push(*b).and_then(|l| state.answer_line(&l)) {
                        println!("{}", answer);
                    }
                }
            }
        }
    }
}

impl Line {
    fn push(&mut self, b: u8) -> Option<alloc::string::String> {
        if b != b'\n' && b != b'\r' {
            self.skip |= self.bytes.len() == LONGEST;
            if !self.skip {
                self.bytes.push(b);
            }
            return None;
        }
        let line = core::mem::take(&mut self.bytes);
        let whole = !core::mem::take(&mut self.skip);
        alloc::string::String::from_utf8(line).ok().filter(|l| whole && !l.is_empty())
    }
}
