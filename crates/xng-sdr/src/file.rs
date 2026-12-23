//! IQ file replay source.

use crate::{IqSource, SdrError};
use num_complex::Complex;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

/// On-disk IQ sample formats (interleaved I/Q).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IqFormat {
    /// 32-bit float I/Q (`.cf32`, `.fc32`, GNU Radio default).
    Cf32,
    /// 16-bit signed I/Q (`.cs16`, `.sc16`).
    Cs16,
    /// 8-bit signed I/Q (`.cs8`, HackRF).
    Cs8,
    /// 8-bit unsigned offset-127.5 I/Q (`.cu8`, RTL-SDR).
    Cu8,
    /// Raw Airspy samples: unsigned 16-bit real at twice the IQ rate
    /// (`airspy_rx -t 4`, `.u16`), turned into IQ by the same converter the
    /// live Airspy backend uses, so a file replays exactly the live path.
    #[cfg(feature = "airspy")]
    U16r,
}

impl IqFormat {
    pub fn bytes_per_sample(&self) -> usize {
        match self {
            IqFormat::Cf32 => 8,
            IqFormat::Cs16 => 4,
            IqFormat::Cs8 | IqFormat::Cu8 => 2,
            // Two raw u16 samples per IQ sample.
            #[cfg(feature = "airspy")]
            IqFormat::U16r => 4,
        }
    }

    /// Guess the format from a file extension.
    pub fn from_extension(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "cf32" | "fc32" | "raw" | "iq" => Some(IqFormat::Cf32),
            "cs16" | "sc16" => Some(IqFormat::Cs16),
            "cs8" | "sc8" => Some(IqFormat::Cs8),
            "cu8" => Some(IqFormat::Cu8),
            #[cfg(feature = "airspy")]
            "u16" | "u16r" => Some(IqFormat::U16r),
            _ => None,
        }
    }
}

impl std::str::FromStr for IqFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "cf32" | "fc32" => Ok(IqFormat::Cf32),
            "cs16" | "sc16" => Ok(IqFormat::Cs16),
            "cs8" | "sc8" => Ok(IqFormat::Cs8),
            "cu8" => Ok(IqFormat::Cu8),
            #[cfg(feature = "airspy")]
            "u16r" | "u16" => Ok(IqFormat::U16r),
            other => Err(format!("unknown IQ format: {other}")),
        }
    }
}

/// Replays a recorded IQ file (or a piped IQ stream) as an [`IqSource`].
pub struct FileIqSource {
    reader: BufReader<Box<dyn Read + Send>>,
    format: IqFormat,
    sample_rate: f64,
    center_freq_hz: u64,
    byte_buf: Vec<u8>,
    #[cfg(feature = "airspy")]
    airspy: Option<(crate::airspy::conv::AirspyConverter, Vec<u16>, Vec<Complex<f32>>)>,
}

impl FileIqSource {
    pub fn open(
        path: impl AsRef<Path>,
        format: IqFormat,
        sample_rate: f64,
        center_freq_hz: u64,
    ) -> Result<Self, SdrError> {
        let file = File::open(path)?;
        Ok(Self::from_reader(Box::new(file), format, sample_rate, center_freq_hz))
    }

    /// Read IQ samples from standard input (ECO-15) — interop with KiwiSDR
    /// `--kiwi-wav` extraction, GNU Radio, and `rx_sdr`/`soapy` pipes. The
    /// format cannot be guessed from a stdin "extension", so the caller must
    /// pass it explicitly.
    pub fn open_stdin(
        format: IqFormat,
        sample_rate: f64,
        center_freq_hz: u64,
    ) -> Self {
        Self::from_reader(Box::new(StoppableStdin::new()), format, sample_rate, center_freq_hz)
    }

    fn from_reader(
        rd: Box<dyn Read + Send>,
        format: IqFormat,
        sample_rate: f64,
        center_freq_hz: u64,
    ) -> Self {
        Self {
            reader: BufReader::with_capacity(1 << 20, rd),
            format,
            sample_rate,
            center_freq_hz,
            byte_buf: Vec::new(),
            #[cfg(feature = "airspy")]
            airspy: None,
        }
    }
}

