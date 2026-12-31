//! What a device can decode, and how to build the decoder for it.
//!
//! One tuner hears one capture at a time, so each mode comes with the
//! narrowest capture that holds its channels: every sample costs CPU, and a
//! small chip has little of it. An RTL-SDR runs at 225 to 300 kS/s and at 900
//! kS/s to 3.2 MS/s, nothing in between.

use crate::aero::AeroHr;
use crate::bank::{Bank, GRID};
use crate::flex::Flex;
use crate::navtex::Navtex;
use crate::sonde::Rs41;
use crate::uat::UatDemod;
use num_complex::Complex;
use xng_dsp::Ddc;
use xng_types::{Message, Provenance};

pub type Iq = Complex<f32>;

/// The narrow RTL-SDR rate every single-channel mode uses. It divides evenly
/// into the 8, 12, 24, 48 kHz channel rates xng's decoders run at.
pub const NARROW: u32 = 240_000;

/// How far from the capture center a channel may sit, as a share of the rate.
/// Past this the dongle's own filter is already rolling off.
const USABLE: f64 = 0.42;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Acars,
    Vdl2,
    Hfdl,
    Aero,
    AeroHr,
    Adsb,
    Uat,
    Sonde,
    Sarsat,
    Ais,
    Vdes,
    Dsc,
    Navtex,
    StdC,
    Aprs,
    Pocsag,
    Flex,
    Eot,
    Atcs,
}

pub struct ModeInfo {
    pub kind: Kind,
    /// Used in the config and the API.
    pub id: &'static str,
    pub label: &'static str,
    /// aviation, marine or other, for grouping in an app.
    pub group: &'static str,
    /// Capture rate, S/s.
    pub rate: u32,
    /// Channels used when the config names none, Hz.
    pub channels: &'static [u64],
    /// Most channels one core can carry.
    pub max_channels: usize,
    /// The signal needs an antenna other than a VHF/UHF whip.
    pub needs: Option<&'static str>,
}

impl ModeInfo {
    /// Whether a device can feed this mode to Airframes.
    pub fn feeds(&self) -> bool {
        matches!(self.kind, Kind::Acars | Kind::Vdl2 | Kind::Hfdl | Kind::Aero | Kind::AeroHr)
    }
}

const HF: Option<&str> = Some("HF antenna, and a dongle that tunes HF (RTL-SDR Blog V3 or V4)");
const L_BAND: Option<&str> = Some("L-band antenna with an amplifier");

