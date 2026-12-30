//! Remote ID with the chip's own Wi-Fi radio: receive everything, hop over
//! the channels drones use, keep the frames that carry Remote ID.

use core::cell::RefCell;
use critical_section::Mutex;
use embassy_time::{Duration, Instant};
use esp_hal::peripherals::WIFI;
use esp_println::println;
use esp_radio::wifi::{sniffer::Sniffer, ControllerConfig, CountryInfo, SecondaryChannel, WifiController};
use heapless::Deque;
use xng_mini_core::{remote_id, Hopper, RemoteId, RidLine, Throttle};

const HAS_5GHZ: bool = cfg!(feature = "esp32c5");

struct Heard {
    rid: RemoteId,
    rssi_dbm: i32,
    channel: u8,
}

/// What the Wi-Fi driver's task hands to the main task.
struct Inbox {
    heard: Deque<Heard, 32>,
    frames: u32,
    dropped: u32,
}

static INBOX: Mutex<RefCell<Inbox>> = Mutex::new(RefCell::new(Inbox { heard: Deque::new(), frames: 0, dropped: 0 }));

pub struct Receiver {
    controller: WifiController<'static>,
    _sniffer: Sniffer,
    hopper: Hopper,
    next_hop: Instant,
    throttle: Throttle<64>,
    printed: u32,
    /// Channels the driver refused, counted.
    refused: u32,
    #[cfg(feature = "axs15231b")]
    drones: xng_mini_screen::Drones,
    /// When the last card was made, and the frame count then.
    #[cfg(feature = "axs15231b")]
    counted: (Instant, u32),
}

impl Receiver {
    pub fn new(wifi: WIFI<'static>) -> Self {
        // The country only decides which channels the driver will tune. The
        // default allows none of the 5 GHz ones; every channel of the plan is
        // open in the US. Nothing is ever transmitted.
        let config = ControllerConfig::default().with_country_info(CountryInfo::from(*b"US"));
        let controller = WifiController::new(wifi, config).expect("Wi-Fi start");
        let mut sniffer = controller.sniffer();
        sniffer.set_receive_cb(|packet| {
            let found = remote_id(packet.data);
            critical_section::with(|cs| {
                let mut inbox = INBOX.borrow_ref_mut(cs);
                inbox.frames = inbox.frames.wrapping_add(1);
                for rid in found {
                    let heard = Heard { rid, rssi_dbm: packet.rx_cntl.rssi, channel: packet.rx_cntl.channel as u8 };
                    if inbox.heard.push_back(heard).is_err() {
                        inbox.dropped = inbox.dropped.wrapping_add(1);
                    }
                }
            });
        });
        sniffer.set_promiscuous_mode(true).expect("promiscuous mode");
        Self {
            controller,
            _sniffer: sniffer,
            hopper: Hopper::new(HAS_5GHZ),
            next_hop: Instant::now(),
            throttle: Throttle::default(),
            printed: 0,
            refused: 0,
            #[cfg(feature = "axs15231b")]
            drones: Default::default(),
            #[cfg(feature = "axs15231b")]
            counted: (Instant::now(), 0),
        }
    }

    pub fn poll(&mut self) {
        let now = Instant::now();
        if now >= self.next_hop {
            self.next_hop = now + Duration::from_millis(Hopper::DWELL_MS.into());
            let channel = self.hopper.next_channel();
            if self.controller.set_channel(channel, SecondaryChannel::None).is_err() {
                self.refused = self.refused.wrapping_add(1);
            }
        }
        // At most one line per call: a line can take 28 ms on a UART, frames
        // keep arriving meanwhile, and the SX1262 and the next hop must not
        // wait for a busy band to go quiet.
        while let Some(h) = critical_section::with(|cs| INBOX.borrow_ref_mut(cs).heard.pop_front()) {
            #[cfg(feature = "axs15231b")]
            self.drones.heard(&h.rid, h.rssi_dbm, now.as_millis());
            let key: [&[u8]; 3] = [&h.rid.sender, h.rid.transport.as_str().as_bytes(), &h.rid.messages];
            if self.throttle.allow(&key, now.as_millis()) {
                println!("{}", RidLine { rid: &h.rid, rssi_dbm: h.rssi_dbm, channel: h.channel });
                self.printed = self.printed.wrapping_add(1);
                return;
            }
        }
    }

    /// The card for the screen.
    #[cfg(feature = "axs15231b")]
    pub fn card(&mut self, fanet_packets: Option<u32>) -> xng_display::Card {
        let now = Instant::now();
        let frames = critical_section::with(|cs| INBOX.borrow_ref(cs).frames);
        let (since, before) = core::mem::replace(&mut self.counted, (now, frames));
        let ms = (now - since).as_millis().max(1);
        let wifi_per_second = (frames.wrapping_sub(before) as u64 * 1000 / ms) as u32;
        xng_mini_screen::card(&mut self.drones, &xng_mini_screen::Status { wifi_per_second, fanet_packets }, now.as_millis())
    }

    pub fn status(&self) {
        let (frames, dropped) = critical_section::with(|cs| {
            let inbox = INBOX.borrow_ref(cs);
            (inbox.frames, inbox.dropped)
        });
        println!("# wifi frames={} remote_id={} dropped={} refused_hops={}", frames, self.printed, dropped, self.refused);
    }
}
