//! Native RX-888 mkII capture: HF direct sampling, straight over USB.
//!
//! The RX-888 mkII is a 16-bit, 130 MS/s ADC (LTC2208) behind a 64 MHz
//! low-pass filter, a step attenuator and a variable-gain amplifier, read out
//! by a Cypress FX3 USB 3 controller. There is no tuner on the HF input: the
//! host receives every real sample the ADC takes and does the tuning in
//! software. That is what this backend does:
//!
//! - talks to the FX3 with the pure-Rust `nusb` crate, so there is no vendor
//!   library, SoapySDR module or libusb to install;
//! - uploads the radio's firmware when it is still in its boot loader (the
//!   RX-888 stores none; see [`fx3`] and [`find_firmware`]);
//! - runs the ADC at a power-of-two multiple of the wanted sample rate and
//!   converts the real samples to complex baseband at the wanted centre
//!   frequency ([`ddc`]). Retuning only moves the software oscillator, so it
//!   is immediate and can go anywhere in the sampled band.
//!
//! Scope: the RX-888 mkII's HF input, 0 to half the ADC rate (64 MHz at the
//! most). The VHF tuner input (R828D) and the other radios that share the
//! firmware (RX-888 mkI, RX-888 mkIII, RX-999, HF103, BBRF103) are not
//! handled; the open says so when it meets one.
//!
//! Protocol facts (USB IDs, vendor requests, GPIO bits, the attenuator and
//! amplifier codes) are from ExtIO_sddc, the MIT-licensed reference host
//! software and firmware source; see PROVENANCE.md.

pub mod ddc;
pub mod fx3;

use crate::pump::{SamplePump, sample_channel};
use crate::{IqSource, SdrError, StreamHealth};
use ddc::Ddc;
use num_complex::Complex;
use nusb::MaybeFuture;
use nusb::transfer::{Buffer, Bulk, ControlIn, ControlOut, ControlType, In, Recipient, TransferError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Cypress's USB vendor ID; the FX3 ROM boot loader; the SDDC firmware.
pub const USB_VID: u16 = 0x04b4;
pub const USB_PID_BOOT: u16 = 0x00f3;
pub const USB_PID_APP: u16 = 0x00f1;
/// The firmware image's usual file name.
pub const FIRMWARE_FILE: &str = "SDDC_FX3.img";
/// Where to get it, for error messages.
pub const FIRMWARE_URL: &str = "https://github.com/ik1xpv/ExtIO_sddc (SDDC_FX3.img)";

/// The LTC2208's rated maximum, and the lowest rate this backend clocks it at.
pub const ADC_MAX_HZ: f64 = 130e6;
pub const ADC_MIN_HZ: f64 = 10e6;
/// The lowest ADC rate picked when none is asked for: at 64 MS/s the whole
/// of HF (0-30 MHz) sits below the fold at 32 MHz.
pub const ADC_DEFAULT_MIN_HZ: f64 = 64e6;
/// The analog low-pass in front of the ADC.
pub const HF_MAX_HZ: u64 = 64_000_000;

/// The step attenuator: 0 to 31.5 dB in half-dB steps.
pub const ATT_MAX_DB: f64 = 31.5;

/// Firmware vendor requests (ExtIO_sddc `Interface.h`, `FX3Command`).
mod cmd {
    pub const STARTFX3: u8 = 0xAA;
    pub const STOPFX3: u8 = 0xAB;
    pub const TESTFX3: u8 = 0xAC;
    pub const GPIOFX3: u8 = 0xAD;
    pub const STARTADC: u8 = 0xB2;
    pub const SETARGFX3: u8 = 0xB6;
    pub const TUNERSTDBY: u8 = 0xB8;
}

/// `SETARGFX3` arguments (`ArgumentList`).
mod arg {
    pub const DAT31_ATT: u16 = 10;
    pub const AD8340_VGA: u16 = 11;
}

/// `GPIOFX3` bits (`GPIOPin`).
mod gpio {
    pub const SHDWN: u32 = 1 << 5;
    pub const DITH: u32 = 1 << 6;
    pub const RANDO: u32 = 1 << 7;
    pub const BIAS_HF: u32 = 1 << 8;
    pub const PGA_EN: u32 = 1 << 16;
}

/// `TESTFX3` model byte of the RX-888 mkII (`RadioModel::RX888r2`).
const MODEL_RX888_MK2: u8 = 0x04;

fn model_name(model: u8) -> &'static str {
    match model {
        0x01 => "BBRF103",
        0x02 => "HF103",
        0x03 => "RX-888 (mkI)",
        0x04 => "RX-888 mkII",
        0x05 => "RX-999",
        0x06 => "RX-Lucy",
        0x07 => "RX-888 mkIII",
        _ => "unknown radio",
    }
}

const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
/// Bytes per bulk transfer: a multiple of a USB 3 burst (16 x 1024), and the
/// size the firmware's own host software uses.
const TRANSFER_BYTES: usize = 131_072;
/// Transfers kept queued on the bus.
const TRANSFERS: usize = 32;
/// Transfers that may wait for the converter thread (about a quarter of a
/// second at 64 MS/s) before new ones are dropped.
const RAW_DEPTH: usize = 256;
const HEALTH_POLL: Duration = Duration::from_secs(1);