pub const MODES: &[ModeInfo] = &[
    ModeInfo { kind: Kind::Acars, id: "acars", label: "ACARS", group: "aviation", rate: 1_200_000, channels: &[131_125_000, 131_425_000, 131_550_000, 131_725_000, 131_825_000], max_channels: 6, needs: None },
    ModeInfo { kind: Kind::Vdl2, id: "vdl2", label: "VDL Mode 2", group: "aviation", rate: 1_200_000, channels: &[136_650_000, 136_800_000, 136_975_000], max_channels: 4, needs: None },
    ModeInfo { kind: Kind::Hfdl, id: "hfdl", label: "HFDL", group: "aviation", rate: NARROW, channels: &[8_927_000, 8_936_000, 8_942_000], max_channels: 4, needs: HF },
    ModeInfo { kind: Kind::Aero, id: "aero", label: "Inmarsat Aero 600/1200", group: "aviation", rate: NARROW, channels: &[1_545_115_000], max_channels: 2, needs: L_BAND },
    ModeInfo { kind: Kind::AeroHr, id: "aero-10k", label: "Inmarsat Aero 10.5k", group: "aviation", rate: NARROW, channels: &[1_546_005_000], max_channels: 1, needs: L_BAND },
    ModeInfo { kind: Kind::Adsb, id: "adsb", label: "ADS-B", group: "aviation", rate: 2_000_000, channels: &[1_090_000_000], max_channels: 1, needs: None },
    ModeInfo { kind: Kind::Uat, id: "uat", label: "UAT 978", group: "aviation", rate: crate::uat::RATE, channels: &[978_000_000], max_channels: 1, needs: None },
    ModeInfo { kind: Kind::Sonde, id: "sonde", label: "RS41 radiosondes", group: "aviation", rate: NARROW, channels: &[404_000_000], max_channels: 1, needs: None },
    ModeInfo { kind: Kind::Sarsat, id: "sarsat", label: "406 MHz beacons", group: "aviation", rate: NARROW, channels: &[406_025_000, 406_028_000, 406_037_000, 406_050_000], max_channels: 4, needs: None },
    ModeInfo { kind: Kind::Ais, id: "ais", label: "AIS", group: "marine", rate: NARROW, channels: &[161_975_000, 162_025_000], max_channels: 2, needs: None },
    ModeInfo { kind: Kind::Vdes, id: "vdes", label: "VDES ASM", group: "marine", rate: NARROW, channels: &[161_950_000, 162_000_000], max_channels: 2, needs: None },
    ModeInfo { kind: Kind::Dsc, id: "dsc", label: "DSC", group: "marine", rate: NARROW, channels: &[156_525_000], max_channels: 2, needs: None },
    ModeInfo { kind: Kind::Navtex, id: "navtex", label: "NAVTEX", group: "marine", rate: NARROW, channels: &[490_000, 518_000], max_channels: 2, needs: HF },
    ModeInfo { kind: Kind::StdC, id: "std-c", label: "Inmarsat-C", group: "marine", rate: NARROW, channels: &[1_541_450_000], max_channels: 2, needs: L_BAND },
    ModeInfo { kind: Kind::Aprs, id: "aprs", label: "APRS", group: "other", rate: NARROW, channels: &[144_390_000], max_channels: 2, needs: None },
    ModeInfo { kind: Kind::Pocsag, id: "pocsag", label: "POCSAG", group: "other", rate: NARROW, channels: &[466_075_000], max_channels: 2, needs: None },
    ModeInfo { kind: Kind::Flex, id: "flex", label: "FLEX", group: "other", rate: NARROW, channels: &[929_612_500], max_channels: 1, needs: None },
    ModeInfo { kind: Kind::Eot, id: "eot", label: "Train end-of-train", group: "other", rate: NARROW, channels: &[457_937_500], max_channels: 2, needs: None },
    ModeInfo { kind: Kind::Atcs, id: "atcs", label: "Rail ATCS", group: "other", rate: NARROW, channels: &[896_000_000], max_channels: 2, needs: None },
];

pub fn mode(id: &str) -> Option<&'static ModeInfo> {
    MODES.iter().find(|m| m.id == id)
}

/// A mode on its channels, with the capture that holds them.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub kind: Kind,
    pub id: &'static str,
    pub rate: u32,
    pub center_hz: u64,
    pub channels: Vec<u64>,
}

impl Plan {
    /// `channels` empty means the mode's own.
    pub fn new(mode: &ModeInfo, channels: &[u64]) -> Result<Self, String> {
        let mut ch: Vec<u64> =
            if channels.is_empty() { mode.channels.to_vec() } else { channels.to_vec() };
        ch.sort_unstable();
        ch.dedup();
        let (low, high) = (ch[0], ch[ch.len() - 1]);
        if low < 100_000 || high > 1_766_000_000 {
            return Err("An RTL-SDR tunes up to 1766 MHz.".into());
        }
        if ch.len() > mode.max_channels {
            return Err(format!(
                "{} takes up to {} channel{} here.",
                mode.label,
                mode.max_channels,
                if mode.max_channels == 1 { "" } else { "s" }
            ));
        }
        if matches!(mode.kind, Kind::Adsb | Kind::Uat) {
            return Ok(Self { kind: mode.kind, id: mode.id, rate: mode.rate, center_hz: low, channels: ch });
        }
        let usable = mode.rate as f64 * USABLE;
        let mid = (low + high) / 2;
        // The dongle has a spike at its center frequency: stay off every
        // channel, by as much as the capture leaves room for.
        let spare = usable - (high - low) as f64 / 2.0;
        if spare < 0.0 {
            return Err(format!(
                "These channels are {:.0} kHz apart. {} hears {:.0} kHz at once.",
                (high - low) as f64 / 1e3,
                mode.label,
                2.0 * usable / 1e3
            ));
        }
        // The air band filter bank wants whole 25 kHz steps from the center.
        let banked = matches!(mode.kind, Kind::Acars | Kind::Vdl2);
        let step = if banked { GRID as u64 } else { 2_500 };
        let mid = if banked { low + (mid - low) / step * step } else { mid };
        let clearance = |c: u64| ch.iter().map(|&f| f.abs_diff(c)).min().unwrap_or(0);
        let most = (spare as u64) / step;
        let want = if mode.rate == NARROW { 30_000 } else { 50_000 };
        let mut center = mid;
        for k in 0..=most {
            for c in [mid + k * step, mid.saturating_sub(k * step)] {
                if clearance(c) > clearance(center) {
                    center = c;
                }
            }
            if clearance(center) >= want {
                break;
            }
        }
        Ok(Self { kind: mode.kind, id: mode.id, rate: mode.rate, center_hz: center, channels: ch })
    }

