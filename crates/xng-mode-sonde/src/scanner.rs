//! Radiosonde band detector: watches the whole part of the 400–406 MHz
//! sonde band that the capture holds, finds sonde-shaped signals in an
//! averaged spectrum, and opens a [`SondeChannelDecoder`] on each one while
//! it is there. Channels close again when the sonde goes quiet, so the
//! decoders only cost CPU while a balloon is up.
//!
//! The radio never retunes: the detector reads the same samples as every
//! other decoder sharing the capture, so it needs no separate scan radio and
//! sees a new sonde within about a second instead of waiting for a sweep.
//!
//! Detection (all times run on the sample clock, so a file replays the same
//! way as a live radio):
//!
//! 1. Every [`ScanConfig::interval_s`] the windowed power spectra of a few
//!    FFT frames spread over the interval are averaged (bins about 1.2 kHz
//!    wide).
//! 2. The noise floor is the median bin inside the band and the usable part
//!    of the capture. Runs of bins at least [`ScanConfig::threshold_db`]
//!    above it are signals. One whose bins within 6 dB of its top span less
//!    than [`ScanConfig::min_width_hz`] (carriers, spurs, however strong) or
//!    whose run spans more than [`ScanConfig::max_width_hz`] is not a sonde.
//! 3. A signal seen in [`ScanConfig::confirm`] spectra (not necessarily
//!    back to back: RS41 frames are bursts) opens a decoder at its center,
//!    strongest first, up to [`ScanConfig::max_channels`].
//! 4. A decoder that never decodes a frame within
//!    [`ScanConfig::no_decode_s`] is closed and its frequency skipped for
//!    [`ScanConfig::temp_lockout_s`] (interference, other services). One
//!    that did decode is closed when it has had no frame for
//!    [`ScanConfig::lost_s`] and no signal for [`SIGNAL_GONE_S`], or no
//!    frame for [`ScanConfig::stale_s`] whatever the spectrum shows. One
//!    whose sonde turns out to be encrypted (RS41-SGM) is closed and skipped
//!    for [`ScanConfig::encrypted_lockout_s`].
//!
//! Lockouts from the configuration are never opened; pinned frequencies
//! (channels a session decodes all the time) are left to their own decoder.

use crate::{SondeChannelDecoder, SondeFrame};
use num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use serde::Serialize;
use std::sync::Arc;

/// Default sonde band (Hz).
pub const BAND_LO_HZ: u64 = 400_000_000;
pub const BAND_HI_HZ: u64 = 406_000_000;
/// Target FFT bin width (Hz).
const BIN_HZ: f64 = 1_200.0;
/// FFT frames averaged per spectrum.
const FRAMES_PER_SPECTRUM: usize = 24;
/// Part of the capture clear of the anti-alias roll-off at its edges.
const USABLE: f64 = 0.8;
/// A decoded channel whose signal has been gone this long can close once
/// [`ScanConfig::lost_s`] has passed without a frame.
pub const SIGNAL_GONE_S: f64 = 10.0;
/// Two signals closer than this are the same sonde (Hz).
const SAME_SIGNAL_HZ: f64 = 8_000.0;
/// Smoothing width (Hz) and threshold (dB over the smoothed floor) of the
/// weak wide-signal detector.
const WIDE_SMOOTH_HZ: f64 = 8_000.0;
const WIDE_THRESHOLD_DB: f32 = 2.0;
/// A smoothed run must span this much (Hz): smoothing alone makes any
/// bump about WIDE_SMOOTH_HZ wide, a sonde is wider still.
const WIDE_MIN_EXTENT_HZ: f64 = 9_000.0;
/// A signal whose top bins hold less than this share of its power is
/// spread (a sonde with spectral lines), not a carrier.
const CARRIER_BINS: usize = 3;
const SPREAD_MAX: f64 = 0.8;
/// Snap a center this close to a 10 kHz step onto it (Hz).
const SNAP_HZ: f64 = 2_500.0;

