//! Native radio time-signal decoder for xng.
//!
//! "Time" is a meta-mode: the standard-frequency and time-signal stations on
//! LF (< 300 kHz) and HF (3–30 MHz). The crate decodes:
//!
//! - **WWV / WWVH** (2.5–20 MHz): the 100 Hz subcarrier BCD time code
//!   ([`wwv`], [`stations::wwv_minute`]); the station is told apart by its
//!   1000 / 1200 Hz seconds tick.
//! - **CHU** (3330 / 7850 / 14670 kHz): the Bell-103 AFSK packets in seconds
//!   31–39 ([`chu`]), timed by the 1 kHz seconds pulses.
//! - **WWVB** (60 kHz), **DCF77** (77.5 kHz), **MSF** (60 kHz) and **JJY**
//!   (40 / 60 kHz): the carrier pulse-width codes ([`stations`]).
//! - **BPM** (2.5–15 MHz) and **RWM** (4996 / 9996 / 14996 kHz): no date
//!   code, so seconds and minute sync only.
//!
//! Every keyed station runs through the same second-synchronous engine
//! ([`front`] envelopes, [`keyed`] second sync and symbol slicing). Each
//! decoded frame carries reception quality (keying SNR, symbol confidence,
//! sync strength) and, when the samples are live or the recording's start
//! time is known, a check of the local clock against the station ([`clock`]).
//!
//! [`TimeChannelDecoder`] is the channelized IQ entry point: it owns an
//! [`xng_dsp::Ddc`] that mixes a wideband capture by `freq_offset_hz` and
//! decimates to [`CHANNEL_RATE`], then runs every decoder whose station uses
//! the tuned carrier (60 kHz runs WWVB, MSF and JJY together; 10 MHz runs
//! WWV/WWVH and BPM). [`to_message`] normalizes a frame onto the
//! [`xng_types`] bus.
//!
//! Formats are from the operators' published descriptions (PROVENANCE.md).

pub mod audio;
pub mod catalog;
pub mod chu;
pub mod clock;
pub mod front;
pub mod keyed;
pub mod modulate;
pub mod stations;
pub mod wwv;

use chrono::{DateTime, TimeZone, Utc};
use num_complex::Complex;
use std::collections::VecDeque;
use std::time::SystemTime;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

use front::{Front, Source, DECIM};
use keyed::{Chain, Family, Layout, SecondSym};

/// Channel sample rate after the DDC. 12 kHz carries the CHU AFSK tones
/// (40 samples/bit at 300 baud), the 1000/1200 Hz ticks and the 100 Hz
/// subcarrier, and decimates to the 1 kHz keying envelopes by 12.
pub const CHANNEL_RATE: f64 = 12_000.0;
/// One-sided DDC passband: the full AM audio of the HF stations.
pub const CHANNEL_PASSBAND_HZ: f64 = 5_000.0;

/// The decoders this crate runs, one per station family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimeDecoder {
    /// CHU AFSK packets (+ 1 kHz seconds pulses for timing).
    Chu,
    /// WWV/WWVH 100 Hz subcarrier BCD.
    Wwv,
    Wwvb,
    Dcf77,
    Msf,
    Jjy,
    /// Seconds and minute sync only.
    Bpm,
    Rwm,
}

impl TimeDecoder {
    pub fn as_str(self) -> &'static str {
        match self {
            TimeDecoder::Chu => "chu",
            TimeDecoder::Wwv => "wwv",
            TimeDecoder::Wwvb => "wwvb",
            TimeDecoder::Dcf77 => "dcf77",
            TimeDecoder::Msf => "msf",
            TimeDecoder::Jjy => "jjy",
            TimeDecoder::Bpm => "bpm",
            TimeDecoder::Rwm => "rwm",
        }
    }

    fn from_catalog(d: catalog::Decoder) -> Option<Self> {
        Some(match d {
            catalog::Decoder::Chu => TimeDecoder::Chu,
            catalog::Decoder::Wwv => TimeDecoder::Wwv,
            catalog::Decoder::Wwvb => TimeDecoder::Wwvb,
            catalog::Decoder::Dcf77 => TimeDecoder::Dcf77,
            catalog::Decoder::Msf => TimeDecoder::Msf,
            catalog::Decoder::Jjy => TimeDecoder::Jjy,
            catalog::Decoder::Bpm => TimeDecoder::Bpm,
            catalog::Decoder::Rwm => TimeDecoder::Rwm,
            catalog::Decoder::None => return None,
        })
    }

    /// The keyed layout(s) this decoder runs.
    fn layouts(self) -> &'static [Layout] {
        match self {
            TimeDecoder::Chu => &[keyed::CHU_TICKS],
            TimeDecoder::Wwv => &[keyed::WWV],
            TimeDecoder::Wwvb => &[keyed::WWVB],
            TimeDecoder::Dcf77 => &[keyed::DCF77],
            TimeDecoder::Msf => &[keyed::MSF],
            TimeDecoder::Jjy => &[keyed::JJY],
            TimeDecoder::Bpm => &[keyed::BPM],
            TimeDecoder::Rwm => &[keyed::RWM],
        }
    }

    /// Catalog name of the station (WWV/WWVH are told apart later).
    fn station_name(self) -> &'static str {
        match self {
            TimeDecoder::Chu => "CHU",
            TimeDecoder::Wwv => "WWV",
            TimeDecoder::Wwvb => "WWVB",
            TimeDecoder::Dcf77 => "DCF77",
            TimeDecoder::Msf => "MSF",
            TimeDecoder::Jjy => "JJY",
            TimeDecoder::Bpm => "BPM",
            TimeDecoder::Rwm => "RWM",
        }
    }
}