    pub fn build(&self, source: &Provenance) -> Result<Decoder, String> {
        Decoder::new(self, source)
    }
}

/// Output rates of the air band filter bank. ACARS is demodulated at half its
/// rate; VDL2 at its own (recordings decode as well as at 105 kS/s, for half
/// the work).
const ACARS_OUT: u32 = 48_000;
const VDL2_OUT: u32 = 50_000;

/// Where each channel's bin sits from the capture center.
fn grid(p: &Plan) -> Vec<i64> {
    p.channels.iter().map(|&f| (f as i64 - p.center_hz as i64 + GRID as i64 / 2).div_euclid(GRID as i64) * GRID as i64).collect()
}

/// What is left to tune after the bank: 0 for channels on the 25 kHz grid.
fn residual(p: &Plan, f: u64) -> f64 {
    let o = f as i64 - p.center_hz as i64;
    (o - (o + GRID as i64 / 2).div_euclid(GRID as i64) * GRID as i64) as f64
}

type Emit<'a> = &'a mut dyn FnMut(Message);

trait Channel: Send {
    fn process(&mut self, iq: &[Iq], src: &Provenance, emit: Emit);
    fn level(&self) -> f32;
    /// Gives out what the decoder still holds, before it goes.
    fn finish(&mut self, _src: &Provenance, _emit: Emit) {}
}

/// A decoder whose `process` returns frames that turn into messages one by
/// one, which is nearly all of them.
struct Simple<D, P, L> {
    dec: D,
    process: P,
    level: L,
}

impl<D, P, L> Channel for Simple<D, P, L>
where
    D: Send,
    P: FnMut(&mut D, &[Iq], &Provenance, Emit) + Send,
    L: Fn(&D) -> f32 + Send,
{
    fn process(&mut self, iq: &[Iq], src: &Provenance, emit: Emit) {
        (self.process)(&mut self.dec, iq, src, emit)
    }
    fn level(&self) -> f32 {
        (self.level)(&self.dec)
    }
}

fn simple_acars(dec: xng_mode_acars::AcarsChannelDecoder, f: u64) -> Box<dyn Channel> {
    Box::new(Simple {
        dec,
        process: move |d: &mut xng_mode_acars::AcarsChannelDecoder, iq: &[Iq], src: &Provenance, emit: Emit| {
            // Frames that fail their check are noise more often than not.
            for x in d.process(iq).iter().filter(|x| x.crc_ok) {
                emit(xng_mode_acars::to_message(x, f, d.level_dbfs(), d.noise_dbfs(), src.clone()));
            }
        },
        level: |d: &xng_mode_acars::AcarsChannelDecoder| d.level_dbfs(),
    })
}

/// `simple!(decoder, frequency, crate)`: the common shape, where the crate has
/// `to_message(frame, frequency, level, source)`.
macro_rules! simple {
    ($dec:expr, $f:expr, $m:ident) => {{
        let f: u64 = $f;
        Box::new(Simple {
            dec: $dec,
            process: move |d: &mut $m::Dec, iq: &[Iq], src: &Provenance, emit: Emit| {
                let out = $m::process_all(d, iq);
                for x in &out {
                    emit($m::xng::to_message(x, f, d.level_dbfs(), src.clone()));
                }
            },
            level: |d: &$m::Dec| d.level_dbfs(),
        }) as Box<dyn Channel>
    }};
}

