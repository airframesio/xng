//! Native rail End-of-Train / Head-of-Train (EOT/HOT) telemetry decode core
//! for xng.
//!
//! North-American rail uses a short two-way telemetry link between the
//! locomotive (HOT, Head-of-Train) and the rear-car device (EOT,
//! End-of-Train): the EOT periodically reports brake-pipe pressure, motion,
//! marker-light and battery status to the head end, and the head end can
//! command the EOT (e.g. emergency brake). On air it is narrowband FM carrying
//! 1200 bit/s audio FSK (1200 Hz mark, 1800 Hz space, NRZ):
//!
//! - EOT -> HOT (rear-to-front telemetry): 457.9375 MHz
//! - HOT -> EOT (front-to-rear command):   452.9375 MHz
//!
//! (frequencies + 1200-baud FSK per SIGIDWIKI "End of Train Device (EOTD)").
//!
//! This crate implements both layers, bottom-up:
//!
//! - [`demod`] — AFSK tone correlators, several slicers and bit-clock
//!   phases, frame-sync hunt and BCH repair, on receiver audio.
//! - [`frame`] — the AAR S-9152
//!   reverse-engineered field map (anchored to the cited PyEOT / EOTDecode
//!   decoders, see `frame.rs`).
//! - [`bch`] — the 18-bit ciphered BCH(63,45) data-block check.
//! - [`modulate`] — waveform synthesis used ONLY by tests.
//!
//! VERIFICATION POSTURE: the DECODE/framing layer is verified against the
//! documented field map (a hand-built spec packet whose fields the decoder
//! recovers AND whose BCH check verifies). The DEMOD layer is checked on the
//! PyEOT sample recording (`tests/offair.rs` when xng-corpus `iq/eot/` is
//! present, `examples/eot_wav.rs`) and by synthetic `modulate -> AWGN ->
//! demod` runs (the `*_synth_iq` tests). The layouts agree with AAR S-5701
//! (checked against a licensed copy, docs/notes/EOT.md). [`hot`] decodes the
//! head end's commands (S-5701 layout, synthetic IQ only so far).

pub mod bch;
pub mod demod;
pub mod frame;
pub mod hot;
pub mod modulate;

pub use frame::EotFrame;
pub use hot::HotCommand;

use chrono::Utc;
use num_complex::Complex;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// Internal channel rate: 20 samples per 1200 bit/s bit, comfortably above
/// the 1800 Hz space tone and the FM signal's ~9 kHz width.
pub const CHANNEL_RATE: f64 = 24_000.0;
/// One-sided DDC passband: the FM signal (about ±3 kHz deviation plus the
/// 1800 Hz tone) and a realistic tuning offset.
pub const CHANNEL_PASSBAND_HZ: f64 = 6_000.0;

/// On-air RF facts (informational; SIGIDWIKI EOTD).
pub mod params {
    /// Data rate, bit/s (NRZ audio FSK).
    pub const BAUD: f64 = 1200.0;
    /// EOT -> HOT (rear-to-front telemetry) center frequency, Hz.
    pub const FREQ_EOT_TO_HOT: u64 = 457_937_500;
    /// HOT -> EOT (front-to-rear command) center frequency, Hz.
    pub const FREQ_HOT_TO_EOT: u64 = 452_937_500;
}

/// The 17-bit on-air hunt run: `101010` (bit-sync tail) + the 11-bit frame
/// sync word, per the cited decoders' `10101011100010010` search.
fn hunt_pattern() -> Vec<u8> {
    let mut p = frame::BIT_SYNC_TAIL.to_vec();
    p.extend_from_slice(&frame::FRAME_SYNC);
    p
}