/// Every decoder whose station transmits on `freq_hz` (within ±2 kHz on HF,
/// ±200 Hz on LF), in catalog order. 60 kHz gives WWVB, MSF and JJY.
pub fn decoders_for_carrier(freq_hz: u64) -> Vec<TimeDecoder> {
    let tol = if freq_hz < 300_000 { 200 } else { 2_000 };
    let mut out = Vec::new();
    for st in catalog::CATALOG {
        if !matches!(st.capability, catalog::Capability::Decode | catalog::Capability::Sync) {
            continue;
        }
        if st.carriers.iter().any(|&c| (c as i64 - freq_hz as i64).unsigned_abs() <= tol) {
            if let Some(d) = TimeDecoder::from_catalog(st.decoder) {
                if !out.contains(&d) {
                    out.push(d);
                }
            }
        }
    }
    out
}

/// The first decoder for a carrier (see [`decoders_for_carrier`]).
pub fn decoder_for_carrier(freq_hz: u64) -> Option<TimeDecoder> {
    decoders_for_carrier(freq_hz).into_iter().next()
}

/// What a frame reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// A decoded time code (full or partial date and time).
    Time,
    /// A minute marker from a station with no date code (BPM, RWM): the
    /// clock check is then to the minute, not the date.
    MinuteSync,
}

/// Local clock against the station.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockCheck {
    /// Local clock minus station time at the receiver, milliseconds
    /// (positive = local clock ahead). For [`FrameKind::MinuteSync`] frames
    /// this is modulo one minute.
    pub offset_ms: f64,
    /// Propagation delay allowed for, milliseconds (0 when the receiver
    /// position is unknown).
    pub propagation_ms: f64,
    pub propagation_model: &'static str,
    pub reference: clock::Reference,
}

/// One decoded time frame.
#[derive(Debug, Clone, PartialEq)]
pub struct TimeFrame {
    /// Station ("WWV", "WWVH", "CHU", "WWVB", "DCF77", "MSF", "JJY", "BPM", "RWM").
    pub station: String,
    pub kind: FrameKind,
    /// UTC at the top of the decoded minute (or the CHU second), when the
    /// date is complete.
    pub utc: Option<DateTime<Utc>>,
    pub day_of_year: Option<u16>,
    pub year: Option<u16>,
    pub hour: Option<u8>,
    pub minute: Option<u8>,
    pub second: Option<u8>,
    /// DUT1 (UT1 − UTC) in seconds, where broadcast.
    pub dut1_s: Option<f32>,
    pub leap_pending: bool,
    /// Daylight-saving indicator (station-specific raw value or bit).
    pub dst: Option<i64>,
    /// Validity gate: parity (DCF77, MSF, JJY), redundancy (CHU) or two
    /// consecutive minutes that agree (WWV, WWVB, which carry no parity).
    pub valid: bool,
    /// The previous minute from this station decoded to one minute earlier.
    pub confirmed: bool,
    pub parity_ok: Option<bool>,
    /// 0..1 mean symbol confidence over the frame (CHU: redundancy + framing).
    pub sync_confidence: f32,
    /// Keying SNR (pulse depth over noise), dB.
    pub snr_db: Option<f32>,
    /// Second-sync edge strength (edge over noise in the folded envelope).
    pub sync_strength: Option<f32>,
    pub clock: Option<ClockCheck>,
    /// Station-specific fields (time zone, local time, weekday, flags).
    pub extra: serde_json::Map<String, serde_json::Value>,
    pub decoder: TimeDecoder,
}

impl TimeFrame {
    fn new(station: &str, decoder: TimeDecoder, kind: FrameKind) -> Self {
        Self {
            station: station.to_string(),
            kind,
            utc: None,
            day_of_year: None,
            year: None,
            hour: None,
            minute: None,
            second: None,
            dut1_s: None,
            leap_pending: false,
            dst: None,
            valid: false,
            confirmed: false,
            parity_ok: None,
            sync_confidence: 0.0,
            snr_db: None,
            sync_strength: None,
            clock: None,
            extra: serde_json::Map::new(),
            decoder,
        }
    }