/// Gives each mode crate the one `process_all` name the macro calls.
macro_rules! adapt {
    ($name:ident, $krate:ident, $dec:ident, $frame:ty) => {
        mod $name {
            pub use $krate as xng;
            pub type Dec = xng::$dec;
            pub fn process_all(d: &mut Dec, iq: &[super::Iq]) -> Vec<$frame> {
                d.process(iq)
            }
        }
    };
}
adapt!(vdl2, xng_mode_vdl2, Vdl2ChannelDecoder, xng::Vdl2Frame);
adapt!(hfdl, xng_mode_hfdl, HfdlChannelDecoder, xng::pdu::HfdlEvent);
adapt!(aero, xng_mode_aero, AeroChannelDecoder, xng::AeroEvent);
adapt!(sarsat, xng_mode_sarsat, SarsatChannelDecoder, xng::BeaconFrame);
adapt!(dsc, xng_mode_dsc, DscChannelDecoder, xng::DscMessage);
adapt!(aprs, xng_mode_aprs, AprsChannelDecoder, xng::AprsFrame);
adapt!(pocsag, xng_mode_pocsag, PocsagChannelDecoder, xng::PocsagFrame);
adapt!(atcs, xng_mode_atcs, AtcsChannelDecoder, xng::AtcsDecoded);

/// STD-C holds group calls until their end comes.
struct StdC {
    dec: xng_mode_stdc::StdcChannelDecoder,
    f: u64,
}

impl StdC {
    fn give(&self, packets: &[xng_mode_stdc::packet::StdcPacket], src: &Provenance, emit: Emit) {
        for x in packets {
            emit(xng_mode_stdc::to_message(x, self.f, self.dec.level_dbfs(), src.clone()));
        }
    }
}

impl Channel for StdC {
    fn process(&mut self, iq: &[Iq], src: &Provenance, emit: Emit) {
        let packets = self.dec.process(iq);
        self.give(&packets, src, emit);
    }
    fn level(&self) -> f32 {
        self.dec.level_dbfs()
    }
    fn finish(&mut self, src: &Provenance, emit: Emit) {
        let packets = self.dec.finish();
        self.give(&packets, src, emit);
    }
}

/// First half of the work: samples to channels. A device with two cores runs
/// this on one and [`Back`] on the other.
pub struct Front {
    split: Split,
    iq: Vec<Iq>,
}

enum Split {
    /// The decoder wants the capture as it is.
    Whole,
    Bank(Bank, usize),
    /// One tuner a channel.
    Tuners(Vec<Ddc>),
}

/// What the front hands over: one buffer per channel.
pub type Block = Vec<Vec<Iq>>;

impl Front {
    /// Turns dongle bytes into `out`, whose old contents are dropped.
    pub fn process(&mut self, bytes: &[u8], out: &mut Block) {
        let channels = match &self.split {
            Split::Whole => 1,
            Split::Bank(_, n) => *n,
            Split::Tuners(t) => t.len(),
        };
        out.resize_with(channels, Vec::new);
        out.iter_mut().for_each(Vec::clear);
        match &mut self.split {
            Split::Whole => crate::to_iq(bytes, &mut out[0]),
            Split::Bank(bank, _) => {
                crate::to_iq(bytes, &mut self.iq);
                bank.process(&self.iq, out);
            }
            Split::Tuners(t) => {
                crate::to_iq(bytes, &mut self.iq);
                for (t, o) in t.iter_mut().zip(out) {
                    t.process(&self.iq, o);
                }
            }
        }
    }
}

/// Second half: channels to messages.
pub struct Back {
    parts: Vec<Box<dyn Channel>>,
    /// Samples waiting for a batch, when `batch` is above zero. Some decoders
    /// go over their last seconds again on every call, so they get few calls.
    waiting: Block,
    batch: usize,
    source: Provenance,
}

impl Back {
    pub fn process(&mut self, block: &Block, emit: Emit) {
        for ((p, iq), w) in self.parts.iter_mut().zip(block).zip(&mut self.waiting) {
            if self.batch == 0 {
                p.process(iq, &self.source, emit);
                continue;
            }
            w.extend_from_slice(iq);
            if w.len() >= self.batch {
                p.process(w, &self.source, emit);
                w.clear();
            }
        }
    }