/// Scan a logical bit stream for the hunt pattern and decode every aligned
/// 74-bit packet that follows. Returns the parsed frames.
///
/// The hunt pattern's last 11 bits are the frame sync, which becomes
/// `packet[0:11]`, so a match at index `i` means the packet starts at
/// `i + BIT_SYNC_TAIL.len()`.
pub fn scan_bits(bits: &[u8]) -> Vec<EotFrame> {
    let pat = hunt_pattern();
    let sync_off = frame::BIT_SYNC_TAIL.len();
    let mut out = Vec::new();
    if bits.len() < pat.len() {
        return out;
    }
    let mut i = 0;
    while i + pat.len() <= bits.len() {
        if bits[i..i + pat.len()] == pat[..] {
            let start = i + sync_off;
            if start + frame::PACKET_BITS <= bits.len() {
                let end = (start + frame::PACKET_BITS + 1).min(bits.len());
                if let Some(f) = frame::parse_packet(&bits[start..end]) {
                    out.push(f);
                    // Skip past this packet to avoid re-matching inside it.
                    i = start + frame::PACKET_BITS;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// One fully decoded EOT/HOT frame plus the raw packet bits it came from.
#[derive(Debug, Clone)]
pub struct EotDecodedFrame {
    /// Parsed telemetry fields.
    pub frame: EotFrame,
    /// The 74 raw packet bits (sync + data + check), one byte per bit, after
    /// any BCH repair, then the trailer bit when the demod could read it.
    pub packet_bits: Vec<u8>,
    /// Bits the BCH repair flipped.
    pub corrected: u32,
}

/// Decodes EOT/HOT packets from receiver audio (FM-discriminator output, such
/// as a WAV recording or the audio out of a scanner) at any rate >= 8 kS/s.
pub struct EotAudioDecoder {
    demod: demod::AfskDemod,
    packets: Vec<demod::DemodPacket>,
}

impl EotAudioDecoder {
    /// Decoder for audio at `rate` samples/s.
    pub fn new(rate: f64) -> Self {
        Self {
            demod: demod::AfskDemod::new(rate),
            packets: Vec::new(),
        }
    }

    /// Feed audio; returns newly completed frames.
    pub fn process(&mut self, audio: &[f32]) -> Vec<EotDecodedFrame> {
        self.packets.clear();
        self.demod.process(audio, &mut self.packets);
        self.frames()
    }

    /// End of input: returns the frames still held for the trailer vote.
    pub fn finish(&mut self) -> Vec<EotDecodedFrame> {
        self.packets.clear();
        self.demod.finish(&mut self.packets);
        self.frames()
    }

    fn frames(&mut self) -> Vec<EotDecodedFrame> {
        self.packets
            .drain(..)
            .filter_map(|p| {
                frame::parse_packet(&p.bits).map(|frame| EotDecodedFrame {
                    frame,
                    packet_bits: p.bits,
                    corrected: p.corrected,
                })
            })
            .collect()
    }

    /// HOT -> EOT commands decoded since the last call.
    pub fn take_commands(&mut self) -> Vec<HotCommand> {
        self.demod.take_commands().into_iter().map(|c| c.command).collect()
    }
}

/// Decodes one EOT/HOT channel out of a wideband (or channel-rate) capture.
///
/// Mirrors the NAVTEX [`crate`]-template contract: owns an internal [`Ddc`]
/// that mixes by `freq_offset_hz` and decimates the capture to
/// [`CHANNEL_RATE`], FM-demodulates the channel to audio and runs the AFSK
/// demod ([`EotAudioDecoder`]) on it.
pub struct EotChannelDecoder {
    ddc: Option<Ddc>,
    audio: EotAudioDecoder,
    prev: Complex<f32>,
    level: f32,
    channel_buf: Vec<Complex<f32>>,
    audio_buf: Vec<f32>,
}

impl EotChannelDecoder {
    /// `input_rate` is any capture rate >= [`CHANNEL_RATE`]; a non-integer
    /// multiple is resampled by the DDC. `freq_offset_hz` is the EOT channel
    /// center relative to the capture center (0 if already centered on the
    /// carrier).
    pub fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        let ddc = if (input_rate - CHANNEL_RATE).abs() < 1e-6 && freq_offset_hz.abs() < 1e-6 {
            None
        } else {
            Some(Ddc::new(
                input_rate,
                CHANNEL_RATE,
                freq_offset_hz,
                CHANNEL_PASSBAND_HZ,
            )?)
        };
        Ok(Self {
            ddc,
            audio: EotAudioDecoder::new(CHANNEL_RATE),
            prev: Complex::new(0.0, 0.0),
            level: 0.0,
            channel_buf: Vec::new(),
            audio_buf: Vec::new(),
        })
    }

    /// Feed capture IQ; returns newly completed EOT/HOT frames.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<EotDecodedFrame> {
        let channel: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                self.channel_buf.clear();
                ddc.process(input, &mut self.channel_buf);
                &self.channel_buf
            }
            None => input,
        };
        // FM discriminator: instantaneous frequency, which is the receiver
        // audio the AFSK tones ride on.
        self.audio_buf.clear();
        for &x in channel {
            self.level += 0.002 * (x.norm_sqr() - self.level);
            self.audio_buf.push((x * self.prev.conj()).arg());
            self.prev = x;
        }
        self.audio.process(&self.audio_buf)
    }

    /// End of input: returns the frames still held for the trailer vote.
    pub fn finish(&mut self) -> Vec<EotDecodedFrame> {
        self.audio.finish()
    }

    /// HOT -> EOT commands decoded since the last call.
    pub fn take_commands(&mut self) -> Vec<HotCommand> {
        self.audio.take_commands()
    }

    /// Smoothed channel power level in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        10.0 * self.level.max(1e-12).log10()
    }
}

