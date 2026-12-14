//! Receiver-audio WAV replay: decode modes carried as audio on narrowband FM
//! (POCSAG, FLEX, EOT/HOT, APRS, ...) from a scanner or `rtl_fm` recording.
//!
//! The decoders take IQ, so the audio (the FM discriminator output the
//! recording holds) is FM-modulated back into IQ centred on the capture centre:
//! the decoder's own discriminator then gives the audio again. The audio is
//! resampled to the session rate first, and levelled by a slow peak follower so
//! the FM deviation stays near [`DEVIATION_HZ`] whatever the recording level.

use crate::{IqSource, SdrError};
use num_complex::Complex;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// Peak FM deviation of the synthesised IQ, Hz: inside every narrowband mode's
/// channel filter, and wide enough that the discriminator sees the audio well
/// above float noise.
pub const DEVIATION_HZ: f64 = 3_000.0;

/// WAV layout of a mono (or first-channel) audio recording.
#[derive(Debug, Clone, Copy)]
pub struct WavInfo {
    pub rate: f64,
    pub channels: usize,
    pub bits: usize,
    pub float: bool,
    pub data_offset: u64,
    pub data_len: u64,
}

/// Parse a RIFF/WAVE header. Returns `None` for anything that is not a WAV.
pub fn wav_info(path: impl AsRef<Path>) -> Option<WavInfo> {
    let mut f = File::open(path).ok()?;
    let mut hdr = [0u8; 12];
    f.read_exact(&mut hdr).ok()?;
    if &hdr[0..4] != b"RIFF" || &hdr[8..12] != b"WAVE" {
        return None;
    }
    let mut fmt: Option<Vec<u8>> = None;
    let mut pos = 12u64;
    loop {
        let mut ch = [0u8; 8];
        f.read_exact(&mut ch).ok()?;
        let len = u32::from_le_bytes(ch[4..8].try_into().unwrap()) as u64;
        pos += 8;
        if &ch[0..4] == b"fmt " {
            let mut b = vec![0u8; len as usize];
            f.read_exact(&mut b).ok()?;
            fmt = Some(b);
        } else if &ch[0..4] == b"data" {
            let b = fmt?;
            if b.len() < 16 {
                return None;
            }
            let tag = u16::from_le_bytes([b[0], b[1]]);
            let float = tag == 3 || (tag == 0xFFFE && b.len() >= 26 && b[24] == 3);
            return Some(WavInfo {
                channels: u16::from_le_bytes([b[2], b[3]]) as usize,
                rate: u32::from_le_bytes(b[4..8].try_into().unwrap()) as f64,
                bits: u16::from_le_bytes([b[14], b[15]]) as usize,
                float,
                data_offset: pos,
                // Streaming writers leave 0 or 0xFFFFFFFF: read to the end.
                data_len: if len == 0 || len == u32::MAX as u64 {
                    u64::MAX
                } else {
                    len
                },
            });
        } else {
            f.seek(SeekFrom::Current(len as i64)).ok()?;
        }
        pos += len + (len & 1);
        if len & 1 == 1 {
            f.seek(SeekFrom::Current(1)).ok()?;
        }
    }
}

/// True when `path` is a WAV holding receiver audio (one channel), as opposed
/// to an IQ WAV (two channels).
pub fn is_audio_wav(path: impl AsRef<Path>) -> bool {
    wav_info(path).is_some_and(|w| w.channels == 1)
}

/// Replays a mono audio WAV as FM IQ at `sample_rate`.
pub struct AudioWavSource {
    reader: BufReader<File>,
    info: WavInfo,
    left: u64,
    sample_rate: f64,
    center_freq_hz: u64,
    /// Input samples per output sample.
    step: f64,
    /// Fractional read position into `hist` (between hist[1] and hist[2]).
    pos: f64,
    hist: [f32; 4],
    peak: f32,
    peak_decay: f32,
    phase: f64,
    bytes: Vec<u8>,
    /// Pass the audio through as the real part instead of FM-modulating it.
    sideband: bool,
}

impl AudioWavSource {
    /// Open `path` (must be a WAV); produce IQ at `sample_rate` centred on
    /// `center_freq_hz`.
    pub fn open(
        path: impl AsRef<Path>,
        sample_rate: f64,
        center_freq_hz: u64,
    ) -> Result<Self, SdrError> {
        let info =
            wav_info(&path).ok_or_else(|| SdrError::Config("not a readable WAV file".into()))?;
        if !matches!(info.bits, 8 | 16 | 24 | 32) || info.channels == 0 {
            return Err(SdrError::Config(format!(
                "unsupported WAV: {} bit, {} channel(s)",
                info.bits, info.channels
            )));
        }
        let mut f = File::open(path)?;
        f.seek(SeekFrom::Start(info.data_offset))?;
        Ok(Self {
            reader: BufReader::with_capacity(1 << 20, f),
            info,
            left: info.data_len,
            sample_rate,
            center_freq_hz,
            step: info.rate / sample_rate,
            pos: 1.0,
            hist: [0.0; 4],
            peak: 0.0,
            // About two seconds to fall by 1/e.
            peak_decay: (-1.0 / (2.0 * info.rate)).exp() as f32,
            phase: 0.0,
            bytes: Vec::new(),
            sideband: false,
        })
    }