/// The amplifier's voltage gain per code step in its two ranges (AD8370;
/// ExtIO_sddc `RX888R2Radio.cpp`), and the codes that software uses of each:
/// the low range up to code 19 (+1 dB), the high range from code 4 (+4.3 dB).
const VGA_LOW_RATIO: f64 = 0.059;
const VGA_HIGH_RATIO: f64 = 0.409;
const VGA_HIGH: u8 = 0x80;

/// The HF front end's gain, as the hardware takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rx888Gain {
    /// Attenuation in half-dB steps, 0..=63.
    pub att_steps: u8,
    /// The amplifier's code byte: range bit and 7-bit gain code.
    pub vga_code: u8,
}

impl Rx888Gain {
    /// Attenuator off, amplifier at about +1 dB: the top of its low range.
    pub const DEFAULT: Self = Self { att_steps: 0, vga_code: 19 };

    /// The amplifier's gain for a code byte, dB.
    pub fn vga_db_of(code: u8) -> f64 {
        let ratio = if code & VGA_HIGH != 0 { VGA_HIGH_RATIO } else { VGA_LOW_RATIO };
        20.0 * (ratio * (code & 0x7f).max(1) as f64).log10()
    }

    /// The nearest setting to an attenuation and an amplifier gain in dB.
    pub fn from_stages(att_db: f64, vga_db: f64) -> Self {
        let att_steps = (att_db.clamp(0.0, ATT_MAX_DB) * 2.0).round() as u8;
        let codes = (1..=19u8).chain((4..=127u8).map(|c| c | VGA_HIGH));
        let vga_code = codes
            .min_by(|&a, &b| (Self::vga_db_of(a) - vga_db).abs().total_cmp(&(Self::vga_db_of(b) - vga_db).abs()))
            .expect("codes");
        Self { att_steps, vga_code }
    }

    /// An overall gain in dB: the amplifier alone while it reaches, the
    /// attenuator for what is left below its range.
    pub fn from_total(total_db: f64) -> Self {
        let lowest = Self::vga_db_of(1);
        let vga = Self::from_stages(0.0, total_db.max(lowest));
        let short = Self::vga_db_of(vga.vga_code) - total_db;
        Self::from_stages(short.max(0.0), Self::vga_db_of(vga.vga_code))
    }

    pub fn att_db(&self) -> f64 {
        self.att_steps as f64 / 2.0
    }

    pub fn vga_db(&self) -> f64 {
        Self::vga_db_of(self.vga_code)
    }
}

impl std::fmt::Display for Rx888Gain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ATT {:.1} dB, VGA {:+.1} dB", self.att_db(), self.vga_db())
    }
}

/// How the ADC and the converter are set for a wanted capture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plan {
    /// ADC sample rate, Hz: `sample_rate * decim`.
    pub adc_rate: f64,
    /// Power of two, at least 2.
    pub decim: u32,
}

/// Pick the ADC rate for a complex capture of `sample_rate` at `center_hz`:
/// the lowest power-of-two multiple (two or more) that is at least
/// `adc_rate` when given, [`ADC_DEFAULT_MIN_HZ`] otherwise, and that keeps
/// the capture's usable width below half the ADC rate.
pub fn plan(sample_rate: f64, center_hz: u64, adc_rate: Option<f64>) -> Result<Plan, SdrError> {
    if !sample_rate.is_finite() || sample_rate < 1000.0 {
        return Err(SdrError::Config(format!("rx888 sample rate {sample_rate} is not a rate")));
    }
    if sample_rate * 2.0 > ADC_MAX_HZ {
        return Err(SdrError::Config(format!(
            "rx888 can't do {:.3} MS/s: the most is {:.0} MS/s (half its {:.0} MS/s ADC)",
            sample_rate / 1e6,
            ADC_MAX_HZ / 2e6,
            ADC_MAX_HZ / 1e6
        )));
    }
    let top = center_hz as f64 + sample_rate * ddc::USABLE / 2.0;
    if center_hz == 0 || top > HF_MAX_HZ as f64 {
        return Err(SdrError::Config(format!(
            "rx888 receives 0-64 MHz on its HF input; {:.3} MHz with {:.3} MS/s is outside (the VHF tuner input is not supported)",
            center_hz as f64 / 1e6,
            sample_rate / 1e6
        )));
    }
    if let Some(adc) = adc_rate {
        if !(ADC_MIN_HZ..=ADC_MAX_HZ).contains(&adc) {
            return Err(SdrError::Config(format!(
                "rx888 ADC rate {:.3} MS/s is outside {:.0}-{:.0} MS/s",
                adc / 1e6,
                ADC_MIN_HZ / 1e6,
                ADC_MAX_HZ / 1e6
            )));
        }
    }
    let floor = adc_rate.unwrap_or(ADC_DEFAULT_MIN_HZ).max(2.0 * top);
    let mut decim = 2u32;
    while sample_rate * (decim as f64) < floor - 0.5 {
        decim = decim.checked_mul(2).ok_or_else(|| {
            SdrError::Config(format!("rx888 sample rate {sample_rate} is too low for its ADC"))
        })?;
    }
    let adc = sample_rate * decim as f64;
    if adc > ADC_MAX_HZ {
        // The next power of two overshoots the ADC: say which rates fit.
        return Err(SdrError::Config(format!(
            "rx888 can't run {:.3} MS/s at {:.3} MHz: the ADC would need {:.1} MS/s (limit {:.0}). \
             Its rate is the sample rate times a power of two: try a sample rate between {:.3} and {:.3} MS/s, or one that divides {:.0} MS/s",
            sample_rate / 1e6,
            center_hz as f64 / 1e6,
            adc / 1e6,
            ADC_MAX_HZ / 1e6,
            floor / decim as f64 * 2.0 / 1e6,
            ADC_MAX_HZ / decim as f64 * 2.0 / 1e6,
            ADC_DEFAULT_MIN_HZ / 1e6,
        )));
    }
    Ok(Plan { adc_rate: adc, decim })
}