    fn set_utc(&mut self, utc: DateTime<Utc>) {
        use chrono::{Datelike, Timelike};
        self.utc = Some(utc);
        self.year = Some(utc.year() as u16);
        self.day_of_year = Some(utc.ordinal() as u16);
        self.hour = Some(utc.hour() as u8);
        self.minute = Some(utc.minute() as u8);
        self.second = Some(utc.second() as u8);
    }
}

/// One keyed chain and its decode memory.
struct Lane {
    decoder: TimeDecoder,
    chain: Chain,
    /// Last decode: (UTC, envelope index of that minute's start).
    last: Option<(DateTime<Utc>, f64)>,
    /// Envelope index of the last frame emitted (one per minute).
    last_emit: f64,
}

/// CHU AFSK state: a rolling audio window scanned once per new block.
struct ChuAfsk {
    audio: Vec<f32>,
    /// Absolute channel-sample index of `audio[0]`.
    base: u64,
    /// Starts before this absolute index were already tried.
    scanned_to: u64,
    dc: f32,
    year: Option<u16>,
    dut1_s: Option<f32>,
    leap_pending: bool,
}

/// Decodes one time-signal channel out of a wideband (or channel-rate) capture.
pub struct TimeChannelDecoder {
    ddc: Option<Ddc>,
    channel_buf: Vec<Complex<f32>>,
    front: Front,
    lanes: Vec<Lane>,
    chu: Option<ChuAfsk>,
    /// WWV vs WWVH tick folds (1000 Hz, 1200 Hz), when WWV runs.
    tick_folds: Option<[Vec<f32>; 2]>,
    level: f32,
    /// Channel samples consumed so far.
    chan_abs: u64,
    /// Envelope samples produced so far.
    env_abs: u64,
    clock: clock::Clock,
    carrier_hz: u64,
    receiver: Option<(f64, f64)>,
    seen: VecDeque<String>,
}

/// Channel power smoothing factor for the level estimate.
const LEVEL_ALPHA: f32 = 0.002;
/// Seconds of CHU audio kept beyond one packet.
const CHU_KEEP_S: f64 = 0.6;
/// BPM's seconds are sent 20 ms ahead of UTC (NTSC).
const BPM_ADVANCE_MS: f64 = 20.0;