/// Detector settings.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanConfig {
    pub band_lo_hz: u64,
    pub band_hi_hz: u64,
    /// Signal threshold over the noise floor (dB).
    pub threshold_db: f32,
    /// Narrowest signal (Hz, measured 6 dB below its top) that can be a sonde.
    pub min_width_hz: f64,
    /// Widest run of bins over the threshold (Hz) that can be a sonde.
    pub max_width_hz: f64,
    /// Seconds per averaged spectrum.
    pub interval_s: f64,
    /// Spectra a signal must show up in before a decoder opens.
    pub confirm: u32,
    /// Most decoders open at once.
    pub max_channels: usize,
    /// Never open a decoder in these ranges (Hz, inclusive).
    pub lockout: Vec<(u64, u64)>,
    /// Frequencies another decoder already covers (Hz).
    pub pinned: Vec<u64>,
    pub no_decode_s: f64,
    pub temp_lockout_s: f64,
    pub lost_s: f64,
    pub stale_s: f64,
    /// An encrypted sonde (RS41-SGM: no position or weather to read) is
    /// closed and its frequency skipped this long, about a flight.
    pub encrypted_lockout_s: f64,
}

impl Default for ScanConfig {
    fn default() -> Self {
        Self {
            band_lo_hz: BAND_LO_HZ,
            band_hi_hz: BAND_HI_HZ,
            threshold_db: 8.0,
            min_width_hz: 3_000.0,
            max_width_hz: 40_000.0,
            interval_s: 0.5,
            confirm: 2,
            max_channels: 6,
            lockout: Vec::new(),
            pinned: Vec::new(),
            no_decode_s: 30.0,
            temp_lockout_s: 600.0,
            lost_s: 60.0,
            stale_s: 300.0,
            encrypted_lockout_s: 3.0 * 3600.0,
        }
    }
}

/// One signal in the latest spectrum.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Peak {
    pub freq_hz: u64,
    /// Peak bin over the noise floor (dB).
    pub snr_db: f32,
    pub width_hz: f64,
}

