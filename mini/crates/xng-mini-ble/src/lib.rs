//! Bluetooth LE for xng-mini, on any controller: it listens to
//! advertisements, and it lets an app connect and use the interface in
//! `mini/API.md`. It builds for the host, where `tests/bluetooth.py` runs it
//! against a simulated controller.
//!
//! An app writes the bytes of an HTTP request to one characteristic and gets
//! those of the answer as notifications of another.

#![no_std]

extern crate alloc;

mod tap;

use alloc::{collections::VecDeque, format, string::String, vec::Vec};
use bt_hci::cmd::le::{LeSetExtScanEnable, LeSetExtScanParams};
use bt_hci::controller::ExternalController;
use bt_hci::param::{AddrKind, Duration as Units, FilterDuplicates, PhyParams, ScanningFilterPolicy, ScanningPhy};
use bt_hci_transport::{ReadHciError, Transport};
use core::cell::{Cell, RefCell};
use core::convert::Infallible;
use embassy_futures::select::{select, select3, Either, Either3};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_time::{with_timeout, Duration, Timer};
use tap::Tap;
use trouble_host::prelude::*;
use xng_mini_core::{http, Advert, Bluetooth};

/// In every advertisement, for apps to find boards by.
const SERVICE: Uuid = uuid!("4a799a7a-956c-4356-a502-9ec025244027");
/// The most one write or notification holds; the link may allow less.
const PIECE: usize = 244;
/// Advertisements that wait for [`Radio::take`].
const WAITING: usize = 48;
/// An app that says nothing for this long makes room for another.
const IDLE: Duration = Duration::from_secs(30);
/// Half a request with nothing after it: some of it got lost.
const STUCK: Duration = Duration::from_secs(5);
/// Seldom, to leave the antenna to the receivers; phones still find it in
/// seconds.
const ADVERTISE: Duration = Duration::from_millis(500);
const RETRY: Duration = Duration::from_secs(10);
const LOOK: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scan {
    Off,
    /// All the time.
    Full,
    /// A fifth of the time, because Wi-Fi listens on the same antenna.
    /// Bluetooth gets nothing outside its scan windows and Wi-Fi nothing
    /// inside them. Measured on an ESP32-S3: Wi-Fi keeps about 86% of its
    /// frames, against 2% with the full scan.
    Shared,
}

/// A way to a controller.
pub trait Link: Transport<Error: From<ReadHciError<Infallible>>> {}
impl<T: Transport<Error: From<ReadHciError<Infallible>>>> Link for T {}

/// What the Bluetooth tasks and the rest of the firmware share.
pub struct Radio {
    /// What it should hear.
    pub scan: Cell<Scan>,
    /// Whether apps may connect.
    pub connectable: Cell<bool>,
    scanning: Cell<Scan>,
    /// The last command the controller refused, and with which status.
    refused: Cell<Option<(u16, u8)>>,
    trouble: RefCell<Option<String>>,
    heard: RefCell<(Bluetooth, VecDeque<Advert>)>,
}

impl Default for Radio {
    fn default() -> Self {
        Self {
            scan: Cell::new(Scan::Off),
            connectable: Cell::new(false),
            scanning: Cell::new(Scan::Off),
            refused: Cell::new(None),
            trouble: RefCell::default(),
            heard: RefCell::default(),
        }
    }
}

impl Radio {
    /// The next advertisement heard.
    pub fn take(&self) -> Option<Advert> {
        self.heard.borrow_mut().1.pop_front()
    }

    /// It hears what it should.
    pub fn listening(&self) -> bool {
        self.scanning.get() != Scan::Off && self.scanning.get() == self.scan.get()
    }

    pub fn trouble(&self) -> Option<String> {
        self.trouble.borrow().clone()
    }

    fn failed(&self, mut error: String) {
        if let Some((command, status)) = self.refused.take() {
            error += &format!(" (command {command:#06x}, status {status:#04x})");
        }
        *self.trouble.borrow_mut() = Some(error);
    }

    fn push(&self, packet: &[u8]) {
        let (reports, waiting) = &mut *self.heard.borrow_mut();
        for advert in reports.push(packet) {
            if waiting.len() < WAITING {
                waiting.push_back(advert);
            }
        }
    }
}

#[gatt_server(connections_max = 1, mutex_type = NoopRawMutex)]
struct Server {
    board: BoardService,
}

#[gatt_service(uuid = "4a799a7a-956c-4356-a502-9ec025244027")]
struct BoardService {
    #[characteristic(uuid = "4a799a7b-956c-4356-a502-9ec025244027", write, write_without_response)]
    request: heapless::Vec<u8, PIECE>,
    #[characteristic(uuid = "4a799a7c-956c-4356-a502-9ec025244027", notify)]
    answer: heapless::Vec<u8, PIECE>,
}

/// Run Bluetooth for good; only once. `name` is what the board advertises, at most 29
/// bytes; `answer` gives a request its status, more headers and JSON.
pub async fn run<T: Link>(transport: T, radio: &Radio, name: &str, answer: impl Fn(&http::Request) -> (u16, String, String)) -> ! {
    let config = GapConfig::Peripheral(PeripheralConfig { name, appearance: &appearance::UNKNOWN });
    // Once: its values live in statics.
    let server = Server::new_with_config(config).expect("the table has room");
    loop {
        // Its first step is a reset, which ends whatever went on.
        radio.refused.set(None);
        let error = session(&transport, radio, name, &server, &answer).await;
        radio.scanning.set(Scan::Off);
        radio.failed(error);
        Timer::after(RETRY).await;
    }
}