impl IqSource for FileIqSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn center_freq_hz(&self) -> u64 {
        self.center_freq_hz
    }

    fn read(&mut self, buf: &mut [Complex<f32>]) -> Result<usize, SdrError> {
        let bps = self.format.bytes_per_sample();
        let want = buf.len() * bps;
        self.byte_buf.resize(want, 0);

        // Fill as much as possible (BufReader::read may return short counts).
        let mut filled = 0;
        while filled < want {
            match self.reader.read(&mut self.byte_buf[filled..want])? {
                0 => break,
                n => filled += n,
            }
        }
        let samples = filled / bps;
        if samples == 0 {
            return Err(SdrError::EndOfStream);
        }

        let bytes = &self.byte_buf[..samples * bps];
        match self.format {
            IqFormat::Cf32 => {
                for (i, chunk) in bytes.chunks_exact(8).enumerate() {
                    let re = f32::from_le_bytes(chunk[0..4].try_into().unwrap());
                    let im = f32::from_le_bytes(chunk[4..8].try_into().unwrap());
                    buf[i] = Complex::new(re, im);
                }
            }
            IqFormat::Cs16 => {
                for (i, chunk) in bytes.chunks_exact(4).enumerate() {
                    let re = i16::from_le_bytes(chunk[0..2].try_into().unwrap());
                    let im = i16::from_le_bytes(chunk[2..4].try_into().unwrap());
                    buf[i] = Complex::new(re as f32 / 32768.0, im as f32 / 32768.0);
                }
            }
            IqFormat::Cs8 => {
                for (i, chunk) in bytes.chunks_exact(2).enumerate() {
                    buf[i] = Complex::new(chunk[0] as i8 as f32 / 128.0, chunk[1] as i8 as f32 / 128.0);
                }
            }
            IqFormat::Cu8 => {
                for (i, chunk) in bytes.chunks_exact(2).enumerate() {
                    buf[i] = Complex::new(
                        (chunk[0] as f32 - 127.5) / 127.5,
                        (chunk[1] as f32 - 127.5) / 127.5,
                    );
                }
            }
            #[cfg(feature = "airspy")]
            IqFormat::U16r => {
                let (conv, raw, iq) = self
                    .airspy
                    .get_or_insert_with(|| (crate::airspy::conv::AirspyConverter::new(), Vec::new(), Vec::new()));
                raw.clear();
                raw.extend(bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])));
                iq.clear();
                conv.process(raw, iq);
                buf[..iq.len()].copy_from_slice(iq);
                return Ok(iq.len());
            }
        }
        Ok(samples)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn reads_cf32() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        let samples = [(1.0f32, -0.5f32), (0.25, 0.75)];
        for (re, im) in samples {
            tmp.write_all(&re.to_le_bytes()).unwrap();
            tmp.write_all(&im.to_le_bytes()).unwrap();
        }
        tmp.flush().unwrap();

        let mut src = FileIqSource::open(tmp.path(), IqFormat::Cf32, 48000.0, 0).unwrap();
        let mut buf = vec![Complex::new(0.0, 0.0); 16];
        let n = src.read(&mut buf).unwrap();
        assert_eq!(n, 2);
        assert_eq!(buf[0], Complex::new(1.0, -0.5));
        assert_eq!(buf[1], Complex::new(0.25, 0.75));
        assert!(matches!(src.read(&mut buf), Err(SdrError::EndOfStream)));
    }

    #[test]
    fn reads_cu8_rtlsdr_style() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        tmp.write_all(&[255u8, 0u8]).unwrap(); // ~(+1, -1)
        tmp.flush().unwrap();

        let mut src = FileIqSource::open(tmp.path(), IqFormat::Cu8, 2_400_000.0, 0).unwrap();
        let mut buf = vec![Complex::new(0.0, 0.0); 4];
        assert_eq!(src.read(&mut buf).unwrap(), 1);
        assert!((buf[0].re - 1.0).abs() < 0.01);
        assert!((buf[0].im + 1.0).abs() < 0.01);
    }

    /// Writes `bytes` to a temp file, then reads it back in `chunk`-sample
    /// reads until end of stream. Returns the samples and each read's count.
    fn read_all(bytes: &[u8], format: IqFormat, chunk: usize) -> (Vec<Complex<f32>>, Vec<usize>) {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        tmp.write_all(bytes).unwrap();
        tmp.flush().unwrap();

        let mut src = FileIqSource::open(tmp.path(), format, 2_400_000.0, 0).unwrap();
        let mut buf = vec![Complex::new(0.0, 0.0); chunk];
        let mut out = Vec::new();
        let mut counts = Vec::new();
        loop {
            match src.read(&mut buf) {
                Ok(n) => {
                    counts.push(n);
                    out.extend_from_slice(&buf[..n]);
                }
                Err(SdrError::EndOfStream) => break,
                Err(e) => panic!("unexpected read error: {e}"),
            }
        }
        (out, counts)
    }

    #[test]
    fn reads_cu8_all_values_bit_exact() {
        let bytes: Vec<u8> = (0..=255u8).flat_map(|x| [x, 255 - x]).collect();
        let (out, counts) = read_all(&bytes, IqFormat::Cu8, 100);
        assert_eq!(counts, [100, 100, 56]);
        assert_eq!(out.len(), 256);
        for (x, s) in (0..=255u8).zip(&out) {
            let q = 255 - x;
            assert_eq!(s.re.to_bits(), ((x as f32 - 127.5) / 127.5).to_bits(), "I={x}");
            assert_eq!(s.im.to_bits(), ((q as f32 - 127.5) / 127.5).to_bits(), "Q={q}");
        }
    }

    #[test]
    fn reads_cs16_bit_exact() {
        let mut values = vec![i16::MIN, -1, 0, 1, i16::MAX];
        values.extend((i16::MIN..=i16::MAX).step_by(257));
        // Pair each value with its bitwise complement so I and Q differ.
        let bytes: Vec<u8> = values
            .iter()
            .flat_map(|&v| {
                let mut b = [0u8; 4];
                b[0..2].copy_from_slice(&v.to_le_bytes());
                b[2..4].copy_from_slice(&(!v).to_le_bytes());
                b
            })
            .collect();
        let (out, counts) = read_all(&bytes, IqFormat::Cs16, 64);
        assert_eq!(counts.iter().sum::<usize>(), values.len());
        assert_eq!(*counts.last().unwrap(), values.len() % 64);
        assert_eq!(out.len(), values.len());
        for (&v, s) in values.iter().zip(&out) {
            assert_eq!(s.re.to_bits(), (v as f32 / 32768.0).to_bits(), "I={v}");
            assert_eq!(s.im.to_bits(), ((!v) as f32 / 32768.0).to_bits(), "Q={}", !v);
        }
    }

    #[test]
    fn reads_cs8_bit_exact() {
        let bytes: Vec<u8> =
            (i8::MIN..=i8::MAX).flat_map(|v| [v as u8, v.wrapping_neg() as u8]).collect();
        let (out, counts) = read_all(&bytes, IqFormat::Cs8, 100);
        assert_eq!(counts, [100, 100, 56]);
        assert_eq!(out.len(), 256);
        for (v, s) in (i8::MIN..=i8::MAX).zip(&out) {
            let q = v.wrapping_neg();
            assert_eq!(s.re.to_bits(), (v as f32 / 128.0).to_bits(), "I={v}");
            assert_eq!(s.im.to_bits(), (q as f32 / 128.0).to_bits(), "Q={q}");
        }
    }

    #[test]
    fn partial_trailing_sample_is_dropped() {
        // 3 full Cs16 samples plus 2 stray bytes: the incomplete sample is ignored.
        let mut bytes = Vec::new();
        for v in [100i16, -200, 300, -400, 500, -600] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        bytes.extend_from_slice(&[0xAA, 0xBB]);
        let (out, counts) = read_all(&bytes, IqFormat::Cs16, 2);
        assert_eq!(counts, [2, 1]);
        assert_eq!(out[2], Complex::new(500.0 / 32768.0, -600.0 / 32768.0));
    }

    #[test]
    fn format_from_extension() {
        assert_eq!(IqFormat::from_extension(Path::new("x.cf32")), Some(IqFormat::Cf32));
        assert_eq!(IqFormat::from_extension(Path::new("x.cu8")), Some(IqFormat::Cu8));
        assert_eq!(IqFormat::from_extension(Path::new("x.wav")), None);
    }
}