/// How to open an RX-888.
#[derive(Clone, Debug)]
pub struct Rx888Config {
    /// USB serial number, when more than one is attached.
    pub serial: Option<String>,
    /// Complex output sample rate, Hz.
    pub sample_rate: f64,
    pub center_freq_hz: u64,
    /// The lowest ADC rate to use; `None` is [`ADC_DEFAULT_MIN_HZ`]. A rate
    /// above 128 MS/s keeps everything the 64 MHz filter passes from
    /// folding; a lower one spares USB and CPU.
    pub adc_rate_hz: Option<f64>,
    pub gain: Rx888Gain,
    /// Power on the HF antenna port (bias tee).
    pub bias: bool,
    /// The ADC's internal dither.
    pub dither: bool,
    /// The ADC's output randomiser (undone here).
    pub randomize: bool,
    /// The firmware's PGA flag for the ADC's input range.
    pub pga: bool,
    /// The radio's clock error in ppm: positive when its clock runs fast.
    pub ppm: f64,
    /// The firmware image, for a radio still in its boot loader; `None`
    /// looks in the usual places ([`find_firmware`]).
    pub firmware: Option<PathBuf>,
}

/// The firmware image to upload: the given path, else `$XNG_RX888_FIRMWARE`,
/// else `SDDC_FX3.img` in xng's data directory, beside the program, in the
/// working directory, or where ka9q-radio installs it.
pub fn find_firmware(explicit: Option<&Path>) -> Result<PathBuf, SdrError> {
    if let Some(p) = explicit {
        return if p.is_file() {
            Ok(p.to_owned())
        } else {
            Err(SdrError::Config(format!("rx888 firmware {} is not a file", p.display())))
        };
    }
    let mut places: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("XNG_RX888_FIRMWARE") {
        places.push(p.into());
    }
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    if let Some(d) = data_home {
        places.push(d.join("xng").join(FIRMWARE_FILE));
    }
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_owned)) {
        places.push(d.join(FIRMWARE_FILE));
    }
    places.push(FIRMWARE_FILE.into());
    for dir in ["/usr/local/share/xng", "/usr/share/xng", "/usr/local/share/ka9q-radio", "/usr/share/ka9q-radio"] {
        places.push(Path::new(dir).join(FIRMWARE_FILE));
    }
    places.iter().find(|p| p.is_file()).cloned().ok_or_else(|| {
        SdrError::Config(format!(
            "the RX-888 needs its firmware uploaded and no {FIRMWARE_FILE} was found. Get it from {FIRMWARE_URL} and \
             pass set.firmware=PATH, set XNG_RX888_FIRMWARE, or put it at {}",
            places.get(1).unwrap_or(&places[0]).display()
        ))
    })
}

fn usb_err(what: &str, e: impl std::fmt::Display) -> SdrError {
    SdrError::Device(format!("rx888 {what}: {e}"))
}

/// Attached FX3 devices with this product ID.
fn devices(pid: u16) -> Result<Vec<nusb::DeviceInfo>, SdrError> {
    Ok(nusb::list_devices()
        .wait()
        .map_err(|e| usb_err("USB enumeration", e))?
        .filter(|d| d.vendor_id() == USB_VID && d.product_id() == pid)
        .collect())
}

/// What is attached: the serial numbers of radios running the firmware, and
/// how many FX3 boot loaders wait for one (an RX-888 just plugged in, or any
/// other FX3 board without a program).
pub fn enumerate() -> Result<(Vec<String>, usize), SdrError> {
    let running = devices(USB_PID_APP)?;
    let serials = running.iter().map(|d| d.serial_number().unwrap_or("").to_owned()).collect();
    Ok((serials, devices(USB_PID_BOOT)?.len()))
}

/// Upload `image` to one boot loader.
fn boot(info: &nusb::DeviceInfo, image: &fx3::Image) -> Result<(), SdrError> {
    let dev = info.open().wait().map_err(|e| usb_err("open (boot loader)", e))?;
    let iface = dev.claim_interface(0).wait().map_err(|e| usb_err("claim (boot loader)", e))?;
    let mut sent_all = false;
    let res = fx3::download(image, |addr, data| {
        sent_all = data.is_empty();
        iface
            .control_out(
                ControlOut {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Device,
                    request: fx3::REQ_RW_INTERNAL,
                    value: (addr & 0xffff) as u16,
                    index: (addr >> 16) as u16,
                    data,
                },
                CONTROL_TIMEOUT,
            )
            .wait()
    });
    match res {
        Ok(()) => Ok(()),
        // The jump starts the firmware, which drops off the bus at once: the
        // last request often reports the disconnect instead of success.
        Err(_) if sent_all => Ok(()),
        Err(e) => Err(usb_err("firmware upload", e)),
    }
}