/// What the detector shows the dashboard.
#[derive(Debug, Clone, Serialize, Default)]
pub struct ScanStatus {
    /// Part of the band the capture holds (Hz).
    pub watch_lo_hz: u64,
    pub watch_hi_hz: u64,
    pub band_lo_hz: u64,
    pub band_hi_hz: u64,
    pub noise_floor_db: f32,
    pub threshold_db: f32,
    /// Seconds of samples seen.
    pub uptime_s: f64,
    pub spectra: u64,
    pub peaks: Vec<Peak>,
    pub channels: Vec<ChannelStatus>,
    pub lockout: Vec<(u64, u64)>,
    pub temp_lockouts: Vec<TempLockout>,
    /// Decoders opened / closed since start.
    pub opened: u64,
    pub closed: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ChannelStatus {
    pub freq_hz: u64,
    pub open_s: f64,
    pub frames: u64,
    /// Seconds since the last frame.
    pub last_frame_s: Option<f64>,
    pub level_dbfs: f32,
    pub kind: Option<String>,
    pub serial: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TempLockout {
    pub freq_hz: u64,
    /// Seconds left.
    pub remaining_s: f64,
}

/// A decoder the detector opened, and a frame it decoded (any sonde type).
pub struct Found {
    pub freq_hz: u64,
    pub level_dbfs: f32,
    pub decoded: SondeFrame,
}

/// Why a channel closed (for the log).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// Never decoded a frame; frequency locked out for a while.
    NoDecode,
    /// Had decoded; frames and signal both gone.
    Lost,
    /// Had decoded; no frame for a long time.
    Stale,
    /// The sonde is encrypted; frequency locked out for about a flight.
    Encrypted,
}

/// Something the detector did, for the caller to log.
#[derive(Debug, Clone, PartialEq)]
pub enum ScanEvent {
    Opened {
        freq_hz: u64,
        snr_db: f32,
    },
    Closed {
        freq_hz: u64,
        frames: u64,
        reason: CloseReason,
    },
}

struct Candidate {
    freq_hz: f64,
    hits: u32,
    last_seen_s: f64,
    snr_db: f32,
}

struct Channel {
    freq_hz: u64,
    dec: SondeChannelDecoder,
    opened_s: f64,
    frames: u64,
    last_frame_s: Option<f64>,
    last_signal_s: f64,
    kind: Option<String>,
    serial: Option<String>,
    encrypted: bool,
}

pub struct SondeScanner {
    cfg: ScanConfig,
    rate: f64,
    center_hz: u64,
    fft: Arc<dyn Fft<f32>>,
    n: usize,
    window: Vec<f32>,
    fbuf: Vec<Complex<f32>>,
    acc: Vec<f32>,
    acc_frames: usize,
    /// Absolute index of the next sample to process, and of the next FFT frame.
    pos: u64,
    next_fft: u64,
    hop: u64,
    interval_samples: u64,
    next_spectrum: u64,
    /// Bins [lo, hi) inside the band and the usable capture.
    bin_lo: usize,
    bin_hi: usize,
    candidates: Vec<Candidate>,
    channels: Vec<Channel>,
    temp_lockouts: Vec<(u64, f64)>,
    peaks: Vec<Peak>,
    floor_db: f32,
    spectra: u64,
    opened: u64,
    closed: u64,
    events: Vec<ScanEvent>,
}

impl SondeScanner {
    /// `rate`: capture sample rate; `center_hz`: capture center. Fails when
    /// the capture holds no part of the band.
    pub fn new(rate: f64, center_hz: u64, cfg: ScanConfig) -> Result<Self, String> {
        let n = (rate / BIN_HZ).log2().ceil().exp2().clamp(256.0, 16_384.0) as usize;
        let bin_hz = rate / n as f64;
        let half_usable = rate * USABLE / 2.0;
        let lo = (cfg.band_lo_hz as f64).max(center_hz as f64 - half_usable);
        let hi = (cfg.band_hi_hz as f64).min(center_hz as f64 + half_usable);
        if hi <= lo {
            return Err(format!(
                "the capture ({:.3} MHz ± {:.3}) holds none of the sonde band {:.3}–{:.3} MHz",
                center_hz as f64 / 1e6,
                half_usable / 1e6,
                cfg.band_lo_hz as f64 / 1e6,
                cfg.band_hi_hz as f64 / 1e6
            ));
        }
        let to_bin = |f: f64| ((f - center_hz as f64) / bin_hz + n as f64 / 2.0).round() as isize;
        let bin_lo = to_bin(lo).clamp(0, n as isize) as usize;
        let bin_hi = to_bin(hi).clamp(0, n as isize) as usize;
        let interval_samples = (cfg.interval_s * rate).round().max(n as f64) as u64;
        let hop = (interval_samples / FRAMES_PER_SPECTRUM as u64).max(n as u64);
        let window = (0..n)
            .map(|k| 0.5 - 0.5 * (std::f32::consts::TAU * k as f32 / n as f32).cos())
            .collect();
        Ok(Self {
            fft: FftPlanner::new().plan_fft_forward(n),
            n,
            window,
            fbuf: Vec::with_capacity(n),
            acc: vec![0.0; n],
            acc_frames: 0,
            pos: 0,
            next_fft: 0,
            hop,
            interval_samples,
            next_spectrum: interval_samples,
            bin_lo,
            bin_hi,
            candidates: Vec::new(),
            channels: Vec::new(),
            temp_lockouts: Vec::new(),
            peaks: Vec::new(),
            floor_db: f32::NEG_INFINITY,
            spectra: 0,
            opened: 0,
            closed: 0,
            events: Vec::new(),
            cfg,
            rate,
            center_hz,
        })
    }

    fn now_s(&self) -> f64 {
        self.pos as f64 / self.rate
    }

    fn bin_hz(&self) -> f64 {
        self.rate / self.n as f64
    }

    fn bin_freq(&self, bin: f64) -> f64 {
        self.center_hz as f64 + (bin - self.n as f64 / 2.0) * self.bin_hz()
    }