    /// Open `path` as the audio of a single-sideband receiver (FT8, FT4,
    /// WSPR recordings): the samples become the real part of the IQ, so
    /// audio frequency `f` sits at `center_freq_hz + f` (and mirrored below
    /// it, which an upper-sideband channel filter removes). `sample_rate`
    /// must not be below the recording's own rate.
    pub fn open_sideband(path: impl AsRef<Path>, sample_rate: f64, center_freq_hz: u64) -> Result<Self, SdrError> {
        let mut s = Self::open(path, sample_rate, center_freq_hz)?;
        if sample_rate < s.info.rate {
            return Err(SdrError::Config(format!(
                "sample rate {sample_rate} is below the recording's {} Hz",
                s.info.rate
            )));
        }
        s.sideband = true;
        Ok(s)
    }

    /// Rate of the recording itself.
    pub fn audio_rate(&self) -> f64 {
        self.info.rate
    }

    /// Next audio sample (first channel), or `None` at the end.
    fn next_audio(&mut self) -> Result<Option<f32>, SdrError> {
        let bps = self.info.bits / 8;
        let frame = bps * self.info.channels;
        if self.left < frame as u64 {
            return Ok(None);
        }
        self.bytes.resize(frame, 0);
        let mut got = 0;
        while got < frame {
            match self.reader.read(&mut self.bytes[got..])? {
                0 => return Ok(None),
                n => got += n,
            }
        }
        self.left -= frame as u64;
        let b = &self.bytes;
        Ok(Some(match (bps, self.info.float) {
            (1, _) => (b[0] as f32 - 128.0) / 128.0,
            (2, _) => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
            (3, _) => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
            (4, true) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            _ => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
        }))
    }
}

impl IqSource for AudioWavSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn center_freq_hz(&self) -> u64 {
        self.center_freq_hz
    }

    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        let mut n = 0;
        let k = std::f64::consts::TAU * DEVIATION_HZ / self.sample_rate;
        while n < buf.len() {
            // Advance the input window until the read position sits between
            // hist[1] and hist[2] (Catmull-Rom needs one sample either side).
            while self.pos >= 2.0 {
                let Some(a) = self.next_audio()? else {
                    return if n == 0 {
                        Err(SdrError::EndOfStream)
                    } else {
                        Ok(n)
                    };
                };
                self.peak = (self.peak * self.peak_decay).max(a.abs());
                self.hist = [self.hist[1], self.hist[2], self.hist[3], a];
                self.pos -= 1.0;
            }
            let [p0, p1, p2, p3] = self.hist;
            let t = (self.pos - 1.0) as f32;
            let a = 0.5
                * (2.0 * p1
                    + (-p0 + p2) * t
                    + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t * t
                    + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t * t * t);
            if self.sideband {
                buf[n] = Complex::new(a, 0.0);
                n += 1;
                self.pos += self.step;
                continue;
            }
            let level = if self.peak > 1e-4 {
                (a / self.peak).clamp(-1.5, 1.5)
            } else {
                0.0
            };
            self.phase = (self.phase + k * level as f64) % std::f64::consts::TAU;
            buf[n] = Complex::new(self.phase.cos() as f32, self.phase.sin() as f32) * 0.5;
            n += 1;
            self.pos += self.step;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_wav(samples: &[i16], rate: u32, channels: u16) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let data_len = (samples.len() * 2) as u32;
        f.write_all(b"RIFF").unwrap();
        f.write_all(&(36 + data_len).to_le_bytes()).unwrap();
        f.write_all(b"WAVEfmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap();
        f.write_all(&channels.to_le_bytes()).unwrap();
        f.write_all(&rate.to_le_bytes()).unwrap();
        f.write_all(&(rate * 2 * channels as u32).to_le_bytes())
            .unwrap();
        f.write_all(&(2 * channels).to_le_bytes()).unwrap();
        f.write_all(&16u16.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_len.to_le_bytes()).unwrap();
        for s in samples {
            f.write_all(&s.to_le_bytes()).unwrap();
        }
        f.flush().unwrap();
        f
    }

    #[test]
    fn discriminator_of_output_is_the_audio() {
        // A 1 kHz tone at 22.05 kHz, replayed at 48 kHz: the instantaneous
        // frequency of the IQ must swing +-DEVIATION_HZ at 1 kHz.
        let rate = 22_050u32;
        let tone: Vec<i16> = (0..rate as usize)
            .map(|i| {
                ((i as f64 * std::f64::consts::TAU * 1000.0 / rate as f64).sin() * 12000.0) as i16
            })
            .collect();
        let f = write_wav(&tone, rate, 1);
        assert!(is_audio_wav(f.path()));
        let mut src = AudioWavSource::open(f.path(), 48_000.0, 0).unwrap();
        let mut buf = vec![Complex::new(0.0, 0.0); 48_000];
        let n = src.read(&mut buf).unwrap();
        assert!(n > 40_000);
        let freq: Vec<f64> = buf[24_000..n]
            .windows(2)
            .map(|w| ((w[1] * w[0].conj()).arg() as f64) * 48_000.0 / std::f64::consts::TAU)
            .collect();
        let max = freq.iter().cloned().fold(f64::MIN, f64::max);
        let min = freq.iter().cloned().fold(f64::MAX, f64::min);
        assert!((max - DEVIATION_HZ).abs() < 300.0, "max {max}");
        assert!((min + DEVIATION_HZ).abs() < 300.0, "min {min}");
    }

    #[test]
    fn stereo_wav_is_not_audio() {
        let f = write_wav(&[0, 0, 0, 0], 48_000, 2);
        assert!(!is_audio_wav(f.path()));
    }
}