    /// Decodes what still waits for a batch and gives out what the decoders
    /// hold, before they go.
    pub fn finish(&mut self, emit: Emit) {
        for (p, w) in self.parts.iter_mut().zip(&mut self.waiting) {
            if !w.is_empty() {
                p.process(w, &self.source, emit);
                w.clear();
            }
            p.finish(&self.source, emit);
        }
    }

    /// Loudest channel, dBFS.
    pub fn level_dbfs(&self) -> f32 {
        self.parts.iter().map(|p| p.level()).fold(f32::NEG_INFINITY, f32::max)
    }
}

/// Both halves in one, for a single thread.
pub struct Decoder {
    pub front: Front,
    pub back: Back,
    block: Block,
}

impl Decoder {
    pub fn process(&mut self, bytes: &[u8], emit: Emit) {
        self.front.process(bytes, &mut self.block);
        self.back.process(&self.block, emit);
    }

    fn new(p: &Plan, source: &Provenance) -> Result<Self, String> {
        let rate = p.rate as f64;
        let mut split = Split::Whole;
        let mut batch = 0;
        let mut parts: Vec<Box<dyn Channel>> = Vec::new();
        match p.kind {
            Kind::Acars => {
                split = Split::Bank(Bank::new(p.rate, ACARS_OUT, &grid(p), 6_000.0)?, p.channels.len());
                for &f in &p.channels {
                    let dec = xng_mode_acars::AcarsChannelDecoder::new(ACARS_OUT as f64, residual(p, f))?;
                    parts.push(simple_acars(dec, f));
                }
            }
            Kind::Vdl2 => {
                split = Split::Bank(Bank::new(p.rate, VDL2_OUT, &grid(p), 9_500.0)?, p.channels.len());
                for &f in &p.channels {
                    let dec = xng_mode_vdl2::Vdl2ChannelDecoder::new(VDL2_OUT as f64, residual(p, f))?;
                    parts.push(simple!(dec, f, vdl2));
                }
            }
            Kind::Adsb => {
                let f = p.center_hz;
                parts.push(Box::new(Simple {
                    dec: xng_mode_adsb::AdsbDecoder::new_live(rate)?,
                    process: move |d: &mut xng_mode_adsb::AdsbDecoder, iq: &[Iq], src: &Provenance, emit: Emit| {
                        for x in &d.process(iq) {
                            emit(xng_mode_adsb::to_message(x, f, src.clone()));
                        }
                    },
                    level: |d: &xng_mode_adsb::AdsbDecoder| d.level_dbfs(),
                }));
            }
            Kind::Uat => {
                let f = p.center_hz;
                parts.push(Box::new(Simple {
                    dec: UatDemod::default(),
                    process: move |d: &mut UatDemod, iq: &[Iq], src: &Provenance, emit: Emit| {
                        for x in &d.process(iq) {
                            emit(xng_mode_uat::to_message(x, f, src.clone()));
                        }
                    },
                    level: |d: &UatDemod| d.level_dbfs(),
                }));
            }
            _ => {
                let mut tuners = Vec::new();
                for &f in &p.channels {
                    let t = Tuning::of(p.kind, f)?;
                    let off = f as f64 - p.center_hz as f64 + t.above_hz;
                    tuners.push(Ddc::new(rate, t.rate, off, t.passband_hz)?);
                    batch = (t.rate * t.batch_s) as usize;
                    parts.push(one(p.kind, t.rate, -t.above_hz, f)?);
                }
                split = Split::Tuners(tuners);
            }
        }
        Ok(Self {
            front: Front { split, iq: Vec::new() },
            back: Back { waiting: vec![Vec::new(); parts.len()], parts, batch, source: source.clone() },
            block: Vec::new(),
        })
    }
}

/// How to bring one channel down to what its decoder runs at.
struct Tuning {
    rate: f64,
    passband_hz: f64,
    /// Where the signal's middle is above the channel's nominal frequency.
    above_hz: f64,
    batch_s: f64,
}