/// Convert a decoded HOT -> EOT command into the normalized bus message
/// (`kind` "hot"; `crc_ok` means a copy, or the majority of the three,
/// passed BCH(63,30) and its parity bit).
pub fn command_to_message(c: &HotCommand, frequency_hz: u64, level_dbfs: f32, source: Provenance) -> Message {
    let details = serde_json::to_value(c).unwrap_or(serde_json::Value::Null);
    Message {
        mode: Mode::Eot,
        timestamp: Utc::now(),
        frequency_hz,
        signal: SignalQuality {
            rssi_db: Some(level_dbfs),
            ..Default::default()
        },
        decode: DecodeQuality {
            crc_ok: true,
            fec_corrected: Some(c.corrected),
            errors: None,
        },
        body: MessageBody::Eot {
            kind: "hot".to_string(),
            details,
        },
        raw: Some(hot::info_bits(c.unit_addr, c.command)),
        source,
    }
}

/// Convert a decoded EOT/HOT frame into the normalized bus message.
///
/// `kind` is `"eot"` for rear-to-front telemetry; `is_hot` forces `"hot"`.
/// The HOT -> EOT commands have their own layout and go through
/// [`command_to_message`]. `details` is the [`EotFrame`] JSON.
/// `decode.crc_ok` is set from the BCH check. `raw` carries the packed packet
/// bits (one byte per bit).
pub fn to_message(
    f: &EotDecodedFrame,
    frequency_hz: u64,
    level_dbfs: f32,
    is_hot: bool,
    source: Provenance,
) -> Message {
    let kind = if is_hot { "hot" } else { "eot" }.to_string();
    let details = serde_json::to_value(&f.frame).unwrap_or(serde_json::Value::Null);
    Message {
        mode: Mode::Eot,
        timestamp: Utc::now(),
        frequency_hz,
        signal: SignalQuality {
            rssi_db: Some(level_dbfs),
            ..Default::default()
        },
        decode: DecodeQuality {
            crc_ok: f.frame.bch_ok,
            fec_corrected: Some(f.corrected),
            errors: None,
        },
        body: MessageBody::Eot { kind, details },
        raw: Some(f.packet_bits.clone()),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_are_documented_values() {
        assert_eq!(params::BAUD, 1200.0);
        assert_eq!(params::FREQ_EOT_TO_HOT, 457_937_500);
        assert_eq!(params::FREQ_HOT_TO_EOT, 452_937_500);
    }

    #[test]
    fn channel_rate_is_integer_bit_multiple() {
        let samples_per_bit = CHANNEL_RATE / demod::BAUD;
        assert_eq!(
            samples_per_bit.fract(),
            0.0,
            "{samples_per_bit} samples/bit"
        );
        let min_rate = 2.0 * CHANNEL_PASSBAND_HZ;
        assert!(CHANNEL_RATE >= min_rate, "{CHANNEL_RATE} < {min_rate}");
    }

    #[test]
    fn hunt_pattern_is_cited_search_run() {
        // PyEOT/EOTDecode hunt for "10101011100010010".
        let expect: Vec<u8> = "10101011100010010".bytes().map(|b| b - b'0').collect();
        assert_eq!(hunt_pattern(), expect);
    }
}
