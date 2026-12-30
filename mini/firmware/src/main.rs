//! xng-mini: receives drone Remote ID with the chip's own Wi-Fi and Bluetooth
//! radio, and FANET, ADS-L, Meshtastic or MeshCore with an SX1262, and prints
//! one line per frame for `xng extern --format mini`. See `mini/README.md`;
//! how it is set up and managed is in `mini/API.md`.
//!
//! The boards differ only in `board.rs`; the modules for the radios are
//! compiled in for boards that have them.

#![no_std]
#![no_main]

extern crate alloc;

#[cfg(feature = "wifi")]
mod ble;
mod board;
mod console;
#[cfg(feature = "sx1262")]
mod lora;
#[cfg(feature = "wifi")]
mod net;
#[cfg(feature = "axs15231b")]
mod screen;
mod state;
mod store;
#[cfg(feature = "wifi")]
mod wifi;

use alloc::boxed::Box;
use embassy_time::{Duration, Instant, Timer};
use esp_backtrace as _;
use esp_hal::timer::timg::TimerGroup;
use esp_println::println;
use state::State;
use xng_mini_core::api::{Api, Info, Start};
#[cfg(feature = "wifi")]
use xng_mini_core::join::{Join, Why};

#[cfg(feature = "axs15231b")]
use xng_mini_screen::Drones;
/// Without a screen nobody asks which drones are around.
#[cfg(all(feature = "wifi", not(feature = "axs15231b")))]
#[derive(Default)]
pub struct Drones;
#[cfg(all(feature = "wifi", not(feature = "axs15231b")))]
impl Drones {
    fn heard(&mut self, _: &xng_mini_core::RemoteId, _: i32, _: u64) {}
}

// An update is known by the image name in it.
esp_bootloader_esp_idf::esp_app_desc!(
    env!("CARGO_PKG_VERSION"),
    board::IMAGE,
    esp_bootloader_esp_idf::BUILD_TIME,
    esp_bootloader_esp_idf::BUILD_DATE,
    esp_bootloader_esp_idf::ESP_IDF_COMPATIBLE_VERSION,
    esp_bootloader_esp_idf::MMU_PAGE_SIZE,
    0,
    u16::MAX,
    esp_bootloader_esp_idf::SECURE_VERSION
);

/// How often to look for received frames. The SX1262 holds one packet, and
/// the shortest FANET packet takes longer than this on the air.
const POLL: Duration = Duration::from_millis(5);
const STATUS_PERIOD: Duration = Duration::from_secs(60);
/// Setup ends by itself when nobody uses it, so a bumped button does not
/// silence a receiver.
#[cfg(feature = "wifi")]
const SETUP_IDLE: Duration = Duration::from_secs(600);
/// How long to hold the button to start or leave setup.
#[cfg(feature = "wifi")]
const HOLD: Duration = Duration::from_secs(3);

/// How long the first try to join may take when it neither works nor fails, as
/// with a network that keeps dropping the board. Two attempts and the wait for
/// an address take up to 80 seconds.
#[cfg(feature = "wifi")]
const TRY_SECONDS: u64 = 120;
/// New firmware works when it has run this long, and has joined the network
/// if the one before had.
const TRIAL_SECONDS: u64 = 20;
/// Otherwise the one before comes back after this long.
const TRIAL_LIMIT_SECONDS: u64 = 180;
/// On the network this shortly before the restart, so the new firmware has to get
/// back on it. Not longer: an update over Bluetooth may be for want of a network.
#[cfg(feature = "wifi")]
const REJOIN: Duration = Duration::from_secs(300);

