//! Receiver front end shared by the time-slotted weak-signal modes: turn
//! the IQ around a dial frequency into upper-sideband audio at 12 kHz and
//! cut it into periods aligned to UTC.
//!
//! The channel frequency is the *dial* frequency, as these modes are always
//! quoted: audio frequency `f` is the RF frequency `dial + f`.

use num_complex::Complex;
use std::sync::OnceLock;
use xng_dsp::Ddc;

/// Audio rate the decoders work at.
pub const AUDIO_RATE: f64 = 12_000.0;
/// Centre of the audio band taken above the dial frequency, Hz.
const BAND_CENTER_HZ: f64 = 3_000.0;
/// Half-width of that band, Hz: audio from 100 Hz to 5900 Hz.
const BAND_HALF_HZ: f64 = 2_900.0;
/// What the capture must hold either side of the dial frequency.
pub const CHANNEL_PASSBAND_HZ: f64 = BAND_CENTER_HZ + BAND_HALF_HZ;

static REPLAY: OnceLock<Option<f64>> = OnceLock::new();

/// Tell every slot decoder made after this call that the input is a
/// recording, so periods are counted in sample time, not by the wall clock.
/// `start_unix` is when its first sample was taken (seconds since 1970);
/// `None` when that is unknown, and the recording is then taken to start on
/// a period boundary. Call it once, before the decoders are built.
pub fn set_replay(start_unix: Option<f64>) {
    let _ = REPLAY.set(start_unix);
}

/// Start time in a WSJT-X style recording name (`YYMMDD_HHMMSS.wav` or
/// `YYMMDD_HHMM.wav`), as seconds since 1970 UTC.
pub fn time_from_file_name(stem: &str) -> Option<f64> {
    let (date, time) = stem.split_once('_')?;
    if date.len() != 6
        || !(time.len() == 4 || time.len() == 6)
        || !stem.bytes().all(|b| b.is_ascii_digit() || b == b'_')
    {
        return None;
    }
    let n = |s: &str| s.parse::<u32>().ok();
    let d = chrono::NaiveDate::from_ymd_opt(
        2000 + n(&date[0..2])? as i32,
        n(&date[2..4])?,
        n(&date[4..6])?,
    )?;
    let secs = if time.len() == 6 { n(&time[4..6])? } else { 0 };
    let t = d.and_hms_opt(n(&time[0..2])?, n(&time[2..4])?, secs)?;
    Some(t.and_utc().timestamp() as f64)
}

/// One period of audio, ready to decode.
pub struct Slot {
    /// Period number: UTC seconds divided by the period length.
    pub index: i64,
    /// UTC start of the period, seconds since 1970. `None` when the input is
    /// a recording of unknown date (periods are then counted from its start).
    pub start_unix: Option<f64>,
    /// 12 kHz audio from the period boundary; zero where nothing was received.
    pub audio: Vec<f32>,
}

enum Clock {
    /// Sample time from a fixed start.
    Replay { start: f64, dated: bool },
    /// The wall clock: `epoch` is the UTC time of audio sample zero.
    Wall { epoch: Option<f64> },
}

/// Cuts a channel's IQ into UTC-aligned periods of 12 kHz audio.
pub struct SlotFeeder {
    ddc: Ddc,
    bb: Vec<Complex<f32>>,
    period_s: f64,
    period_n: usize,
    min_fill: usize,
    clock: Clock,
    /// Audio samples produced so far.
    n: u64,
    /// The period being filled, and how many of its samples are real.
    current: Option<(i64, Vec<f32>, usize)>,
    /// Write position in the current period.
    pos: usize,
    level: f32,
}

impl SlotFeeder {
    /// * `input_rate`, `dial_offset_hz`: capture rate and the dial frequency
    ///   relative to the capture centre.
    /// * `period_s`: period length; `min_fill_s`: least audio a period must
    ///   hold to be worth decoding.
    pub fn new(
        input_rate: f64,
        dial_offset_hz: f64,
        period_s: f64,
        min_fill_s: f64,
    ) -> Result<Self, String> {
        let ddc = Ddc::new(
            input_rate,
            AUDIO_RATE,
            dial_offset_hz + BAND_CENTER_HZ,
            BAND_HALF_HZ,
        )?;
        let clock = match REPLAY.get() {
            Some(Some(start)) => {
                // File names carry whole seconds. With a period that is not
                // a whole number of seconds (FT4) every other file starts
                // half a second before its name says.
                let late = start.rem_euclid(period_s);
                let rounded = period_s.fract() != 0.0 && late > 0.0 && late < 1.0;
                Clock::Replay {
                    start: if rounded { *start - late } else { *start },
                    dated: true,
                }
            }
            Some(None) => Clock::Replay {
                start: 0.0,
                dated: false,
            },
            None => Clock::Wall { epoch: None },
        };
        Ok(Self {
            ddc,
            bb: Vec::new(),
            period_s,
            period_n: (period_s * AUDIO_RATE).round() as usize,
            min_fill: (min_fill_s * AUDIO_RATE) as usize,
            clock,
            n: 0,
            current: None,
            pos: 0,
            level: 0.0,
        })
    }

