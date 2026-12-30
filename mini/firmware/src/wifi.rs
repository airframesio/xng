//! Remote ID with the chip's own Wi-Fi radio: receive everything, hop over
//! the channels drones use, keep the frames that carry Remote ID. On a joined
//! network the radio stays on that network's channel. Optionally also the
//! beacons of drones that say who made them.

use crate::state::State;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};
use critical_section::Mutex;
use embassy_time::{Duration, Instant};
use esp_radio::wifi::{sniffer::Sniffer, SecondaryChannel, WifiController};
use heapless::Deque;
use xng_mini_core::modes::{Radio, WIFI_DRONES};
use xng_mini_core::{maker, remote_id, Found, FrenchLine, Hopper, MakerLine, RidLine, Throttle};

/// How often a drone known by its maker is reported: a beacon is long and comes
/// ten times a second.
const MAKER_MS: u64 = 5_000;
/// Look for them too.
static MAKERS: AtomicBool = AtomicBool::new(false);

struct Heard {
    found: Found,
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
    /// Shared with the task that joins a network, which holds on to it while
    /// it is connecting or connected.
    controller: &'static RefCell<WifiController<'static>>,
    sniffer: Sniffer,
    listening: bool,
    hopper: Hopper,
    next_hop: Instant,
    throttle: Throttle<64>,
    /// When the screen last asked, and the frame count then.
    #[cfg(feature = "axs15231b")]
    counted: (Instant, u32),
}

impl Receiver {
    pub fn new(controller: &'static RefCell<WifiController<'static>>) -> Self {
        let mut sniffer = controller.borrow().sniffer();
        sniffer.set_receive_cb(|packet| {
            let mut found = remote_id(packet.data);
            if found.is_empty() && MAKERS.load(Ordering::Relaxed) {
                found.extend(maker(packet.data));
            }
            critical_section::with(|cs| {
                let mut inbox = INBOX.borrow_ref_mut(cs);
                inbox.frames = inbox.frames.wrapping_add(1);
                for found in found {
                    let heard = Heard { found, rssi_dbm: packet.rx_cntl.rssi, channel: packet.rx_cntl.channel as u8 };
                    if inbox.heard.push_back(heard).is_err() {
                        inbox.dropped = inbox.dropped.wrapping_add(1);
                    }
                }
            });
        });
        Self {
            controller,
            sniffer,
            listening: false,
            hopper: Hopper::new(crate::board::RADIOS.wifi_5ghz),
            next_hop: Instant::now(),
            throttle: Throttle::default(),
            #[cfg(feature = "axs15231b")]
            counted: (Instant::now(), 0),
        }
    }

    pub fn poll(&mut self, state: &State, drones: &mut crate::Drones) {
        let job = state.job(Radio::Wifi);
        let wanted = job.is_some();
        MAKERS.store(job.is_some_and(|t| t.mode.id == WIFI_DRONES), Ordering::Relaxed);
        if wanted != self.listening {
            let trouble = self.sniffer.set_promiscuous_mode(wanted).err();
            self.listening = wanted;
            state.set_trouble(Radio::Wifi, trouble.map(|e| alloc::format!("Wi-Fi does not listen: {e:?}")));
        }
        let now = Instant::now();
        if wanted && now >= self.next_hop {
            self.next_hop = now + Duration::from_millis(Hopper::DWELL_MS.into());
            if let Ok(mut controller) = self.controller.try_borrow_mut() {
                let channel = job.and_then(|t| t.wifi_channel()).unwrap_or_else(|| self.hopper.next_channel());
                // Refused only for channels the country does not have.
                let _ = controller.set_channel(channel, SecondaryChannel::None);
            }
        }
        let (frames, dropped) = critical_section::with(|cs| {
            let inbox = INBOX.borrow_ref(cs);
            (inbox.frames, inbox.dropped)
        });
        state.counters.wifi_frames.set(frames);
        state.counters.wifi_dropped.set(dropped);
        // At most one line per call: a line can take 28 ms on a UART, frames
        // keep arriving meanwhile, and the SX1262 and the next hop must not
        // wait for a busy band to go quiet.
        while let Some(h) = critical_section::with(|cs| INBOX.borrow_ref_mut(cs).heard.pop_front()) {
            if job.is_some_and(|t| self.print(&h, t.mode.id, state, drones, now.as_millis())) {
                return;
            }
        }
    }

    fn print(&mut self, h: &Heard, mode: &'static str, state: &State, drones: &mut crate::Drones, now_ms: u64) -> bool {
        let &Heard { ref found, rssi_dbm, channel } = h;
        match found {
            Found::RemoteId(rid) => {
                drones.heard(rid, rssi_dbm, now_ms);
                let key: [&[u8]; 3] = [&rid.sender, rid.transport.as_str().as_bytes(), &rid.messages];
                let fresh = self.throttle.allow(&key, now_ms);
                if fresh {
                    state.emit(mode, RidLine { rid, rssi_dbm, channel });
                }
                fresh
            }
            Found::France(sender, fields) => {
                let fresh = self.throttle.allow(&[sender, b"france", fields], now_ms);
                if fresh {
                    state.emit(mode, FrenchLine { sender: *sender, fields, rssi_dbm, channel });
                }
                fresh
            }
            Found::Maker(sender, frame) => {
                let fresh = self.throttle.allow_every(MAKER_MS, &[sender, b"maker"], now_ms);
                if fresh {
                    state.emit(mode, MakerLine { sender: *sender, frame, rssi_dbm, channel });
                }
                fresh
            }
        }
    }

    /// Frames per second since the last call; `None` while not listening.
    #[cfg(feature = "axs15231b")]
    pub fn rate(&mut self, state: &State) -> Option<u32> {
        let (now, frames) = (Instant::now(), state.counters.wifi_frames.get());
        let (since, before) = core::mem::replace(&mut self.counted, (now, frames));
        let ms = (now - since).as_millis().max(1);
        self.listening.then(|| (frames.wrapping_sub(before) as u64 * 1000 / ms) as u32)
    }
}