#[esp_hal::main]
async fn main(spawner: embassy_executor::Spawner) {
    let p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(esp_hal::clock::CpuClock::max()));
    esp_alloc::heap_allocator!(size: MEMORY);
    // Memory the boot loader is done with.
    #[cfg(feature = "wifi")]
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 64 * 1024);

    println!("# {} {} {}", xng_mini_core::api::product(board::RADIOS).1, env!("CARGO_PKG_VERSION"), board::NAME);

    // First of all: going back from firmware that crashes further on depends
    // on this.
    let flash = esp_hal::flash::Flash::new(p.FLASH, Default::default()).expect("flash");
    #[allow(unused_mut)]
    let (mut store, mut settings) = store::Store::open(flash);
    // Should it hang, this restarts it, and the start after that goes back.
    let mut watchdog = esp_hal::rtc_cntl::Rtc::new(p.RTC_TIMER).rwdt;
    if store.on_trial() {
        println!("# new firmware, on trial");
        use esp_hal::rtc_cntl::{RwdtStage, RwdtStageAction};
        watchdog.set_timeout(RwdtStage::Stage0, esp_hal::time::Duration::from_secs(TRIAL_LIMIT_SECONDS + 20));
        watchdog.set_stage_action(RwdtStage::Stage0, RwdtStageAction::ResetSystem);
        watchdog.enable();
    }
    esp_rtos::start(TimerGroup::new(p.TIMG0).timer0);
    #[cfg(feature = "wifi")]
    if settings.key.is_empty() {
        let mut random = [0; 12];
        let source = esp_hal::rng::TrngSource::new(p.RNG, p.ADC1);
        esp_hal::rng::Trng::try_new().expect("its source is on").read(&mut random);
        drop(source);
        settings.key = xng_mini_core::auth::new_key(random);
        store.save(&settings);
    }
    let next = boot::take();
    let start = if matches!(next, boot::Next::Setup(_)) { Start::Setup } else { Start::Normal };
    let mode = match start {
        Start::Setup => "setup",
        Start::Normal if board::RADIOS.wifi && settings.wifi.join => "network",
        Start::Normal => "listen",
    };
    let id = esp_hal::efuse::base_mac_address().as_bytes().iter().map(|b| alloc::format!("{b:02x}")).collect();
    let info = Info { version: env!("CARGO_PKG_VERSION"), board: board::NAME, image: board::IMAGE, id, radios: board::RADIOS, mode };
    let state: &'static State = Box::leak(Box::new(State::new(Api::new(info, settings), store)));

    let mut console = board::console!(p);
    #[cfg(feature = "wifi")]
    let mut button = Button { pin: board::button!(p), since: None };
    #[cfg(feature = "wifi")]
    let controller = {
        use esp_radio::wifi::{ControllerConfig, CountryInfo, WifiController};
        // The country decides which channels the driver will tune. The default
        // allows none of the 5 GHz ones; every channel of the hop plan is open
        // in the US. Listening transmits nothing; a joined network's own
        // country wins over this one.
        let config = ControllerConfig::default().with_country_info(CountryInfo::from(*b"US"));
        let controller = WifiController::new(p.WIFI, config).expect("Wi-Fi start");
        &*Box::leak(Box::new(core::cell::RefCell::new(controller)))
    };
    #[cfg(feature = "wifi")]
    {
        let opened = match mode {
            "setup" => {
                if let boot::Next::Setup(Some(why)) = next {
                    state.join.set(Join::Failed(why));
                }
                net::open_setup(spawner, state, controller).await
            }
            "network" => net::join(spawner, state, controller),
            _ => net::search_on_request(controller, state).map(|t| spawner.spawn(t)).map_err(|_| "searching".into()),
        };
        if let Err(e) = opened {
            println!("# network: {}", e);
        }
    }
    #[cfg(not(feature = "wifi"))]
    let _ = spawner;
    // During setup the radio serves the setup network, so it does not listen.
    #[cfg(feature = "wifi")]
    let mut chip = (start == Start::Normal).then(|| (wifi::Receiver::new(controller), ble::Receiver::new(p.BT, spawner)));
    #[cfg(feature = "wifi")]
    let mut drones = Drones::default();
    #[cfg(feature = "sx1262")]
    let mut lora = lora::Receiver::new(board::sx1262!(p));
    #[cfg(feature = "axs15231b")]
    let mut screen = screen::Screen::new(board::screen!(p));
    #[cfg(feature = "axs15231b")]
    let logo_until = Instant::now() + Duration::from_secs(state.api.borrow().settings().screen.logo_seconds.into());

    #[cfg(feature = "wifi")]
    let mut trying = next == boot::Next::Try && mode == "network";
    #[cfg(feature = "wifi")]
    // With which settings: others may be for no network, or one not yet tried.
    let mut last_joined = None;
    let mut next_confirm = TRIAL_SECONDS;
    let mut next_status = Instant::now() + STATUS_PERIOD;
    loop {
        console.poll(state);
        #[cfg(feature = "wifi")]
        if let Some((wifi, ble)) = &mut chip {
            wifi.poll(state, &mut drones);
            ble.poll(state, &mut drones);
        }
        #[cfg(feature = "sx1262")]
        lora.poll(state);
        #[cfg(feature = "axs15231b")]
        screen.poll(|| match &mut chip {
            _ if Instant::now() < logo_until => xng_mini_screen::Picture::Logo,
            Some((wifi, _)) => {
                let status = xng_mini_screen::Status {
                    wifi_per_second: wifi.rate(state),
                    packets: lora.packets(state),
                    address: state.address.get(),
                };
                xng_mini_screen::card(&mut drones, &status, Instant::now().as_millis()).into()
            }
            None => {
                let api = state.api.borrow();
                xng_mini_screen::Picture::setup(&api.info.hostname(), &api.settings().key)
            }
        });
        state.check_update();
        #[cfg(feature = "wifi")]
        if state.join.get() == Join::Joined {
            last_joined = Some((Instant::now(), state.settings_number.get()));
        }
        if state.on_trial() {
            let up = Instant::now().as_secs();
            #[cfg(feature = "wifi")]
            let works = next != boot::Next::Updated || state.join.get() == Join::Joined;
            #[cfg(not(feature = "wifi"))]
            let works = true;
            if works && up >= next_confirm && up < TRIAL_LIMIT_SECONDS {
                next_confirm = up + TRIAL_SECONDS;
                if state.confirm() {
                    watchdog.disable();
                    println!("# the new firmware works");
                }
            } else if up >= TRIAL_LIMIT_SECONDS {
                println!("# the new firmware does not reach the network, or cannot be kept");
                boot::restart(boot::Next::Normal);
            }
        }
        if let Some(to) = state.restart_due() {
            #[cfg(feature = "wifi")]
            if state.updated() && last_joined.is_some_and(|(at, settings)| at.elapsed() < REJOIN && settings == state.settings_number.get()) {
                boot::restart(boot::Next::Updated);
            }
            // Set up over the air: whoever did it cannot see whether the
            // board joins, unless its own network comes back when it does not.
            #[cfg(feature = "wifi")]
            if start == Start::Setup && to == Start::Normal && state.api.borrow().settings().wifi.join {
                boot::restart(boot::Next::Try);
            }
            boot::restart(to.into());
        }
        #[cfg(feature = "wifi")]
        if trying {
            match state.join.get() {
                Join::Joined => trying = false,
                Join::Failed(why) => boot::restart(boot::Next::Setup(Some(why))),
                _ if Instant::now().as_secs() > TRY_SECONDS => boot::restart(boot::Next::Setup(Some(Why::Other))),
                _ => {}
            }
        }
        #[cfg(feature = "wifi")]
        {
            let other = if start == Start::Setup { Start::Normal } else { Start::Setup };
            if button.held() {
                boot::restart(other.into());
            }
            if start == Start::Setup && state.used.get().elapsed() > SETUP_IDLE {
                println!("# setup: nobody came, listening again");
                boot::restart(boot::Next::Normal);
            }
        }
        if Instant::now() >= next_status {
            next_status += STATUS_PERIOD;
            if let Some(status) = state.answer_line("GET /api/v1/status") {
                println!("# up {} s {}", Instant::now().as_secs(), status.trim_start_matches("@ 200 "));
            }
        }
        Timer::after(POLL).await;
    }
}