impl Tuning {
    fn of(kind: Kind, f: u64) -> Result<Self, String> {
        macro_rules! xng {
            ($m:ident) => {
                ($m::CHANNEL_RATE, $m::CHANNEL_PASSBAND_HZ)
            };
        }
        let (rate, passband_hz) = match kind {
            Kind::Hfdl => xng!(xng_mode_hfdl),
            Kind::Aero => xng!(xng_mode_aero),
            Kind::AeroHr => (xng_mode_aero::oqpsk::CHANNEL_RATE_HR, 6_500.0),
            Kind::Sarsat => xng!(xng_mode_sarsat),
            Kind::Dsc if vhf(f) => (xng_mode_dsc::vhf::IQ_RATE, xng_mode_dsc::vhf::PASSBAND_HZ),
            Kind::Dsc => xng!(xng_mode_dsc),
            Kind::Navtex => xng!(xng_mode_navtex),
            Kind::StdC => xng!(xng_mode_stdc),
            Kind::Aprs => xng!(xng_mode_aprs),
            Kind::Pocsag => xng!(xng_mode_pocsag),
            Kind::Flex => xng!(xng_mode_flex),
            Kind::Atcs => xng!(xng_mode_atcs),
            Kind::Ais => xng!(xng_mode_ais),
            Kind::Sonde => xng!(xng_mode_sonde),
            Kind::Vdes => xng!(xng_mode_vdes),
            Kind::Eot => xng!(xng_mode_eot),
            Kind::Acars | Kind::Vdl2 | Kind::Adsb | Kind::Uat => {
                return Err("This mode decodes the whole capture.".into())
            }
        };
        Ok(Self {
            rate,
            passband_hz,
            above_hz: if kind == Kind::Hfdl { SUBCARRIER_HZ } else { 0.0 },
            batch_s: if kind == Kind::Flex { 1.0 } else { 0.1 },
        })
    }
}

/// xng's HFDL decoder centers on this, above the channel's carrier.
const SUBCARRIER_HZ: f64 = 1_440.0;

/// Marine channel 70 and up is a different DSC from the one below 30 MHz.
fn vhf(f: u64) -> bool {
    f > 30_000_000
}