impl TimeChannelDecoder {
    /// `input_rate` is any capture rate ≥ [`CHANNEL_RATE`]; `freq_offset_hz`
    /// is the station carrier relative to the capture center.
    pub fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        let ddc = if (input_rate - CHANNEL_RATE).abs() < 1e-6 && freq_offset_hz.abs() < 1e-6 {
            None
        } else {
            Some(Ddc::new(input_rate, CHANNEL_RATE, freq_offset_hz, CHANNEL_PASSBAND_HZ)?)
        };
        let mut d = Self {
            ddc,
            channel_buf: Vec::new(),
            front: Front::new(&[]),
            lanes: Vec::new(),
            chu: None,
            tick_folds: None,
            level: 0.0,
            chan_abs: 0,
            env_abs: 0,
            clock: clock::Clock::new(CHANNEL_RATE),
            carrier_hz: 0,
            receiver: None,
            seen: VecDeque::new(),
        };
        // Without a carrier, run the two flagship HF decoders.
        d.set_decoders(&[TimeDecoder::Chu, TimeDecoder::Wwv]);
        Ok(d)
    }

    /// Run the decoders for the tuned carrier (see [`decoders_for_carrier`]).
    pub fn with_carrier(mut self, carrier_hz: u64) -> Self {
        self.carrier_hz = carrier_hz;
        let ds = decoders_for_carrier(carrier_hz);
        if !ds.is_empty() {
            self.set_decoders(&ds);
        }
        self
    }

    /// Run exactly one decoder.
    pub fn set_decoder(&mut self, d: TimeDecoder) {
        self.set_decoders(&[d]);
    }

    /// Run these decoders.
    pub fn set_decoders(&mut self, ds: &[TimeDecoder]) {
        let mut sources: Vec<Source> = Vec::new();
        self.lanes.clear();
        for &d in ds {
            for l in d.layouts() {
                sources.push(l.source);
                self.lanes.push(Lane { decoder: d, chain: Chain::new(*l), last: None, last_emit: f64::NEG_INFINITY });
            }
        }
        self.chu = ds.contains(&TimeDecoder::Chu).then(|| ChuAfsk {
            audio: Vec::new(),
            base: self.chan_abs,
            scanned_to: 0,
            dc: 0.0,
            year: None,
            dut1_s: None,
            leap_pending: false,
        });
        if ds.contains(&TimeDecoder::Wwv) {
            sources.push(Source::Tick1000);
            sources.push(Source::Tick1200);
            self.tick_folds = Some([vec![0.0; 1000], vec![0.0; 1000]]);
        } else {
            self.tick_folds = None;
        }
        self.front = Front::new(&sources);
    }

    /// Receiver position (degrees), for the propagation delay in the clock check.
    pub fn set_receiver_position(&mut self, lat: f64, lon: f64) {
        self.receiver = Some((lat, lon));
    }

    /// Wall-clock time of the first sample, for recordings: enables the
    /// clock check when replaying a file.
    pub fn set_stream_start(&mut self, t: SystemTime) {
        self.clock.set_stream_start(t);
    }

    /// Keying SNR (dB) of the best-locked chain, if any is locked.
    pub fn snr_db(&self) -> Option<f32> {
        self.lanes
            .iter()
            .filter(|l| l.chain.sync.phase.is_some() && l.chain.snr_db.is_finite())
            .map(|l| l.chain.snr_db)
            .fold(None, |a: Option<f32>, x| Some(a.map_or(x, |a| a.max(x))))
    }

    /// Feed capture IQ; returns newly completed time frames.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<TimeFrame> {
        self.process_at(input, SystemTime::now())
    }

    /// [`process`](Self::process) with an explicit arrival time for the block.
    pub fn process_at(&mut self, input: &[Complex<f32>], now: SystemTime) -> Vec<TimeFrame> {
        let mut channel = std::mem::take(&mut self.channel_buf);
        let ch: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                channel.clear();
                ddc.process(input, &mut channel);
                &channel
            }
            None => input,
        };
        for &x in ch {
            self.level += LEVEL_ALPHA * (x.norm_sqr() - self.level);
        }
        let chan0 = self.chan_abs;
        self.chan_abs += ch.len() as u64;
        self.clock.note(self.chan_abs, now);

        let mut out = Vec::new();
        if self.chu.is_some() {
            out.extend(self.scan_chu(ch, chan0));
        }
        self.front.process(ch);
        self.channel_buf = channel;

        // Envelope samples produced by this block (all sources step together).
        let env0 = self.env_abs;
        let n_env = Source::ALL
            .iter()
            .filter(|s| self.front.wants(**s))
            .map(|s| self.front.env(*s).len())
            .max()
            .unwrap_or(0);
        self.env_abs += n_env as u64;

        if let Some(folds) = &mut self.tick_folds {
            for (k, src) in [Source::Tick1000, Source::Tick1200].iter().enumerate() {
                for (i, &e) in self.front.env(*src).iter().enumerate() {
                    let b = ((env0 + i as u64) % 1000) as usize;
                    folds[k][b] += (e - folds[k][b]) / 16.0;
                }
            }
        }

        for li in 0..self.lanes.len() {
            let src = self.lanes[li].chain.layout.source;
            let env: Vec<f32> = self.front.env(src).to_vec();
            // Half a second at a time, so each second is framed before the
            // chain's history moves on (long blocks hold minutes of audio).
            for (k, part) in env.chunks(500).enumerate() {
                let syms = self.lanes[li].chain.push(env0 + 500 * k as u64, part);
                for s in syms {
                    out.extend(self.on_second(li, s));
                }
            }
        }
        self.front.drain();

        let mut fresh = Vec::new();
        for f in out {
            // Minute syncs carry no time to repeat; each is a new minute.
            if f.kind == FrameKind::MinuteSync {
                fresh.push(f);
                continue;
            }
            let key = frame_key(&f);
            if !self.seen.contains(&key) {
                if self.seen.len() >= 64 {
                    self.seen.pop_front();
                }
                self.seen.push_back(key);
                fresh.push(f);
            }
        }
        fresh
    }

    /// A new second was sliced on lane `li`: try to frame a minute.
    fn on_second(&mut self, li: usize, s: SecondSym) -> Vec<TimeFrame> {
        let lane = &self.lanes[li];
        if std::env::var_os("XNG_TIME_DEBUG").is_some() {
            eprintln!(
                "{:?} sec {} start {:.1} code {} conf {:.2} snr {:.1} phase {:?} str {:.1}",
                lane.decoder, s.index, s.start, s.code, s.conf, s.snr_db, lane.chain.sync.phase, lane.chain.sync.strength
            );
        }
        let fam = lane.chain.layout.family;
        match fam {
            Family::Bpm | Family::Rwm | Family::ChuTicks => {
                if s.code != keyed::T_MINUTE && s.code != keyed::T_HOUR {
                    return Vec::new();
                }
                if fam == Family::ChuTicks || s.conf < 0.3 {
                    return Vec::new();
                }
                // BPM shares WWV's carriers: stay quiet while WWV decodes.
                if fam == Family::Bpm && self.recent_wwv(s.start) {
                    return Vec::new();
                }
                let mut f = TimeFrame::new(lane.decoder.station_name(), lane.decoder, FrameKind::MinuteSync);
                f.second = Some(0);
                f.valid = true;
                f.sync_confidence = s.conf;
                self.fill_quality(li, &mut f, &[s]);
                let advance = if fam == Family::Bpm { BPM_ADVANCE_MS } else { 0.0 };
                f.clock = self.check_minute(lane_station(&self.lanes[li]), s.start, advance);
                return vec![f];
            }
            _ => {}
        }
        let Some(run) = self.lanes[li].chain.run_ending(s.index, 60) else {
            return Vec::new();
        };
        let mut codes: Vec<u8> = run.iter().map(|x| x.code).collect();
        if fam == Family::Wwv && codes[0] == keyed::HOLE {
            // Only second 0 is a hole: a faded data second or marker takes
            // its runner-up symbol. A wrong guess fails the confirmation by
            // the previous minute.
            for (i, x) in run.iter().enumerate().skip(1) {
                if x.code == keyed::HOLE {
                    codes[i] = x.alt;
                }
            }
        }
        let year_hint = self.lanes[li].last.map(|(u, _)| chrono::Datelike::year(&u));
        let dec = match fam {
            Family::Wwv => stations::wwv_minute(&codes),
            Family::Wwvb => stations::wwvb(&codes),
            Family::Dcf77 => stations::dcf77(&codes),
            Family::Msf => stations::msf(&codes),
            Family::Jjy => stations::jjy(&codes, year_hint),
            _ => None,
        };
        let Some(d) = dec else {
            return Vec::new();
        };
        let start = if d.at_index == 0 { run[0].start } else { run[59].start + 1000.0 };
        let lane = &mut self.lanes[li];
        if start - lane.last_emit < 30_000.0 {
            return Vec::new();
        }
        lane.last_emit = start;
        let confirmed = lane.last.is_some_and(|(u, e)| {
            let dt_ms = (d.utc - u).num_milliseconds() as f64;
            (dt_ms - (start - e)).abs() < 1_500.0 && dt_ms > 0.0
        });
        lane.last = Some((d.utc, start));
        let decoder = lane.decoder;

        let mut station = decoder.station_name().to_string();
        if decoder == TimeDecoder::Wwv {
            station = self.wwv_label().to_string();
        }
        let mut f = TimeFrame::new(&station, decoder, FrameKind::Time);
        f.set_utc(d.utc);
        f.dut1_s = d.dut1_s;
        f.leap_pending = d.leap_pending;
        f.parity_ok = d.parity_ok;
        f.confirmed = confirmed;
        f.valid = d.parity_ok == Some(true) || confirmed;
        f.extra = d.extra;
        if let Some(v) = f.extra.get("dst1").and_then(|v| v.as_bool()) {
            f.dst = Some(v as i64);
        }
        f.sync_confidence = run.iter().map(|x| x.conf).sum::<f32>() / run.len() as f32;
        self.fill_quality(li, &mut f, &run);
        // A clock check needs a time we trust.
        if f.valid {
            f.clock = self.check_time(&station, start, d.utc, 0.0);
        }
        vec![f]
    }

    fn recent_wwv(&self, env_now: f64) -> bool {
        self.lanes
            .iter()
            .any(|l| l.decoder == TimeDecoder::Wwv && l.last.is_some_and(|(_, e)| env_now - e < 180_000.0))
    }

    fn fill_quality(&self, li: usize, f: &mut TimeFrame, run: &[SecondSym]) {
        let ch = &self.lanes[li].chain;
        f.snr_db = ch.snr_db.is_finite().then_some(ch.snr_db);
        f.sync_strength = Some(ch.sync.strength);
        let min_conf = run.iter().map(|x| x.conf).fold(1.0f32, f32::min);
        f.extra.insert("symbol_confidence_min".into(), serde_json::json!(round3(min_conf)));
        f.extra.insert("seconds".into(), run.len().into());
    }

    /// WWV (1000 Hz tick) or WWVH (1200 Hz tick), from the tick folds.
    fn wwv_label(&self) -> &'static str {
        let Some(folds) = &self.tick_folds else {
            return "WWV";
        };
        let contrast = |f: &Vec<f32>| {
            let mx = f.iter().cloned().fold(0.0f32, f32::max);
            let mut v = f.clone();
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            mx - v[v.len() / 2]
        };
        let (a, b) = (contrast(&folds[0]), contrast(&folds[1]));
        if b > a * 1.5 {
            "WWVH"
        } else {
            "WWV"
        }
    }

    fn propagation(&self, station: &str) -> (f64, &'static str) {
        let Some(rx) = self.receiver else {
            return (0.0, "unknown");
        };
        let Some(st) = catalog::by_name(station) else {
            return (0.0, "unknown");
        };
        let site = st.site(self.carrier_hz);
        clock::propagation_ms(site, rx, self.carrier_hz.max(1))
    }

    /// Clock check against a full UTC at envelope index `env`.
    fn check_time(&self, station: &str, env: f64, utc: DateTime<Utc>, advance_ms: f64) -> Option<ClockCheck> {
        let (wall, reference) = self.clock.wall_at(env * DECIM as f64)?;
        let (prop, model) = self.propagation(station);
        let offset = clock::epoch_ms(wall) - (clock::utc_ms(utc) - advance_ms + prop);
        Some(ClockCheck { offset_ms: round3f(offset), propagation_ms: round3f(prop), propagation_model: model, reference })
    }

    /// Clock check against a minute marker at envelope index `env` (offset
    /// modulo one minute).
    fn check_minute(&self, station: &str, env: f64, advance_ms: f64) -> Option<ClockCheck> {
        let (wall, reference) = self.clock.wall_at(env * DECIM as f64)?;
        let (prop, model) = self.propagation(station);
        let ms = clock::epoch_ms(wall) - prop + advance_ms;
        let off = ms.rem_euclid(60_000.0);
        let off = if off > 30_000.0 { off - 60_000.0 } else { off };
        Some(ClockCheck { offset_ms: round3f(off), propagation_ms: round3f(prop), propagation_model: model, reference })
    }

    /// CHU AFSK: append this block's audio and decode packets whose 110 bits
    /// are now complete.
    fn scan_chu(&mut self, ch: &[Complex<f32>], chan0: u64) -> Vec<TimeFrame> {
        let sr = CHANNEL_RATE;
        let spb = sr / chu::BAUD;
        let field_samples = (chu::PACKET_BITS as f64 * spb).ceil() as usize;
        let Some(st) = self.chu.as_mut() else {
            return Vec::new();
        };
        if st.audio.is_empty() {
            st.base = chan0;
        }
        for &x in ch {
            let env = x.norm();
            st.dc += 0.001 * (env - st.dc);
            st.audio.push(if st.dc > 1e-9 { env / st.dc - 1.0 } else { 0.0 });
        }
        let starts = chu_start_candidates(&st.audio);
        let mut packets = Vec::new();
        for start in starts {
            let abs = st.base + start as u64;
            if abs < st.scanned_to || start + field_samples > st.audio.len() {
                continue;
            }
            let bits = chu::afsk_bits(&st.audio, sr, start as f64, chu::PACKET_BITS);
            let chars = chu::read_chars(&bits);
            if chars.len() != chu::PACKET_BYTES {
                continue;
            }
            let bytes: Vec<u8> = chars.iter().map(|c| c.byte).collect();
            let framing = chars.iter().filter(|c| c.framing_ok).count();
            if let Some(pkt) = chu::parse_packet(&bytes) {
                packets.push((pkt, framing, abs));
            }
        }
        let len = st.audio.len();
        st.scanned_to = st.scanned_to.max(st.base + len.saturating_sub(field_samples) as u64);
        let keep = field_samples + (CHU_KEEP_S * sr) as usize;
        if len > keep {
            st.audio.drain(..len - keep);
            st.base += (len - keep) as u64;
        }

        let mut out = Vec::new();
        for (pkt, framing, abs) in packets {
            if let Some(f) = self.chu_frame(&pkt, framing, abs) {
                out.push(f);
            }
        }
        out
    }

    fn chu_frame(&mut self, pkt: &chu::ChuPacket, framing: usize, start_abs: u64) -> Option<TimeFrame> {
        let fields = pkt.format?;
        if !pkt.redundancy_ok {
            return None;
        }
        let framing_conf = framing as f32 / chu::PACKET_BYTES as f32;
        let mut f = TimeFrame::new("CHU", TimeDecoder::Chu, FrameKind::Time);
        f.valid = pkt.redundancy_ok;
        f.sync_confidence = if pkt.redundancy_ok { 0.5 + 0.5 * framing_conf } else { 0.4 * framing_conf };
        let st = self.chu.as_mut()?;
        match fields {
            chu::ChuFormatFields::B { year, dut1_s, tai_minus_utc, leap_pending, dst_code } => {
                if pkt.redundancy_ok {
                    st.year = Some(year);
                    st.dut1_s = Some(dut1_s);
                    st.leap_pending = leap_pending;
                }
                f.year = Some(year);
                f.dut1_s = Some(dut1_s);
                f.leap_pending = leap_pending;
                f.dst = Some(dst_code as i64);
                f.extra.insert("tai_minus_utc".into(), tai_minus_utc.into());
                f.extra.insert("format".into(), "B".into());
            }
            chu::ChuFormatFields::A { day_of_year, hour, minute, second } => {
                f.day_of_year = Some(day_of_year);
                f.hour = Some(hour);
                f.minute = Some(minute);
                f.second = Some(second);
                f.dut1_s = st.dut1_s;
                f.leap_pending = st.leap_pending;
                f.extra.insert("format".into(), "A".into());
                if let Some(y) = st.year {
                    if let Some(utc) = utc_from_doy(y, day_of_year, hour, minute, second) {
                        f.set_utc(utc);
                        // The packet starts 133.3 ms after its second's tick;
                        // snap to the tick phase when the 1 kHz pulses lock.
                        let pkt_env = start_abs as f64 / DECIM as f64;
                        let mut sec_env = pkt_env - 133.3;
                        if let Some(phase) = self
                            .lanes
                            .iter()
                            .find(|l| l.chain.layout.family == Family::ChuTicks)
                            .and_then(|l| l.chain.sync.phase)
                        {
                            let k = ((sec_env - phase) / 1000.0).round();
                            sec_env = phase + k * 1000.0;
                        }
                        f.clock = self.check_time("CHU", sec_env, utc, 0.0);
                    }
                }
            }
        }
        if let Some(l) = self.lanes.iter().find(|l| l.chain.layout.family == Family::ChuTicks) {
            f.snr_db = l.chain.snr_db.is_finite().then_some(l.chain.snr_db);
            f.sync_strength = Some(l.chain.sync.strength);
        }
        Some(f)
    }

    /// Smoothed channel power in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }
}