/// Find the radio, uploading firmware to boot loaders first when none (or
/// not the one asked for) is running.
fn locate(cfg: &Rx888Config) -> Result<nusb::DeviceInfo, SdrError> {
    let wanted = |d: &nusb::DeviceInfo| cfg.serial.as_deref().is_none_or(|s| d.serial_number() == Some(s));
    if let Some(d) = devices(USB_PID_APP)?.into_iter().find(wanted) {
        return Ok(d);
    }
    let boots = devices(USB_PID_BOOT)?;
    if boots.is_empty() {
        return Err(SdrError::Device(format!(
            "no RX-888 found{} (USB {USB_VID:04x}:{USB_PID_APP:04x} or {USB_VID:04x}:{USB_PID_BOOT:04x}); is it plugged into a USB 3 port, and may this user open it?",
            if cfg.serial.is_some() { " with that serial" } else { "" }
        )));
    }
    let path = find_firmware(cfg.firmware.as_deref())?;
    let bytes = std::fs::read(&path)?;
    let image = fx3::parse(&bytes)
        .map_err(|e| SdrError::Config(format!("rx888 firmware {}: {e}", path.display())))?;
    for b in &boots {
        boot(b, &image)?;
    }
    eprintln!("rx888: uploaded firmware {} to {} device(s)", path.display(), boots.len());
    // The FX3 leaves the bus and comes back as the firmware's device.
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        std::thread::sleep(Duration::from_millis(200));
        if let Some(d) = devices(USB_PID_APP)?.into_iter().find(wanted) {
            // Let it finish coming up before the first request.
            std::thread::sleep(Duration::from_millis(300));
            return Ok(d);
        }
        if Instant::now() > until {
            return Err(SdrError::Device(
                "rx888: the firmware was uploaded but the radio did not come back on the bus".into(),
            ));
        }
    }
}

/// The firmware's control requests.
struct Control(nusb::Interface);

impl Control {
    fn out(&self, what: &str, request: u8, value: u16, index: u16, data: &[u8]) -> Result<(), SdrError> {
        let req = ControlOut { control_type: ControlType::Vendor, recipient: Recipient::Device, request, value, index, data };
        self.0.control_out(req, CONTROL_TIMEOUT).wait().map_err(|e| usb_err(what, e))
    }

    fn command(&self, what: &str, request: u8, data: u32) -> Result<(), SdrError> {
        self.out(what, request, 0, 0, &data.to_le_bytes())
    }

    fn argument(&self, what: &str, index: u16, value: u16) -> Result<(), SdrError> {
        self.out(what, cmd::SETARGFX3, value, index, &[0])
    }

    /// `(model, firmware version)`.
    fn hardware(&self) -> Result<(u8, u16), SdrError> {
        let req = ControlIn {
            control_type: ControlType::Vendor,
            recipient: Recipient::Device,
            request: cmd::TESTFX3,
            value: 0,
            index: 0,
            length: 4,
        };
        let d = self.0.control_in(req, CONTROL_TIMEOUT).wait().map_err(|e| usb_err("TESTFX3", e))?;
        if d.len() < 3 {
            return Err(SdrError::Device(format!("rx888 TESTFX3 answered {} bytes", d.len())));
        }
        Ok((d[0], u16::from(d[1]) << 8 | u16::from(d[2])))
    }
}

#[derive(Default)]
struct Stats {
    transfers: AtomicU64,
    /// Output samples lost here: transfers dropped because the converter fell
    /// behind, and converted blocks dropped because the reader did.
    dropped: AtomicU64,
    /// ADC samples at full scale.
    clipped: AtomicU64,
    /// Set when the USB stream ended on an error.
    failed: Mutex<Option<String>>,
}

/// State the converter thread shares with a retune.
struct Convert {
    ddc: Ddc,
    out: Vec<Complex<f32>>,
}

/// The ADC randomiser's inverse (LTC2208 data sheet): when the least
/// significant bit is set, every other bit was inverted.
fn derandomize(samples: &mut [i16]) {
    for s in samples {
        *s ^= ((*s & 1) as u16).wrapping_mul(0xFFFE) as i16;
    }
}

/// Little-endian bytes to samples, carrying an odd byte to the next call.
fn to_samples(carry: &mut Option<u8>, bytes: &[u8], out: &mut Vec<i16>) {
    out.clear();
    let mut bytes = bytes;
    if let (Some(lo), Some((&hi, rest))) = (*carry, bytes.split_first()) {
        out.push(i16::from_le_bytes([lo, hi]));
        *carry = None;
        bytes = rest;
    }
    let (pairs, odd) = bytes.as_chunks::<2>();
    out.extend(pairs.iter().map(|&p| i16::from_le_bytes(p)));
    if let [b] = odd {
        *carry = Some(*b);
    }
}