fn one(kind: Kind, rate: f64, off: f64, f: u64) -> Result<Box<dyn Channel>, String> {
    Ok(match kind {
        Kind::Hfdl => simple!(hfdl::xng::HfdlChannelDecoder::new(rate, off)?, f, hfdl),
        Kind::Aero => simple!(aero::xng::AeroChannelDecoder::new(rate, off)?, f, aero),
        Kind::AeroHr => Box::new(Simple {
            dec: AeroHr::default(),
            process: move |d: &mut AeroHr, iq: &[Iq], src: &Provenance, emit: Emit| {
                for x in &d.process(iq) {
                    emit(xng_mode_aero::to_message(x, f, d.level_dbfs(), src.clone()));
                }
            },
            level: |d: &AeroHr| d.level_dbfs(),
        }),
        Kind::Sarsat => simple!(sarsat::xng::SarsatChannelDecoder::new(rate, off)?, f, sarsat),
        Kind::Dsc if vhf(f) => simple!(dsc::xng::DscChannelDecoder::new_vhf(rate, off)?, f, dsc),
        Kind::Dsc => simple!(dsc::xng::DscChannelDecoder::new(rate, off)?, f, dsc),
        Kind::Navtex => Box::new(Simple {
            dec: Navtex::default(),
            process: move |d: &mut Navtex, iq: &[Iq], src: &Provenance, emit: Emit| {
                for x in &d.process(iq) {
                    emit(xng_mode_navtex::to_message(x, f, d.level_dbfs(), src.clone()));
                }
            },
            level: |d: &Navtex| d.level_dbfs(),
        }),
        Kind::StdC => Box::new(StdC { dec: xng_mode_stdc::StdcChannelDecoder::new(rate, off)?, f }),
        Kind::Aprs => simple!(aprs::xng::AprsChannelDecoder::new(rate, off)?, f, aprs),
        Kind::Pocsag => simple!(pocsag::xng::PocsagChannelDecoder::new_auto(rate, off)?, f, pocsag),
        Kind::Flex => Box::new(Simple {
            dec: Flex::new()?,
            process: move |d: &mut Flex, iq: &[Iq], src: &Provenance, emit: Emit| {
                for x in &d.process(iq) {
                    emit(xng_mode_flex::to_message(x, f, d.level_dbfs(), src.clone()));
                }
            },
            level: |d: &Flex| d.level_dbfs(),
        }),
        Kind::Atcs => simple!(atcs::xng::AtcsChannelDecoder::new(rate, off)?, f, atcs),
        Kind::Ais => Box::new(Simple {
            dec: xng_mode_ais::AisChannelDecoder::new(rate, off, f)?,
            process: move |d: &mut xng_mode_ais::AisChannelDecoder, iq: &[Iq], src: &Provenance, emit: Emit| {
                for (x, nmea) in d.process(iq) {
                    emit(xng_mode_ais::to_message(&x, nmea, f, d.level_dbfs(), src.clone()));
                }
            },
            level: |d: &xng_mode_ais::AisChannelDecoder| d.level_dbfs(),
        }),
        Kind::Sonde => Box::new(Simple {
            dec: Rs41::default(),
            process: move |d: &mut Rs41, iq: &[Iq], src: &Provenance, emit: Emit| {
                for x in &d.process(iq) {
                    emit(xng_mode_sonde::to_message(x, f, d.level_dbfs(), src.clone()));
                }
            },
            level: |d: &Rs41| d.level_dbfs(),
        }),
        Kind::Vdes => Box::new(Simple {
            dec: xng_mode_vdes::VdesChannelDecoder::new(rate, off)?,
            process: move |d: &mut xng_mode_vdes::VdesChannelDecoder, iq: &[Iq], src: &Provenance, emit: Emit| {
                for x in &d.process(iq) {
                    if let Some(m) = xng_mode_vdes::to_message(x, f, d.level_dbfs(), src.clone()) {
                        emit(m);
                    }
                }
            },
            level: |d: &xng_mode_vdes::VdesChannelDecoder| d.level_dbfs(),
        }),
        Kind::Eot => Box::new(Simple {
            dec: xng_mode_eot::EotChannelDecoder::new(rate, off)?,
            process: move |d: &mut xng_mode_eot::EotChannelDecoder, iq: &[Iq], src: &Provenance, emit: Emit| {
                let hot = f < 455_000_000;
                for x in &d.process(iq) {
                    emit(xng_mode_eot::to_message(x, f, d.level_dbfs(), hot, src.clone()));
                }
                for c in &d.take_commands() {
                    emit(xng_mode_eot::command_to_message(c, f, d.level_dbfs(), src.clone()));
                }
            },
            level: |d: &xng_mode_eot::EotChannelDecoder| d.level_dbfs(),
        }),
        Kind::Acars | Kind::Vdl2 | Kind::Adsb | Kind::Uat => {
            return Err("This mode decodes the whole capture.".into())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use std::sync::Arc;
    use xng_types::{AppInfo, StationIdentity};

    /// Counts samples, and 1000 for being told to finish.
    struct Count(Arc<AtomicUsize>);

    impl Channel for Count {
        fn process(&mut self, iq: &[Iq], _: &Provenance, _: Emit) {
            self.0.fetch_add(iq.len(), Relaxed);
        }
        fn level(&self) -> f32 {
            0.0
        }
        fn finish(&mut self, _: &Provenance, _: Emit) {
            self.0.fetch_add(1000, Relaxed);
        }
    }

    #[test]
    fn taking_turns_loses_nothing_that_waits_for_a_batch() {
        let heard = Arc::new(AtomicUsize::new(0));
        let source = Provenance { station: StationIdentity::new("X"), app: AppInfo::xng(), sdr: None, channel: None };
        let mut b = Back { parts: vec![Box::new(Count(heard.clone()))], waiting: vec![vec![]], batch: 100, source };
        for _ in 0..5 {
            b.process(&vec![vec![Iq::default(); 30]], &mut |_| {});
        }
        assert_eq!(heard.load(Relaxed), 120);
        b.finish(&mut |_| {});
        assert_eq!(heard.load(Relaxed), 1150, "the last 30 samples, and the decoder finished");
    }
}