    /// Count periods from the first sample instead of the wall clock: for
    /// recordings whose start time is unknown but falls on a period boundary.
    pub fn undated_replay(&mut self) {
        self.clock = Clock::Replay {
            start: 0.0,
            dated: false,
        };
    }

    /// True when the input is a recording (so the caller may block on it).
    pub fn is_replay(&self) -> bool {
        matches!(self.clock, Clock::Replay { .. })
    }

    /// Mean power of the audio band, dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-20).log10()
    }

    fn now_unix() -> f64 {
        let t = chrono::Utc::now();
        t.timestamp() as f64 + t.timestamp_subsec_nanos() as f64 * 1e-9
    }

    /// UTC time of audio sample `n`.
    fn time_of(&self, n: u64) -> f64 {
        match self.clock {
            Clock::Replay { start, .. } => start + n as f64 / AUDIO_RATE,
            Clock::Wall { epoch } => epoch.unwrap_or(0.0) + n as f64 / AUDIO_RATE,
        }
    }

    fn start_unix(&self, index: i64) -> Option<f64> {
        match self.clock {
            Clock::Replay { dated: false, .. } => None,
            _ => Some(index as f64 * self.period_s),
        }
    }

    /// Feed IQ; returns the periods that ended inside it.
    pub fn push(&mut self, iq: &[Complex<f32>]) -> Vec<Slot> {
        self.bb.clear();
        self.ddc.process(iq, &mut self.bb);
        let bb = std::mem::take(&mut self.bb);
        if let Clock::Wall { epoch } = &mut self.clock {
            // The newest sample was taken no later than now. Samples arrive
            // in bursts and late, never early, so the earliest epoch seen is
            // the truest; let it creep forward slowly to follow a sound card
            // or SDR clock that runs slow.
            let cand = Self::now_unix() - (self.n + bb.len() as u64) as f64 / AUDIO_RATE;
            let creep = 1e-4 * bb.len() as f64 / AUDIO_RATE;
            *epoch = Some(match *epoch {
                Some(e) => cand.min(e + creep),
                None => cand,
            });
        }
        let mut out = Vec::new();
        let mut power = 0f32;
        for (k, z) in bb.iter().enumerate() {
            // Shift the band centre back up to 3 kHz: multiply by j^n.
            let a = match (self.n + k as u64) & 3 {
                0 => z.re,
                1 => -z.im,
                2 => -z.re,
                _ => z.im,
            };
            power += a * a;
            if self.current.is_none() || self.pos >= self.period_n {
                if let Some(slot) = self.take_current() {
                    out.push(slot);
                }
                let t = self.time_of(self.n + k as u64);
                let index = (t / self.period_s).floor() as i64;
                let into = ((t - index as f64 * self.period_s) * AUDIO_RATE).round() as usize;
                self.pos = into.min(self.period_n - 1);
                self.current = Some((index, vec![0f32; self.period_n], 0));
            }
            let cur = self.current.as_mut().unwrap();
            cur.1[self.pos] = a;
            cur.2 += 1;
            self.pos += 1;
        }
        if !bb.is_empty() {
            // Twice the real audio's power is the power of the complex band.
            self.level += (2.0 * power / bb.len() as f32 - self.level) * 0.1;
        }
        self.n += bb.len() as u64;
        self.bb = bb;
        // A period that is complete is decoded at once, not when the next
        // one's first sample arrives.
        if self.pos >= self.period_n {
            if let Some(slot) = self.take_current() {
                out.push(slot);
            }
        }
        out
    }

    fn take_current(&mut self) -> Option<Slot> {
        let (index, audio, filled) = self.current.take()?;
        (filled >= self.min_fill).then(|| Slot {
            index,
            start_unix: self.start_unix(index),
            audio,
        })
    }

    /// The period still being filled at end of input, if it holds enough.
    pub fn finish(&mut self) -> Option<Slot> {
        self.take_current()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_name_times() {
        assert_eq!(time_from_file_name("210703_133430"), Some(1_625_319_270.0));
        assert_eq!(time_from_file_name("150426_0918"), Some(1_430_039_880.0));
        assert_eq!(time_from_file_name("websdr_test4"), None);
        assert_eq!(time_from_file_name("991332_250000"), None);
    }
}