static STDIN_STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Make a source reading standard input report end of input at its next
/// read, even while the pipe is open and idle. Called when the process is
/// asked to stop: a read blocked on a quiet pipe would otherwise hold the
/// session until whatever feeds the pipe closes it.
pub fn stop_stdin() {
    STDIN_STOP.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Standard input read on a helper thread, so a read can give up when
/// [`stop_stdin`] was called.
pub struct StoppableStdin {
    rx: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    pending: Vec<u8>,
    at: usize,
    done: bool,
}

impl Default for StoppableStdin {
    fn default() -> Self {
        Self::new()
    }
}

impl StoppableStdin {
    /// Start reading standard input.
    pub fn new() -> Self {
        Self::from_reader(std::io::stdin())
    }

    fn from_reader<R: Read + Send + 'static>(mut rd: R) -> Self {
        // A small bound keeps the pipe's own back-pressure.
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let _ = std::thread::Builder::new().name("stdin-iq".into()).spawn(move || loop {
            let mut buf = vec![0u8; 64 * 1024];
            let item = match rd.read(&mut buf) {
                Ok(n) => {
                    buf.truncate(n);
                    Ok(buf)
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => Err(e),
            };
            let last = !matches!(&item, Ok(b) if !b.is_empty());
            if tx.send(item).is_err() || last {
                break;
            }
        });
        Self { rx, pending: Vec::new(), at: 0, done: false }
    }
}

impl Read for StoppableStdin {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        use std::sync::atomic::Ordering;
        use std::sync::mpsc::RecvTimeoutError;
        while self.at == self.pending.len() {
            if self.done || STDIN_STOP.load(Ordering::Relaxed) {
                return Ok(0);
            }
            match self.rx.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(Ok(b)) if b.is_empty() => self.done = true,
                Ok(Ok(b)) => {
                    self.pending = b;
                    self.at = 0;
                }
                Ok(Err(e)) => {
                    self.done = true;
                    return Err(e);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => self.done = true,
            }
        }
        let n = out.len().min(self.pending.len() - self.at);
        out[..n].copy_from_slice(&self.pending[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

#[cfg(test)]
mod stdin_tests {
    use super::*;

    /// A pipe that stays open and quiet after its first bytes.
    struct Quiet(Option<Vec<u8>>);
    impl Read for Quiet {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            match self.0.take() {
                Some(b) => {
                    out[..b.len()].copy_from_slice(&b);
                    Ok(b.len())
                }
                None => loop {
                    std::thread::park();
                },
            }
        }
    }

    #[test]
    fn piped_input_is_passed_on_and_ends_at_end_of_input() {
        let mut s = StoppableStdin::from_reader(std::io::Cursor::new((0..=255u8).cycle().take(200_000).collect::<Vec<_>>()));
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        assert_eq!(all.len(), 200_000);
        assert!(all.iter().enumerate().all(|(i, &b)| b == (i % 256) as u8));
    }

    #[test]
    fn a_stop_request_ends_a_read_on_a_quiet_pipe() {
        let mut s = StoppableStdin::from_reader(Quiet(Some(vec![1, 2, 3])));
        let mut buf = [0u8; 8];
        assert_eq!(s.read(&mut buf).unwrap(), 3);
        let t = std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(150));
            stop_stdin();
        });
        let started = std::time::Instant::now();
        assert_eq!(s.read(&mut buf).unwrap(), 0);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        t.join().unwrap();
        STDIN_STOP.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}