/// The USB thread: keep [`TRANSFERS`] transfers queued, hand each finished
/// one to the converter, and never wait for it.
fn usb_thread(
    mut ep: nusb::Endpoint<Bulk, In>,
    raw_tx: SyncSender<Buffer>,
    recycled: Receiver<Buffer>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
    decim: u32,
) {
    for _ in 0..TRANSFERS {
        let b = ep.allocate(TRANSFER_BYTES);
        ep.submit(b);
    }
    while !stop.load(Ordering::Relaxed) {
        let Some(done) = ep.wait_next_complete(Duration::from_millis(100)) else { continue };
        let buffer = match done.status {
            Ok(()) => {
                stats.transfers.fetch_add(1, Ordering::Relaxed);
                match raw_tx.try_send(done.buffer) {
                    Ok(()) => recycled.try_recv().unwrap_or_else(|_| ep.allocate(TRANSFER_BYTES)),
                    Err(TrySendError::Full(b)) => {
                        stats.dropped.fetch_add((done.actual_len / 2) as u64 / decim as u64, Ordering::Relaxed);
                        b
                    }
                    Err(TrySendError::Disconnected(_)) => break,
                }
            }
            Err(TransferError::Cancelled) => break,
            Err(e) => {
                *stats.failed.lock().unwrap_or_else(|p| p.into_inner()) = Some(e.to_string());
                break;
            }
        };
        ep.submit(buffer);
    }
    ep.cancel_all();
    let until = Instant::now() + Duration::from_secs(1);
    while ep.pending() > 0 && Instant::now() < until {
        ep.wait_next_complete(Duration::from_millis(100));
    }
}

/// The converter thread: real samples to complex baseband, in blocks of
/// `chunk` output samples for the reader.
fn convert_thread(
    raw_rx: Receiver<Buffer>,
    recycle: Sender<Buffer>,
    tx: SyncSender<Vec<Complex<f32>>>,
    shared: Arc<Mutex<Convert>>,
    stats: Arc<Stats>,
    randomize: bool,
    chunk: usize,
) {
    let (mut carry, mut samples) = (None, Vec::with_capacity(TRANSFER_BYTES / 2));
    while let Ok(buf) = raw_rx.recv() {
        to_samples(&mut carry, &buf, &mut samples);
        let _ = recycle.send(buf);
        if randomize {
            derandomize(&mut samples);
        }
        let clipped = samples.iter().filter(|&&s| s >= i16::MAX - 1 || s <= i16::MIN + 1).count();
        if clipped > 0 {
            stats.clipped.fetch_add(clipped as u64, Ordering::Relaxed);
        }
        // Held through the send, so a retune (which takes it) finds every
        // block of the old frequency already queued, and drops it there.
        let mut st = shared.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *st;
        st.ddc.process(&samples, &mut st.out);
        if st.out.len() >= chunk {
            let block = std::mem::replace(&mut st.out, Vec::with_capacity(chunk + chunk / 4));
            let n = block.len() as u64;
            match tx.try_send(block) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    stats.dropped.fetch_add(n, Ordering::Relaxed);
                }
                Err(TrySendError::Disconnected(_)) => break,
            }
        }
    }
}

/// A complex capture from an RX-888 mkII's HF input.
pub struct Rx888IqSource {
    control: Control,
    pump: SamplePump,
    shared: Arc<Mutex<Convert>>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    sample_rate: f64,
    center_freq_hz: u64,
    plan: Plan,
    gpio: u32,
    last_check: Instant,
    /// `[dropped, clipped]` at the last warning check.
    warned: [u64; 2],
}

impl Rx888IqSource {
    /// Find the radio (uploading its firmware when needed), configure it and
    /// start streaming.
    pub fn open(cfg: &Rx888Config) -> Result<Self, SdrError> {
        let plan = plan(cfg.sample_rate, cfg.center_freq_hz, cfg.adc_rate_hz)?;
        crate::check_ppm("rx888", cfg.ppm)?;
        let info = locate(cfg)?;
        if info.speed().is_some_and(|s| !matches!(s, nusb::Speed::Super | nusb::Speed::SuperPlus)) {
            return Err(SdrError::Device(
                "the RX-888 is on a USB 2 connection, which can't carry its samples: use a USB 3 port and cable".into(),
            ));
        }
        let dev = info.open().wait().map_err(|e| usb_err("open (is it in use?)", e))?;
        let iface = dev.claim_interface(0).wait().map_err(|e| usb_err("claim interface (is it in use?)", e))?;
        let control = Control(iface.clone());

        // A stream left running by a program that died.
        let _ = control.command("STOPFX3", cmd::STOPFX3, 0);
        let (model, fw) = control.hardware()?;
        if model != MODEL_RX888_MK2 {
            return Err(SdrError::Device(format!(
                "found a {} (model {model}, firmware {}.{}); the native backend handles the RX-888 mkII only",
                model_name(model),
                fw >> 8,
                fw & 0xff
            )));
        }

        let mut gpio = 0;
        for (on, bit) in [
            (cfg.bias, gpio::BIAS_HF),
            (cfg.dither, gpio::DITH),
            (cfg.randomize, gpio::RANDO),
            (cfg.pga, gpio::PGA_EN),
        ] {
            if on {
                gpio |= bit;
            }
        }
        // A fast clock takes more samples a second than it is told to: ask
        // for fewer, so the ADC really runs at the planned rate.
        let adc_hz = crate::clock_corrected(plan.adc_rate, cfg.ppm).round() as u32;
        control.command("TUNERSTDBY", cmd::TUNERSTDBY, 0)?;
        control.command("GPIOFX3", cmd::GPIOFX3, gpio)?;
        control.argument("attenuator", arg::DAT31_ATT, cfg.gain.att_steps.min(63).into())?;
        control.argument("amplifier", arg::AD8340_VGA, cfg.gain.vga_code.into())?;
        control.command("STARTADC", cmd::STARTADC, adc_hz)?;

        let ep = iface.endpoint::<Bulk, In>(0x81).map_err(|e| usb_err("bulk endpoint", e))?;
        let (tx, pump) = sample_channel();
        let (raw_tx, raw_rx) = sync_channel(RAW_DEPTH);
        let (recycle_tx, recycle_rx) = channel();
        let stats = Arc::new(Stats::default());
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(Convert {
            ddc: Ddc::new(plan.decim, cfg.center_freq_hz as f64 / plan.adc_rate),
            out: Vec::new(),
        }));
        // About 64 blocks a second, so the reader's queue holds a second.
        let chunk = ((cfg.sample_rate / 64.0) as usize).clamp(1024, 262_144);
        let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| {
            std::thread::Builder::new().name(name.into()).spawn(f).map_err(SdrError::Io)
        };
        let convert = {
            let (shared, stats, randomize) = (shared.clone(), stats.clone(), cfg.randomize);
            spawn("rx888-ddc", Box::new(move || convert_thread(raw_rx, recycle_tx, tx, shared, stats, randomize, chunk)))?
        };
        let usb = {
            let (stats, stop, decim) = (stats.clone(), stop.clone(), plan.decim);
            spawn("rx888-usb", Box::new(move || usb_thread(ep, raw_tx, recycle_rx, stats, stop, decim)))?
        };
        let mut src = Self {
            control,
            pump,
            shared,
            stats,
            stop,
            threads: vec![usb, convert],
            sample_rate: cfg.sample_rate,
            center_freq_hz: cfg.center_freq_hz,
            plan,
            gpio,
            last_check: Instant::now(),
            warned: [0; 2],
        };
        // Transfers are queued before the firmware starts producing; from
        // here Drop stops the stream on any failure.
        src.control.command("STARTFX3", cmd::STARTFX3, 0)?;
        src.last_check = Instant::now();
        Ok(src)
    }

    /// The ADC rate and decimation in use.
    pub fn plan(&self) -> Plan {
        self.plan
    }
}