    /// Feed capture samples; returns every frame the open decoders decoded.
    pub fn process(&mut self, iq: &[Complex<f32>]) -> Vec<Found> {
        let start = self.pos;
        let end = start + iq.len() as u64;
        // Spectrum frames that fall inside this chunk.
        while self.next_fft + self.n as u64 <= end {
            if self.next_fft >= start {
                let off = (self.next_fft - start) as usize;
                self.accumulate(&iq[off..off + self.n]);
            }
            self.next_fft += self.hop;
        }
        let mut found = Vec::new();
        for ch in &mut self.channels {
            for d in ch.dec.process_frames(iq) {
                found.push(Found {
                    freq_hz: ch.freq_hz,
                    level_dbfs: ch.dec.level_dbfs(),
                    decoded: d,
                });
            }
        }
        self.pos = end;
        let now = self.now_s();
        for f in &found {
            if let Some(ch) = self.channels.iter_mut().find(|c| c.freq_hz == f.freq_hz) {
                ch.frames += 1;
                ch.last_frame_s = Some(now);
            }
        }
        if end >= self.next_spectrum {
            self.next_spectrum = end - (end % self.interval_samples) + self.interval_samples;
            self.spectrum_done();
        }
        found
    }

    /// End of stream: frames the open decoders were still reading.
    pub fn finish(&mut self) -> Vec<Found> {
        let mut found = Vec::new();
        let now = self.now_s();
        for ch in &mut self.channels {
            for d in ch.dec.finish() {
                ch.frames += 1;
                ch.last_frame_s = Some(now);
                found.push(Found {
                    freq_hz: ch.freq_hz,
                    level_dbfs: ch.dec.level_dbfs(),
                    decoded: d,
                });
            }
        }
        found
    }

    /// Note the kind and serial of a frame a channel decoded (from the
    /// normalized message, so new sonde types need no change here).
    /// `encrypted`: the frame said it is encrypted (`details.encrypted`);
    /// the channel closes at the next spectrum and stays locked out.
    pub fn note_frame(&mut self, freq_hz: u64, kind: &str, serial: Option<&str>, encrypted: bool) {
        if let Some(ch) = self.channels.iter_mut().find(|c| c.freq_hz == freq_hz) {
            ch.encrypted |= encrypted;
            ch.kind = Some(kind.to_string());
            if let Some(s) = serial.filter(|s| !s.is_empty()) {
                ch.serial = Some(s.to_string());
            }
        }
    }

    /// Opened and closed channels since the last call.
    pub fn take_events(&mut self) -> Vec<ScanEvent> {
        std::mem::take(&mut self.events)
    }

    /// Frequencies with an open decoder.
    pub fn open_channels(&self) -> Vec<u64> {
        self.channels.iter().map(|c| c.freq_hz).collect()
    }

    /// Strongest channel level (dBFS), for the session's level meter.
    pub fn level_dbfs(&self) -> f32 {
        self.channels
            .iter()
            .map(|c| c.dec.level_dbfs())
            .fold(f32::NEG_INFINITY, f32::max)
    }

    pub fn status(&self) -> ScanStatus {
        let now = self.now_s();
        ScanStatus {
            watch_lo_hz: (self.bin_freq(self.bin_lo as f64).max(0.0) as u64)
                .max(self.cfg.band_lo_hz),
            watch_hi_hz: (self.bin_freq(self.bin_hi as f64).max(0.0) as u64)
                .min(self.cfg.band_hi_hz),
            band_lo_hz: self.cfg.band_lo_hz,
            band_hi_hz: self.cfg.band_hi_hz,
            noise_floor_db: self.floor_db,
            threshold_db: self.cfg.threshold_db,
            uptime_s: now,
            spectra: self.spectra,
            peaks: self.peaks.clone(),
            channels: self
                .channels
                .iter()
                .map(|c| ChannelStatus {
                    freq_hz: c.freq_hz,
                    open_s: now - c.opened_s,
                    frames: c.frames,
                    last_frame_s: c.last_frame_s.map(|t| now - t),
                    level_dbfs: c.dec.level_dbfs(),
                    kind: c.kind.clone(),
                    serial: c.serial.clone(),
                })
                .collect(),
            lockout: self.cfg.lockout.clone(),
            temp_lockouts: self
                .temp_lockouts
                .iter()
                .map(|&(f, until)| TempLockout {
                    freq_hz: f,
                    remaining_s: until - now,
                })
                .collect(),
            opened: self.opened,
            closed: self.closed,
        }
    }

