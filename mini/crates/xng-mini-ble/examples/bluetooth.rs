//! The simulated board on Bluetooth, through a controller behind a TCP port
//! that speaks HCI: a simulated one, or a real one that Bumble puts there.
//! `mini/tests/bluetooth.py` runs it.
//!
//! ```text
//! cargo run -p xng-mini-ble --example bluetooth -- 127.0.0.1:9000
//! ```

#[path = "../../xng-mini-core/examples/simulated/mod.rs"]
mod simulated;

use bt_hci_transport::{PacketKind, PacketToController, PacketToHost, ReadHciError, Transport, WithIndicator};
use embassy_time::Timer;
use embedded_io::{Error, ErrorKind, ErrorType};
use std::cell::RefCell;
use std::io::{ErrorKind as Io, Read as _, Write as _};
use std::net::TcpStream;
use xng_mini_ble::{run, Radio, Scan};
use xng_mini_core::api::Via;

struct Tcp(TcpStream);

#[derive(Debug)]
struct Lost;

impl core::fmt::Display for Lost {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(f, "the controller is gone")
    }
}
impl core::error::Error for Lost {}
impl Error for Lost {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}
impl<E: Error> From<ReadHciError<E>> for Lost {
    fn from(_: ReadHciError<E>) -> Self {
        Lost
    }
}
impl ErrorType for Tcp {
    type Error = Lost;
}
impl ErrorType for &Tcp {
    type Error = Lost;
}

impl embedded_io_async::Read for &Tcp {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Lost> {
        loop {
            match (&self.0).read(buf) {
                Ok(0) => std::process::exit(0),
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == Io::WouldBlock => Timer::after_micros(200).await,
                Err(_) => return Err(Lost),
            }
        }
    }
}

impl Transport for Tcp {
    async fn read<'a, P: PacketToHost<'a>>(&self, rx: &'a mut [u8]) -> Result<P, Lost> {
        let mut from = self;
        let kind = PacketKind::read_async(&mut from).await?;
        Ok(P::read_hci_async(kind, &mut from, rx).await?)
    }

    async fn write<P: PacketToController>(&self, tx: &P) -> Result<(), Lost> {
        let mut packet = [0; 300];
        let mut space = &mut packet[..];
        // The way esp-radio does it.
        WithIndicator::new(tx).write_hci_async(&mut space).await.map_err(|_| Lost)?;
        let n = 300 - space.len();
        (&self.0).write_all(&packet[..n]).map_err(|_| Lost)
    }
}

#[embassy_executor::main]
async fn main(_spawner: embassy_executor::Spawner) {
    let port = std::env::args().nth(1).expect("the controller's address");
    let stream = TcpStream::connect(port).expect("the controller");
    stream.set_nonblocking(true).expect("non-blocking");
    let radio = Radio::default();
    radio.scan.set(Scan::Shared);
    radio.connectable.set(true);
    let board = RefCell::new(simulated::Simulated::new(None));
    let bluetooth = run(Tcp(stream), &radio, "airframes-8ad404", |r| {
        let reply = board.borrow_mut().answer(Via::Bluetooth, r.method, r.path, r.authorization, r.body);
        (reply.status, reply.proof, reply.body.to_string())
    });
    let hear = async {
        loop {
            while let Some(a) = radio.take() {
                println!("heard {:02x?} {}", a.sender, a.data.len());
            }
            if let Some(t) = radio.trouble() {
                println!("trouble {t}");
            }
            Timer::after_millis(100).await;
        }
    };
    embassy_futures::join::join(bluetooth, hear).await;
}