impl Drop for Rx888IqSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        // Stop the stream and power the ADC down (it runs hot).
        let _ = self.control.command("STOPFX3", cmd::STOPFX3, 0);
        let _ = self.control.command("GPIOFX3", cmd::GPIOFX3, self.gpio | gpio::SHDWN);
    }
}

/// The warning for losses or clipping new since `last`.
fn new_trouble(last: [u64; 2], now: [u64; 2]) -> Option<String> {
    let [dropped, clipped] = [now[0].saturating_sub(last[0]), now[1].saturating_sub(last[1])];
    match (dropped, clipped) {
        (0, 0) => None,
        (d, 0) => Some(format!("rx888 stream WARNING: {d} samples dropped (this computer is not keeping up), {} in all", now[0])),
        (0, c) => Some(format!("rx888 WARNING: the ADC clipped on {c} samples: add attenuation (gain.ATT) or lower gain.VGA")),
        (d, c) => Some(format!("rx888 stream WARNING: {d} samples dropped, and the ADC clipped on {c} samples")),
    }
}

impl IqSource for Rx888IqSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn center_freq_hz(&self) -> u64 {
        self.center_freq_hz
    }

    /// Moves the software oscillator: no settling, anywhere the ADC rate in
    /// use covers.
    fn retune(&mut self, center_hz: u64) -> Result<(), SdrError> {
        let top = center_hz as f64 + self.sample_rate * ddc::USABLE / 2.0;
        if center_hz == 0 || top > self.plan.adc_rate / 2.0 {
            return Err(SdrError::Config(format!(
                "rx888 at {:.1} MS/s ADC covers 0-{:.3} MHz; {:.3} MHz is outside",
                self.plan.adc_rate / 1e6,
                self.plan.adc_rate / 2e6,
                center_hz as f64 / 1e6
            )));
        }
        let mut st = self.shared.lock().unwrap_or_else(|p| p.into_inner());
        st.ddc.set_centre(center_hz as f64 / self.plan.adc_rate);
        st.out.clear();
        self.pump.discard_queued();
        self.center_freq_hz = center_hz;
        Ok(())
    }

    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        if self.last_check.elapsed() >= HEALTH_POLL {
            self.last_check = Instant::now();
            let now = [self.stats.dropped.load(Ordering::Relaxed), self.stats.clipped.load(Ordering::Relaxed)];
            if let Some(msg) = new_trouble(self.warned, now) {
                eprintln!("{msg}");
            }
            self.warned = now;
        }
        match self.pump.read(buf) {
            Err(e) => match self.stats.failed.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
                Some(why) => Err(SdrError::Device(format!("rx888 USB stream ended: {why}"))),
                None => Err(e),
            },
            ok => ok,
        }
    }

    /// Samples dropped on this side of the USB cable. The firmware does not
    /// report samples it had to discard itself when the host was slow to
    /// collect them, so those show only as a low achieved rate.
    fn stream_health(&self) -> Option<StreamHealth> {
        Some(health(&self.stats, &self.plan))
    }
}