    fn accumulate(&mut self, frame: &[Complex<f32>]) {
        self.fbuf.clear();
        self.fbuf
            .extend(frame.iter().zip(&self.window).map(|(&x, &w)| x * w));
        self.fft.process(&mut self.fbuf);
        let half = self.n / 2;
        for (k, a) in self.acc.iter_mut().enumerate() {
            *a += self.fbuf[(k + half) % self.n].norm_sqr();
        }
        self.acc_frames += 1;
    }

    fn spectrum_done(&mut self) {
        if self.acc_frames == 0 || self.bin_hi <= self.bin_lo {
            return;
        }
        let scale = 1.0 / (self.acc_frames as f32 * self.n as f32 * self.n as f32);
        let db: Vec<f32> = self.acc[self.bin_lo..self.bin_hi]
            .iter()
            .map(|&p| 10.0 * (p * scale).max(1e-20).log10())
            .collect();
        self.acc.iter_mut().for_each(|a| *a = 0.0);
        self.acc_frames = 0;
        self.spectra += 1;
        let mut sorted = db.clone();
        sorted.sort_by(f32::total_cmp);
        let floor = sorted[sorted.len() / 2];
        self.floor_db = floor;
        let bin_hz = self.bin_hz();
        // A sonde's FSK spectrum is several kilohertz wide at any strength.
        // Shape width: bins within 6 dB of the top. A carrier (even a
        // strong one, whose window sidelobes spread over many bins above
        // the floor) stays about two bins wide.
        // Some sondes (M10/M20) also carry strong spectral lines that make
        // the 6 dB width look narrow; their power is still spread, where a
        // carrier's sits in its top few bins.
        let shaped = |a: usize, b: usize| -> Option<(f32, f64)> {
            let top = db[a..b].iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let width = db[a..b].iter().filter(|&&v| v >= top - 6.0).count() as f64 * bin_hz;
            let extent = (b - a) as f64 * bin_hz;
            if extent > self.cfg.max_width_hz {
                return None;
            }
            if width >= self.cfg.min_width_hz {
                return Some((top, width));
            }
            // Signal power only: noise bins would make a carrier look spread.
            let noise = 10f64.powf(floor as f64 / 10.0);
            let mut lin: Vec<f64> = db[a..b]
                .iter()
                .map(|&v| (10f64.powf(v as f64 / 10.0) - noise).max(0.0))
                .collect();
            let total: f64 = lin.iter().sum();
            lin.sort_by(|x, y| y.total_cmp(x));
            let peak: f64 = lin.iter().take(CARRIER_BINS).sum();
            (extent >= self.cfg.min_width_hz && peak < SPREAD_MAX * total).then_some((top, extent))
        };
        let mut found: Vec<(f64, f32, f64)> = find_peaks(&db, floor, self.cfg.threshold_db)
            .into_iter()
            .filter_map(|(a, b, centroid, _)| {
                let (top, width) = shaped(a, b)?;
                Some((centroid, top - floor, width))
            })
            .collect();
        // Weak wide signals (M10/M20 spread over 20 kHz, DFM, LMS6) sit
        // only a few dB over the floor in any one bin. Averaged over about
        // 8 kHz the noise varies far less, so a lower threshold there finds
        // them without opening decoders on noise.
        let smooth = smooth_db(&db, ((WIDE_SMOOTH_HZ / bin_hz).round() as usize).max(1));
        let mut ss = smooth.clone();
        ss.sort_by(f32::total_cmp);
        // Lower quartile: in a narrow capture a wide sonde can fill half
        // the bins, which lifts the median. Smoothed, noise bins hardly
        // spread, so the quartile is the floor.
        let sfloor = ss[ss.len() / 4];
        // A less sensitive scan (higher threshold_db) raises this one too.
        let wide_threshold = WIDE_THRESHOLD_DB + (self.cfg.threshold_db - 8.0).max(0.0);
        for (a, b, centroid, _) in find_peaks(&smooth, sfloor, wide_threshold) {
            if found
                .iter()
                .any(|f| (f.0 - centroid).abs() * bin_hz < SAME_SIGNAL_HZ)
            {
                continue;
            }
            if (b - a) as f64 * bin_hz < WIDE_MIN_EXTENT_HZ {
                continue;
            }
            // Same SNR as the raw path: peak bin over the floor.
            if let Some((top, width)) = shaped(a, b) {
                found.push((centroid, top - floor, width));
            }
        }
        self.peaks = found
            .into_iter()
            .map(|(centroid, snr_db, width_hz)| Peak {
                freq_hz: self.bin_freq((self.bin_lo as f64) + centroid).round() as u64,
                snr_db,
                width_hz,
            })
            .collect();
        self.track();
    }