/// The Wi-Fi driver, Bluetooth and the network take most of it.
const MEMORY: usize = if cfg!(feature = "wifi") { 144 * 1024 } else { 64 * 1024 };

#[cfg(feature = "wifi")]
struct Button {
    pin: esp_hal::gpio::Input<'static>,
    since: Option<Instant>,
}

#[cfg(feature = "wifi")]
impl Button {
    /// It has been down for [`HOLD`]. Not when it was down from the start: a
    /// stuck button must not restart the board over and over.
    fn held(&mut self) -> bool {
        if self.pin.is_high() {
            self.since = Some(Instant::MAX);
        } else if self.since == Some(Instant::MAX) {
            self.since = Some(Instant::now());
        }
        self.since.is_some_and(|t| t != Instant::MAX && t.elapsed() >= HOLD)
    }
}

/// What to do after a restart, kept in memory that survives one. After a
/// loss of power the board listens.
mod boot {
    use super::Start;
    use xng_mini_core::join::Why;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Next {
        Normal,
        /// Join the network just set up; when that fails, back to setup.
        #[cfg_attr(not(feature = "wifi"), allow(dead_code))]
        Try,
        /// Run new firmware, which has to join the network as the old one did.
        #[cfg_attr(not(feature = "wifi"), allow(dead_code))]
        Updated,
        /// Open the setup network, perhaps because joining failed.
        Setup(#[cfg_attr(not(feature = "wifi"), allow(dead_code))] Option<Why>),
    }

    impl From<Start> for Next {
        fn from(start: Start) -> Self {
            if start == Start::Setup { Self::Setup(None) } else { Self::Normal }
        }
    }

    /// The reason to go back is added to it.
    #[cfg(feature = "wifi")]
    const SETUP: u32 = 0x5E70_9A00;
    #[cfg(feature = "wifi")]
    const TRY: u32 = 0x5E70_9B00;
    #[cfg(feature = "wifi")]
    const UPDATED: u32 = 0x5E70_9C00;
    #[cfg(feature = "wifi")]
    #[esp_hal::ram(unstable(rtc_fast, persistent))]
    static mut NEXT: u32 = 0;

    /// Good for one start.
    pub fn take() -> Next {
        #[cfg(feature = "wifi")]
        {
            // SAFETY: only here and in `restart`, both on the main task.
            // Volatile: the compiler does not know that it outlives us.
            let next = unsafe { (&raw const NEXT).read_volatile() };
            unsafe { (&raw mut NEXT).write_volatile(0) };
            if next == TRY {
                return Next::Try;
            }
            if next == UPDATED {
                return Next::Updated;
            }
            if next & !0xFF == SETUP {
                return Next::Setup(Why::from_code(next as u8));
            }
        }
        Next::Normal
    }

    pub fn restart(next: Next) -> ! {
        #[cfg(feature = "wifi")]
        {
            let code = match next {
                Next::Normal => 0,
                Next::Try => TRY,
                Next::Updated => UPDATED,
                Next::Setup(why) => SETUP + why.map_or(0, |w| w as u32),
            };
            // SAFETY: as in `take`.
            unsafe { (&raw mut NEXT).write_volatile(code) };
        }
        #[cfg(not(feature = "wifi"))]
        let _ = next;
        esp_hal::system::software_reset()
    }
}

/// After a panic has been printed: start over. A receiver on a roof has
/// nobody to press its reset button.
#[unsafe(no_mangle)]
extern "Rust" fn custom_halt() -> ! {
    esp_hal::delay::Delay::new().delay_millis(1000);
    boot::restart(boot::Next::Normal)
}