async fn session<T: Link>(transport: &T, radio: &Radio, name: &str, server: &Server<'_>, answer: &impl Fn(&http::Request) -> (u16, String, String)) -> String {
    // Channels: signalling and attributes.
    let mut resources: HostResources<DefaultPacketPool, 1, 2> = HostResources::new();
    let controller: ExternalController<_, 4> = ExternalController::new(Tap::new(transport, radio));
    let stack = trouble_host::new(controller, &mut resources).build();
    let mut runner = stack.runner();
    let serve = async {
        let mut peripheral = stack.peripheral();
        loop {
            while !radio.connectable.get() {
                Timer::after(LOOK).await;
            }
            if let Err(e) = serve(&mut peripheral, radio, name, server, answer).await {
                // The receiver goes on without it.
                radio.failed(format!("{e:?}"));
                Timer::after(RETRY).await;
            }
        }
    };
    let scan = async {
        loop {
            let want = radio.scan.get();
            if want != radio.scanning.get() {
                if let Err(e) = scan(&stack, want).await {
                    break format!("{e:?}");
                }
                radio.scanning.set(want);
                *radio.trouble.borrow_mut() = None;
            }
            Timer::after(LOOK).await;
        }
    };
    match select3(runner.run(), serve, scan).await {
        Either3::First(r) => format!("{r:?}"),
        Either3::Second(e) | Either3::Third(e) => e,
    }
}

async fn scan<T: Link>(stack: &Stack<'_, ExternalController<Tap<'_, T>, 4>, DefaultPacketPool>, want: Scan) -> Result<(), BleHostError<T::Error>> {
    let enable = |on| LeSetExtScanEnable::new(on, FilterDuplicates::Disabled, Units::from_u16(0), Units::from_u16(0));
    stack.command(enable(false)).await?;
    if want == Scan::Off {
        return Ok(());
    }
    // Passive, on the PHYs drones use. 30 ms on each, 48 * 0.625, once every
    // 60 ms or 300 ms.
    let interval = Units::from_u16(if want == Scan::Full { 96 } else { 480 });
    let phy = || Some(ScanningPhy { active_scan: false, scan_interval: interval, scan_window: Units::from_u16(48) });
    let phys = PhyParams { le_1m_phy: phy(), le_2m_phy: None, le_coded_phy: phy() };
    stack.command(LeSetExtScanParams::new(AddrKind::PUBLIC, ScanningFilterPolicy::BasicUnfiltered, phys)).await?;
    // No duplicate filter: drones update a repeated message.
    stack.command(enable(true)).await
}

/// Wait for one app and answer it until it leaves.
async fn serve<T: Link>(
    peripheral: &mut Peripheral<'_, ExternalController<Tap<'_, T>, 4>, DefaultPacketPool>,
    radio: &Radio,
    name: &str,
    server: &Server<'_>,
    answer: &impl Fn(&http::Request) -> (u16, String, String),
) -> Result<(), BleHostError<T::Error>> {
    let (mut data, mut more) = ([0; 31], [0; 31]);
    let Uuid::Uuid128(service) = SERVICE else { unreachable!() };
    let n = AdStructure::encode_slice(
        &[AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED), AdStructure::CompleteServiceUuids128(&[service])],
        &mut data,
    )?;
    let m = AdStructure::encode_slice(&[AdStructure::CompleteLocalName(name.as_bytes())], &mut more)?;
    let params = AdvertisementParameters { interval_min: ADVERTISE, interval_max: ADVERTISE, tx_power: TxPower::Plus8dBm, ..Default::default() };
    // Plain advertisements by the extended commands: a controller takes one
    // kind of command or the other, and the scan needs these.
    let sets = [AdvertisementSet { params, data: Advertisement::ConnectableScannableUndirected { adv_data: &data[..n], scan_data: &more[..m] }, address: None }];
    let advertiser = peripheral.advertise_ext(&sets, &mut AdvertisementSet::handles(&sets)).await?;
    *radio.trouble.borrow_mut() = None;
    let hidden = async {
        while radio.connectable.get() {
            Timer::after(LOOK).await;
        }
    };
    let Either::First(connection) = select(advertiser.accept(), hidden).await else { return Ok(()) };

    let connection = connection?.with_attribute_server(server)?;
    let (request, notify) = (server.board.request.handle, server.board.answer.clone().to_raw());
    let mut received: Vec<u8> = Vec::new();
    while let Ok(event) = with_timeout(if received.is_empty() { IDLE } else { STUCK }, connection.next()).await {
        let event = match event {
            GattConnectionEvent::Disconnected { .. } => return Ok(()),
            GattConnectionEvent::Gatt { event } => event,
            _ => continue,
        };
        match &event {
            GattEvent::Write(w) if w.handle() == request => w.with_data(|_, data| received.extend_from_slice(data)),
            _ => {}
        }
        // Dealt with here or by the library, it gets its confirmation.
        if let Ok(reply) = event.accept() {
            reply.send().await;
        }
        let (status, extra, body) = match http::parse(&received) {
            Ok(None) => continue,
            Ok(Some(r)) => answer(&r),
            Err(_) => (400, String::new(), r#"{"error":"Bad request."}"#.into()),
        };
        received = Vec::new();
        let mut out = http::head(status, "application/json", &extra, body.len()).into_bytes();
        out.extend(body.as_bytes());
        let piece = PIECE.min(connection.raw().att_mtu() as usize - 3);
        for piece in out.chunks(piece) {
            notify.notify_raw(&connection, piece, false).await?;
        }
        if status == 400 {
            break;
        }
    }
    connection.raw().disconnect();
    // Until it is gone there is no room for the next.
    while !matches!(connection.next().await, GattConnectionEvent::Disconnected { .. }) {}
    Ok(())
}