    fn track(&mut self) {
        let now = self.now_s();
        let interval = self.cfg.interval_s;
        // Candidates: match each peak, forget ones unseen for a while.
        for p in &self.peaks {
            let f = p.freq_hz as f64;
            match self
                .candidates
                .iter_mut()
                .find(|c| (c.freq_hz - f).abs() < SAME_SIGNAL_HZ)
            {
                Some(c) => {
                    c.freq_hz = 0.7 * c.freq_hz + 0.3 * f;
                    c.hits += 1;
                    c.last_seen_s = now;
                    c.snr_db = p.snr_db;
                }
                None => self.candidates.push(Candidate {
                    freq_hz: f,
                    hits: 1,
                    last_seen_s: now,
                    snr_db: p.snr_db,
                }),
            }
        }
        self.candidates
            .retain(|c| now - c.last_seen_s <= 4.0 * interval + 1.0);
        self.temp_lockouts.retain(|&(_, until)| until > now);

        // Open channels hear their signal?
        for ch in &mut self.channels {
            if self
                .peaks
                .iter()
                .any(|p| (p.freq_hz as f64 - ch.freq_hz as f64).abs() < SAME_SIGNAL_HZ)
            {
                ch.last_signal_s = now;
            }
        }

        // Close.
        let cfg = &self.cfg;
        let mut keep = Vec::with_capacity(self.channels.len());
        for ch in self.channels.drain(..) {
            let reason = match ch.last_frame_s {
                _ if ch.encrypted => Some(CloseReason::Encrypted),
                None if now - ch.opened_s >= cfg.no_decode_s => Some(CloseReason::NoDecode),
                Some(t) if now - t >= cfg.stale_s => Some(CloseReason::Stale),
                Some(t) if now - t >= cfg.lost_s && now - ch.last_signal_s >= SIGNAL_GONE_S => {
                    Some(CloseReason::Lost)
                }
                _ => None,
            };
            match reason {
                Some(reason) => {
                    match reason {
                        CloseReason::NoDecode => self
                            .temp_lockouts
                            .push((ch.freq_hz, now + cfg.temp_lockout_s)),
                        CloseReason::Encrypted => self
                            .temp_lockouts
                            .push((ch.freq_hz, now + cfg.encrypted_lockout_s)),
                        _ => {}
                    }
                    self.closed += 1;
                    self.events.push(ScanEvent::Closed {
                        freq_hz: ch.freq_hz,
                        frames: ch.frames,
                        reason,
                    });
                }
                None => keep.push(ch),
            }
        }
        self.channels = keep;

        // Open, strongest first.
        let mut ready: Vec<(f64, f32)> = self
            .candidates
            .iter()
            .filter(|c| c.hits >= self.cfg.confirm && now - c.last_seen_s < interval * 0.5 + 1e-9)
            .map(|c| (c.freq_hz, c.snr_db))
            .collect();
        ready.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (f, snr) in ready {
            if self.channels.len() >= self.cfg.max_channels {
                break;
            }
            let freq = snap(f);
            let near = |g: u64| (g as f64 - freq as f64).abs() < SAME_SIGNAL_HZ;
            if self.channels.iter().any(|c| near(c.freq_hz))
                || self.cfg.pinned.iter().any(|&p| near(p))
                || self.temp_lockouts.iter().any(|&(t, _)| near(t))
                || self
                    .cfg
                    .lockout
                    .iter()
                    .any(|&(lo, hi)| freq + 2_000 >= lo && freq <= hi + 2_000)
                || freq < self.cfg.band_lo_hz
                || freq > self.cfg.band_hi_hz
            {
                continue;
            }
            let offset = freq as f64 - self.center_hz as f64;
            let Ok(dec) = SondeChannelDecoder::new(self.rate, offset) else {
                continue;
            };
            self.channels.push(Channel {
                freq_hz: freq,
                dec,
                opened_s: now,
                frames: 0,
                last_frame_s: None,
                last_signal_s: now,
                kind: None,
                serial: None,
                encrypted: false,
            });
            self.opened += 1;
            self.events.push(ScanEvent::Opened {
                freq_hz: freq,
                snr_db: snr,
            });
        }
    }
}

/// A sonde center onto the 10 kHz step it sits next to, else the nearest
/// 100 Hz.
fn snap(f: f64) -> u64 {
    let step = (f / 10_000.0).round() * 10_000.0;
    if (f - step).abs() <= SNAP_HZ {
        step as u64
    } else {
        ((f / 100.0).round() * 100.0) as u64
    }
}

/// Runs of bins above `floor + threshold` (one quiet bin may split a run
/// without ending it): `(first, end, power centroid, top dB)` in bin units
/// relative to `db`.
/// Moving average of a dB spectrum over `n` bins, in linear power.
fn smooth_db(db: &[f32], n: usize) -> Vec<f32> {
    let lin: Vec<f64> = db.iter().map(|&v| 10f64.powf(v as f64 / 10.0)).collect();
    let h = n / 2;
    (0..lin.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(h), (i + h + 1).min(lin.len()));
            let m = lin[a..b].iter().sum::<f64>() / (b - a) as f64;
            (10.0 * m.max(1e-30).log10()) as f32
        })
        .collect()
}