fn health(s: &Stats, plan: &Plan) -> StreamHealth {
    StreamHealth {
        dropped_samples: s.dropped.load(Ordering::Relaxed),
        overruns: 0,
        detail: Some(format!(
            "rx888 ADC {:.3} MS/s /{}, transfers={}, clipped={}",
            plan.adc_rate / 1e6,
            plan.decim,
            s.transfers.load(Ordering::Relaxed),
            s.clipped.load(Ordering::Relaxed)
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_adc_runs_at_a_power_of_two_times_the_rate_and_at_least_64_msps() {
        let p = |rate, centre| plan(rate, centre, None).unwrap();
        assert_eq!(p(32e6, 16_000_000), Plan { adc_rate: 64e6, decim: 2 });
        assert_eq!(p(1e6, 10_000_000), Plan { adc_rate: 64e6, decim: 64 });
        assert_eq!(p(48e3, 518_000), Plan { adc_rate: 98.304e6, decim: 2048 });
        assert_eq!(p(12e6, 8_000_000), Plan { adc_rate: 96e6, decim: 8 });
        // 6 m needs the ADC above 100 MS/s: 50.3 MHz + 0.4 x 2 MS/s.
        assert_eq!(p(2e6, 50_300_000), Plan { adc_rate: 128e6, decim: 64 });
        // A lower or higher ADC rate on request.
        assert_eq!(plan(1e6, 10_000_000, Some(30e6)).unwrap(), Plan { adc_rate: 32e6, decim: 32 });
        assert_eq!(plan(1e6, 10_000_000, Some(128e6)).unwrap(), Plan { adc_rate: 128e6, decim: 128 });
    }

    #[test]
    fn captures_the_hardware_cannot_do_are_refused_with_the_reason() {
        let err = |rate, centre, adc| plan(rate, centre, adc).unwrap_err().to_string();
        assert!(err(80e6, 16_000_000, None).contains("the most is 65 MS/s"));
        assert!(err(2e6, 145_000_000, None).contains("VHF tuner input is not supported"));
        assert!(err(2e6, 0, None).contains("outside"));
        assert!(err(1e6, 10_000_000, Some(200e6)).contains("outside 10-130 MS/s"));
        // 2.4 MS/s at 60 MHz: 76.8 MS/s folds at 38.4 MHz, 153.6 is too fast.
        assert!(err(2.4e6, 60_000_000, None).contains("power of two"));
        assert!(plan(f64::NAN, 10_000_000, None).is_err());
    }

    #[test]
    fn gains_snap_to_the_attenuator_and_amplifier_codes() {
        let g = Rx888Gain::from_stages(10.2, 20.0);
        assert_eq!(g.att_steps, 20);
        assert!(g.vga_code & VGA_HIGH != 0 && (g.vga_db() - 20.0).abs() < 0.4, "{g}");
        assert_eq!(Rx888Gain::from_stages(99.0, 99.0), Rx888Gain { att_steps: 63, vga_code: 127 | VGA_HIGH });
        assert_eq!(Rx888Gain::from_stages(-1.0, -99.0), Rx888Gain { att_steps: 0, vga_code: 1 });
        // Low range below about +1 dB, high range above.
        assert_eq!(Rx888Gain::from_stages(0.0, 1.0).vga_code, 19);
        assert_eq!(Rx888Gain::from_stages(0.0, 4.3).vga_code, 4 | VGA_HIGH);
        assert_eq!(Rx888Gain::DEFAULT.to_string(), "ATT 0.0 dB, VGA +1.0 dB");
        assert!((Rx888Gain::vga_db_of(127 | VGA_HIGH) - 34.3).abs() < 0.1);
    }

    #[test]
    fn an_overall_gain_uses_the_attenuator_below_the_amplifiers_range() {
        let g = Rx888Gain::from_total(20.0);
        assert_eq!(g.att_steps, 0);
        assert!((g.vga_db() - 20.0).abs() < 0.4);
        let g = Rx888Gain::from_total(-40.0);
        assert_eq!(g.vga_code, 1);
        assert!((g.vga_db() - g.att_db() + 40.0).abs() < 0.3, "{g}");
        let g = Rx888Gain::from_total(-200.0);
        assert_eq!(g, Rx888Gain { att_steps: 63, vga_code: 1 });
    }

    #[test]
    fn bytes_become_samples_across_an_odd_split() {
        let want: Vec<i16> = vec![1, -2, 300, -32768, 32767];
        let bytes: Vec<u8> = want.iter().flat_map(|s| s.to_le_bytes()).collect();
        let (mut carry, mut out, mut got) = (None, Vec::new(), Vec::new());
        for piece in [&bytes[..3], &bytes[3..4], &bytes[4..9], &bytes[9..]] {
            to_samples(&mut carry, piece, &mut out);
            got.extend_from_slice(&out);
        }
        assert_eq!(got, want);
        assert_eq!(carry, None);
    }

    /// The converter thread on its own, fed what the USB thread would hand
    /// it: a tone goes in as bytes and comes out of the reader's queue at
    /// its offset, in blocks of the size asked for.
    #[test]
    fn the_converter_thread_turns_transfers_into_blocks_for_the_reader() {
        let p = plan(1e6, 10_000_000, None).unwrap();
        let (tx, mut pump) = sample_channel();
        let (raw_tx, raw_rx) = sync_channel(RAW_DEPTH);
        let (recycle_tx, recycle_rx) = channel();
        let stats = Arc::new(Stats::default());
        let shared = Arc::new(Mutex::new(Convert { ddc: Ddc::new(p.decim, 10e6 / p.adc_rate), out: Vec::new() }));
        let t = {
            let (shared, stats) = (shared.clone(), stats.clone());
            std::thread::spawn(move || convert_thread(raw_rx, recycle_tx, tx, shared, stats, false, 2048))
        };
        // 10.2 MHz at 64 MS/s, in transfers that split a sample in two.
        let step = std::f64::consts::TAU * 10.2e6 / p.adc_rate;
        let bytes: Vec<u8> = (0..1_048_576u32)
            .flat_map(|k| ((16_000.0 * (step * k as f64).cos()) as i16).to_le_bytes())
            .collect();
        for piece in bytes.chunks(65_537) {
            let mut b = Buffer::new(TRANSFER_BYTES);
            b.extend_from_slice(piece);
            raw_tx.send(b).unwrap();
        }
        drop(raw_tx);
        t.join().unwrap();
        assert!(recycle_rx.try_iter().count() >= 32, "buffers go back to the USB thread");
        let (mut got, mut buf) = (Vec::new(), vec![Complex::new(0.0f32, 0.0); 4096]);
        while let Ok(n) = pump.read(&mut buf) {
            assert!(n <= 4096);
            got.extend_from_slice(&buf[..n]);
        }
        // Whole blocks of at least 2048; the tail short of one stays behind.
        assert!(got.len() >= 14_000 && got.len() <= 16_384, "{}", got.len());
        let s = &got[1000..];
        let rot: Complex<f32> = s.windows(2).map(|w| w[1] * w[0].conj()).sum();
        let f = (rot.im as f64).atan2(rot.re as f64) / std::f64::consts::TAU;
        assert!((f - 0.2).abs() < 1e-3, "200 kHz up at 1 MS/s, got {f}");
        assert_eq!(stats.dropped.load(Ordering::Relaxed), 0);
        assert_eq!(stats.clipped.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn full_scale_samples_count_as_clipping_and_a_slow_reader_as_drops() {
        let (tx, _pump) = sample_channel();
        let (raw_tx, raw_rx) = sync_channel(RAW_DEPTH);
        let (recycle_tx, _recycle_rx) = channel();
        let stats = Arc::new(Stats::default());
        let shared = Arc::new(Mutex::new(Convert { ddc: Ddc::new(2, 0.25), out: Vec::new() }));
        let t = {
            let (shared, stats) = (shared.clone(), stats.clone());
            std::thread::spawn(move || convert_thread(raw_rx, recycle_tx, tx, shared, stats, false, 1024))
        };
        // Nobody reads: the queue of 64 blocks fills, the rest are counted.
        for _ in 0..100 {
            let mut b = Buffer::new(TRANSFER_BYTES);
            b.extend_from_slice(&[0xff, 0x7f].repeat(2048));
            raw_tx.send(b).unwrap();
        }
        drop(raw_tx);
        t.join().unwrap();
        assert_eq!(stats.clipped.load(Ordering::Relaxed), 100 * 2048);
        let dropped = stats.dropped.load(Ordering::Relaxed);
        assert!(dropped > 30 * 1024 && dropped < 40 * 1024, "{dropped}");
    }

    #[test]
    fn the_randomiser_is_undone() {
        // LTC2208: with the LSB set, bits 15..1 arrive inverted.
        let clear: Vec<i16> = vec![0, 1, -1, 2, 12345, -12345, i16::MAX, i16::MIN];
        let mut wire: Vec<i16> = clear.iter().map(|&s| if s & 1 != 0 { s ^ !1 } else { s }).collect();
        assert_ne!(wire, clear);
        derandomize(&mut wire);
        assert_eq!(wire, clear);
    }

    #[test]
    fn trouble_warns_when_it_is_new() {
        assert_eq!(new_trouble([0; 2], [0; 2]), None);
        assert_eq!(new_trouble([5, 9], [5, 9]), None);
        assert!(new_trouble([0, 0], [4096, 0]).unwrap().contains("4096 samples dropped"));
        assert!(new_trouble([4096, 0], [4096, 7]).unwrap().contains("gain.ATT"));
        assert!(new_trouble([0, 0], [1, 1]).unwrap().contains("clipped on 1"));
    }

    #[test]
    fn health_reports_the_drops_and_names_the_adc_setup() {
        let s = Stats::default();
        s.dropped.store(777, Ordering::Relaxed);
        s.clipped.store(3, Ordering::Relaxed);
        let h = health(&s, &Plan { adc_rate: 64e6, decim: 32 });
        assert_eq!((h.dropped_samples, h.overruns), (777, 0));
        assert_eq!(h.detail.as_deref(), Some("rx888 ADC 64.000 MS/s /32, transfers=0, clipped=3"));
    }

    #[test]
    fn enumeration_works_without_hardware() {
        // No radio on a build machine; where USB can't be listed at all
        // (a sandbox), the error must say so rather than panic.
        match enumerate() {
            Ok((serials, _boot_loaders)) => assert!(serials.len() < 64),
            Err(e) => assert!(e.to_string().contains("USB enumeration"), "{e}"),
        }
    }

    #[test]
    fn a_missing_firmware_file_says_where_to_put_one() {
        let e = find_firmware(Some(Path::new("/nonexistent/SDDC_FX3.img"))).unwrap_err().to_string();
        assert!(e.contains("is not a file"), "{e}");
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("fw.img");
        std::fs::write(&f, b"CY").unwrap();
        assert_eq!(find_firmware(Some(&f)).unwrap(), f);
    }
}