fn lane_station(l: &Lane) -> &'static str {
    l.decoder.station_name()
}

/// Falling MARK→SPACE edges in CHU AFSK audio: candidate UART start bits.
fn chu_start_candidates(audio: &[f32]) -> Vec<usize> {
    let sr = CHANNEL_RATE;
    let spb = sr / chu::BAUD;
    let win = (spb * 0.5).round().max(1.0) as usize;
    let mut bp = audio::Biquad::bandpass(chu::CENTER_HZ, 6.0, sr);
    let filt = bp.filter(audio);
    let mut prev_mark = true;
    let mut cands = Vec::new();
    let step = (win / 2).max(1);
    let mut i = 0;
    while i + win <= filt.len() {
        let mut g_m = audio::Goertzel::new(chu::MARK_HZ, sr);
        let mut g_s = audio::Goertzel::new(chu::SPACE_HZ, sr);
        for &s in &filt[i..i + win] {
            g_m.add(s);
            g_s.add(s);
        }
        let mark = g_m.power() >= g_s.power();
        if prev_mark && !mark {
            cands.push(i);
        }
        prev_mark = mark;
        i += step;
    }
    cands.dedup_by(|a, b| (*a as i64 - *b as i64).abs() < (spb as i64));
    cands
}

fn round3(x: f32) -> f32 {
    (x * 1000.0).round() / 1000.0
}
fn round3f(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Dedup / identity key for a decoded frame.
fn frame_key(f: &TimeFrame) -> String {
    format!(
        "{}|{:?}|{:?}|{:?}|{:?}:{:?}:{:?}|{:?}|{}",
        f.station,
        f.kind,
        f.year,
        f.day_of_year,
        f.hour,
        f.minute,
        f.second,
        f.decoder,
        f.clock.map(|c| (c.offset_ms / 1000.0).round() as i64).unwrap_or(0)
    )
}

/// Build a UTC `DateTime` from year + day-of-year + h:m:s.
fn utc_from_doy(year: u16, doy: u16, h: u8, m: u8, s: u8) -> Option<DateTime<Utc>> {
    use chrono::Datelike;
    let jan1 = chrono::NaiveDate::from_ymd_opt(year as i32, 1, 1)?;
    let date = jan1.with_ordinal(doy as u32)?;
    let time = chrono::NaiveTime::from_hms_opt(h as u32, m as u32, s as u32)?;
    Some(Utc.from_utc_datetime(&date.and_time(time)))
}

/// Convert a decoded time frame into the normalized bus message.
///
/// `details` carries the station, decoder, kind (`time` / `minute_sync`), the
/// decoded UTC and fields, DUT1 and leap/DST flags, the validity gates
/// (`valid`, `confirmed`, `parity_ok`), reception quality (`snr_db`,
/// `sync_confidence`, `sync_strength`, `symbol_confidence_min`), the clock
/// check (`clock_offset_ms`, `propagation_ms`, `propagation_model`,
/// `clock_reference`) and station-specific extras. `decode.crc_ok` is
/// `valid`.
pub fn to_message(f: &TimeFrame, frequency_hz: u64, level_dbfs: f32, source: Provenance) -> Message {
    use serde_json::json;
    let mut details = serde_json::Map::new();
    details.insert("station".into(), f.station.clone().into());
    details.insert("decoder".into(), f.decoder.as_str().into());
    details.insert(
        "kind".into(),
        match f.kind {
            FrameKind::Time => "time",
            FrameKind::MinuteSync => "minute_sync",
        }
        .into(),
    );
    if let Some(utc) = f.utc {
        details.insert("utc".into(), utc.to_rfc3339().into());
    }
    if let Some(y) = f.year {
        details.insert("year".into(), y.into());
    }
    if let Some(d) = f.day_of_year {
        details.insert("day_of_year".into(), d.into());
    }
    if let Some(h) = f.hour {
        details.insert("hour".into(), h.into());
    }
    if let Some(m) = f.minute {
        details.insert("minute".into(), m.into());
    }
    if let Some(s) = f.second {
        details.insert("second".into(), s.into());
    }
    if let Some(dut1) = f.dut1_s {
        details.insert("dut1_s".into(), json!(dut1));
    }
    details.insert("leap_pending".into(), f.leap_pending.into());
    if let Some(dst) = f.dst {
        details.insert("dst".into(), dst.into());
    }
    details.insert("valid".into(), f.valid.into());
    details.insert("confirmed".into(), f.confirmed.into());
    if let Some(p) = f.parity_ok {
        details.insert("parity_ok".into(), p.into());
    }
    details.insert("sync_confidence".into(), json!(round3(f.sync_confidence)));
    if let Some(s) = f.snr_db {
        details.insert("snr_db".into(), json!((s * 10.0).round() / 10.0));
    }
    if let Some(s) = f.sync_strength {
        details.insert("sync_strength".into(), json!((s * 10.0).round() / 10.0));
    }
    if let Some(c) = f.clock {
        details.insert("clock_offset_ms".into(), json!(c.offset_ms));
        details.insert("propagation_ms".into(), json!(c.propagation_ms));
        details.insert("propagation_model".into(), c.propagation_model.into());
        details.insert("clock_reference".into(), c.reference.as_str().into());
    }
    for (k, v) in &f.extra {
        details.entry(k.clone()).or_insert(v.clone());
    }

    Message {
        mode: Mode::Time,
        timestamp: Utc::now(),
        frequency_hz,
        signal: SignalQuality { rssi_db: Some(level_dbfs), snr_db: f.snr_db, ..Default::default() },
        decode: DecodeQuality { crc_ok: f.valid, fec_corrected: None, errors: None },
        body: MessageBody::Time { station: f.station.clone(), details: serde_json::Value::Object(details) },
        raw: None,
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_rate_is_integer_bit_multiple() {
        let spb = CHANNEL_RATE / chu::BAUD;
        assert_eq!(spb.fract(), 0.0, "{spb} samples/bit");
        // Output rate must carry the two-sided passband (Nyquist).
        let min_rate = 2.0 * CHANNEL_PASSBAND_HZ;
        assert!(CHANNEL_RATE >= min_rate, "{CHANNEL_RATE} < {min_rate}");
    }

    #[test]
    fn carrier_selects_decoder() {
        assert_eq!(decoder_for_carrier(7_850_000), Some(TimeDecoder::Chu));
        assert_eq!(decoder_for_carrier(3_330_000), Some(TimeDecoder::Chu));
        assert_eq!(decoder_for_carrier(10_000_000), Some(TimeDecoder::Wwv)); // WWV
        assert_eq!(decoder_for_carrier(15_000_000), Some(TimeDecoder::Wwv));
        // RWM 9996 kHz is 4 kHz from WWV 10 MHz: the ±2 kHz tolerance must
        // not snap it to WWV.
        assert_eq!(decoders_for_carrier(9_996_000), vec![TimeDecoder::Rwm]);
        assert_eq!(decoders_for_carrier(10_000_000), vec![TimeDecoder::Wwv, TimeDecoder::Bpm]);
        assert_eq!(
            decoders_for_carrier(60_000),
            vec![TimeDecoder::Wwvb, TimeDecoder::Msf, TimeDecoder::Jjy]
        );
        assert_eq!(decoders_for_carrier(77_500), vec![TimeDecoder::Dcf77]);
        assert_eq!(decoders_for_carrier(40_000), vec![TimeDecoder::Jjy]);
        assert_eq!(decoder_for_carrier(146_000_000), None); // nothing here
    }

    #[test]
    fn utc_from_doy_builds_date() {
        // 2026 is not a leap year: doy 159 = June 8.
        let dt = utc_from_doy(2026, 159, 12, 34, 0).unwrap();
        assert_eq!(dt.to_rfc3339(), "2026-06-08T12:34:00+00:00");
    }
}