fn find_peaks(db: &[f32], floor: f32, threshold: f32) -> Vec<(usize, usize, f64, f32)> {
    let level = floor + threshold;
    let mut out = Vec::new();
    let mut k = 0;
    while k < db.len() {
        if db[k] < level {
            k += 1;
            continue;
        }
        let start = k;
        let mut end = k + 1;
        while end < db.len() && (db[end] >= level || (end + 1 < db.len() && db[end + 1] >= level)) {
            end += 1;
        }
        let (mut wsum, mut psum, mut top) = (0.0f64, 0.0f64, f32::NEG_INFINITY);
        for (i, &v) in db.iter().enumerate().take(end).skip(start) {
            let p = 10f64.powf(((v - floor) / 10.0) as f64);
            wsum += p * (i as f64 + 0.5);
            psum += p;
            top = top.max(v);
        }
        out.push((start, end, wsum / psum - 0.5, top));
        k = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_to_ten_khz_steps() {
        assert_eq!(snap(403_001_200.0), 403_000_000);
        assert_eq!(snap(402_998_000.0), 403_000_000);
        assert_eq!(snap(403_005_000.0), 403_005_000);
        assert_eq!(snap(401_103_440.0), 401_103_400);
    }

    #[test]
    fn peaks_bridge_one_quiet_bin() {
        let mut db = vec![0.0f32; 40];
        for v in &mut db[10..14] {
            *v = 20.0;
        }
        db[14] = 2.0;
        for v in &mut db[15..18] {
            *v = 20.0;
        }
        db[30] = 30.0;
        let p = find_peaks(&db, 0.0, 8.0);
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].0, p[0].1), (10, 18));
        assert_eq!((p[1].0, p[1].1), (30, 31));
    }

    #[test]
    fn capture_outside_the_band_is_refused() {
        assert!(SondeScanner::new(2_400_000.0, 162_000_000, ScanConfig::default()).is_err());
        let s = SondeScanner::new(2_400_000.0, 405_500_000, ScanConfig::default()).unwrap();
        let st = s.status();
        assert!(
            st.watch_lo_hz >= 404_500_000 && st.watch_lo_hz < 404_600_000,
            "{}",
            st.watch_lo_hz
        );
        assert!(
            st.watch_hi_hz <= 406_000_000 && st.watch_hi_hz > 405_990_000,
            "{}",
            st.watch_hi_hz
        );
    }
}
