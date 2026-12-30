//! The dongle on the USB port, as xng-mini's radio.

use rtl2832::{is_known_device, BlogModel, DirectSampleMode, RtlSdr, TunerGain, Usb};
use std::ffi::{c_char, c_int, CStr};
use xng_mini_sdr::device::{Radio, Tuning};

extern "C" {
    fn dongle_open(wait_ms: u32) -> c_int;
    fn dongle_close();
    fn dongle_reason(code: c_int) -> *const c_char;
    fn dongle_ids(vid: *mut u16, pid: *mut u16);
    fn dongle_string(which: c_int, out: *mut c_char, max: usize);
    fn dongle_control(input: bool, value: u16, index: u16, data: *mut u8, len: u16) -> c_int;
    fn dongle_start() -> c_int;
    fn dongle_read(out: *mut u8, max: usize, wait_ms: u32) -> c_int;
    fn dongle_flush();
    fn dongle_lost() -> u32;
}

/// Below this a tuner chip hears nothing: only the Blog V4's converter, or the
/// sampler wired straight to the antenna, does.
const TUNER_FROM_HZ: u64 = 24_000_000;

const GONE: &str = "The dongle was unplugged or stopped answering.";

/// The open USB device. Closes it when dropped.
struct Port;

impl Usb for Port {
    fn read_control(&self, value: u16, index: u16, buf: &mut [u8]) -> rtl2832::Result<usize> {
        let n = unsafe { dongle_control(true, value, index, buf.as_mut_ptr(), buf.len() as u16) };
        usize::try_from(n).map_err(|_| GONE.into())
    }
    fn write_control(&self, value: u16, index: u16, data: &[u8]) -> rtl2832::Result<usize> {
        // Only read from, on a write.
        let n = unsafe { dongle_control(false, value, index, data.as_ptr().cast_mut(), data.len() as u16) };
        usize::try_from(n).map_err(|_| GONE.into())
    }
    fn strings(&self) -> (Option<String>, Option<String>) {
        (string(0), string(1))
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        unsafe { dongle_close() }
    }
}

fn string(which: c_int) -> Option<String> {
    let mut b = [0 as c_char; 64];
    unsafe { dongle_string(which, b.as_mut_ptr(), b.len()) };
    let s = unsafe { CStr::from_ptr(b.as_ptr()) }.to_string_lossy().trim().to_string();
    (!s.is_empty()).then_some(s)
}

pub struct Dongle {
    sdr: RtlSdr,
    model: String,
    started: bool,
}

impl Dongle {
    pub fn open() -> Result<Self, String> {
        let r = unsafe { dongle_open(1000) };
        if r != 0 {
            return Err(unsafe { CStr::from_ptr(dongle_reason(r)) }.to_string_lossy().into_owned());
        }
        let port = Port;
        let (mut vid, mut pid) = (0, 0);
        unsafe { dongle_ids(&mut vid, &mut pid) };
        if !is_known_device(vid, pid) {
            return Err(format!("The USB device {vid:04x}:{pid:04x} is not an RTL-SDR dongle."));
        }
        let names = port.strings();
        let mut sdr = RtlSdr::new(Box::new(port));
        sdr.init()?;
        let tuner = sdr.get_tuner_id().unwrap_or("unknown tuner").to_string();
        let model = match (sdr.blog_model(), names) {
            (BlogModel::None, (Some(maker), Some(product))) => format!("{maker} {product} ({tuner})"),
            (BlogModel::None, _) => format!("RTL-SDR ({tuner})"),
            (_, (_, product)) => format!("RTL-SDR {}", product.unwrap_or_default()),
        };
        log::info!("dongle: {model}");
        Ok(Self { sdr, model, started: false })
    }
}

impl Radio for Dongle {
    fn model(&self) -> String {
        self.model.clone()
    }

    fn tune(&mut self, t: &Tuning) -> Result<(), String> {
        let hz = u32::try_from(t.center_hz).map_err(|_| "That frequency is out of range.")?;
        let direct = t.center_hz < TUNER_FROM_HZ && matches!(self.sdr.blog_model(), BlogModel::None);
        self.sdr.set_direct_sampling(if direct { DirectSampleMode::OnSwap } else { DirectSampleMode::Off })?;
        self.sdr.set_freq_correction(t.ppm)?;
        self.sdr.set_sample_rate(t.rate)?;
        self.sdr.set_center_freq(hz)?;
        if !direct {
            self.sdr.set_tuner_gain(t.gain_tenths_db.map_or(TunerGain::Auto, TunerGain::Manual))?;
        }
        self.sdr.set_bias_tee(t.bias_tee)?;
        if self.started {
            unsafe { dongle_flush() };
        } else {
            self.sdr.reset_buffer()?;
            if unsafe { dongle_start() } != 0 {
                return Err(GONE.into());
            }
            self.started = true;
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        let n = unsafe { dongle_read(buf.as_mut_ptr(), buf.len(), 1000) };
        usize::try_from(n).map_err(|_| GONE.into())
    }

    fn lost(&self) -> u64 {
        unsafe { dongle_lost() }.into()
    }
}
