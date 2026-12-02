//! Native Radiosonde decode core for xng — Vaisala RS41 (RS41-SG / -SGP),
//! the most widely flown operational radiosonde worldwide.
//!
//! This crate decodes an RS41 *frame* (bytes -> structured fields). The
//! pipeline a frame goes through:
//!
//! 1. **De-whitening** ([`whitening`]): XOR the on-air bytes (after the
//!    8-byte header) against the fixed 64-byte mask.
//! 2. **Forward error correction** ([`rs`]): two interleaved
//!    RS(255,231) codewords over GF(2^8), correcting up to 12 byte errors
//!    each.
//! 3. **Sub-block parsing** ([`frame`]): the `ID | LEN | DATA | CRC16`
//!    chain — STATUS (serial, frame#, battery), GPS-INFO (week, TOW),
//!    GPS-POS (ECEF -> lat/lon/alt + velocity), PTU (raw T/H/P + this
//!    frame's calibration sub-frame).
//!
//! The GFSK demodulator front-end (wideband IQ -> on-air frame bytes) lives
//! in [`demod`] + [`framer`] and is wired through [`SondeChannelDecoder`];
//! it reuses the AIS discriminator + integrate-and-dump structure (GMSK and
//! GFSK share it) per the workspace channelized-decoder contract. The
//! modulate->demod validation path ([`modulate`]) is self-generated (see
//! PROVENANCE.md); the decode core below stays oracle-anchored.
//!
//! Every protocol fact (offsets, the whitening mask, CRC variant, the RS
//! field/interleave, and the ECEF formula) is sourced from rs1729/RS and
//! verified in tests against that project's published worked example and
//! sample frames (`rs41.txt`).

pub mod crc;
pub mod demod;
pub mod dfm;
pub mod frame;
pub mod framer;
pub mod fsk;
pub mod gf256;
pub mod imet;
pub mod imet54;
pub mod lms6;
pub mod m10;
pub mod modulate;
pub mod mrz;
pub mod mts01;
pub mod report;
pub mod rs;
pub mod types;
pub mod whitening;

use chrono::Utc;
use num_complex::Complex;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

pub use frame::{
    decode_frame, ecef_to_geodetic, CrcStatus, DecodeError, GpsPos, GpsTime, Ptu, Rs41Frame,
};
pub use report::{GpsFix, SondeReport};
pub use rs::{Rs41Rs, RsResult};

/// Internal demod sample rate: 10 samples/symbol at 4800 bd.
pub const CHANNEL_RATE: f64 = 48_000.0;
/// One-sided DDC passband. RS41 GFSK is ~±2.4 kHz deviation (mod index ≈ 1)
/// at 4800 bd; a ~7 kHz one-sided passband keeps the FSK sidebands plus a
/// margin for residual carrier offset.
pub const CHANNEL_PASSBAND_HZ: f64 = 7_000.0;

/// Result of running the FEC + frame decode on a de-whitened frame.
#[derive(Debug, Clone)]
pub struct Decoded {
    /// Reed-Solomon correction result.
    pub rs: RsResult,
    /// The decoded frame.
    pub frame: Rs41Frame,
    /// The de-whitened, RS-corrected wire frame (header `86 35 F4 40 …`).
    pub wire_bytes: Vec<u8>,
}

/// Decode an already-de-whitened, on-air-length RS41 frame: run Reed-Solomon
/// correction (in place on a copy), then parse the sub-blocks.
///
/// `frame` is the de-whitened byte stream beginning with the 8-byte sync
/// header (`86 35 F4 40 ...`), length 320 (standard) or up to 518
/// (extended). This is the form of the published rs1729/RS sample frames.
pub fn decode_dewhitened(frame: &[u8]) -> Result<Decoded, DecodeError> {
    if frame.len() < frame::STD_FRAME_LEN {
        return Err(DecodeError::TooShort(frame.len()));
    }
    let mut buf = frame.to_vec();
    let rs = Rs41Rs::new();
    let rs_result = rs.correct_frame(&mut buf);
    let decoded = decode_frame(&buf)?;
    Ok(Decoded {
        rs: rs_result,
        frame: decoded,
        wire_bytes: buf,
    })
}

/// Decode a raw on-air RS41 frame: de-whiten, then [`decode_dewhitened`].
///
/// `on_air` begins with the *de-whitened* 8-byte header (`86 35 F4 40 …`)
/// followed by the whitened body — the form produced by [`SondeChannelDecoder`]
/// after it de-whitens the recovered sync header in place. (The body is
/// de-whitened here; the header passes through unchanged, matching the
/// `whitening::dewhiten_frame` contract.)
pub fn decode_on_air(on_air: &[u8]) -> Result<Decoded, DecodeError> {
    let mut buf = on_air.to_vec();
    whitening::dewhiten_frame(&mut buf);
    decode_dewhitened(&buf)
}

/// Decodes one RS41 radiosonde channel out of a wideband (or already
/// channel-rate) capture.
///
/// Pipeline: wideband IQ → [`Ddc`] (mix by `freq_offset_hz`, decimate to
/// [`CHANNEL_RATE`]) → [`demod::GfskDemod`] (frequency discriminator + offset
/// tracking + integrate-and-dump → hard NRZ bits) → [`framer::Framer`] (sync
/// correlation + LSB-first byte packing → on-air whitened frame) →
/// [`decode_on_air`] (de-whiten + interleaved RS(255,231) + sub-block parse).
pub struct SondeChannelDecoder {
    ddc: Option<Ddc>,
    demod: demod::GfskDemod,
    framer: framer::Framer,
    channel_buf: Vec<Complex<f32>>,
    bit_buf: Vec<u8>,
    frame_buf: Vec<Vec<u8>>,
    others: OtherTypes,
}

/// One decoded frame of any sonde type.
#[derive(Debug, Clone)]
pub enum SondeFrame {
    /// Vaisala RS41 (its own demodulator and frame decoder).
    Rs41(Decoded),
    /// Every other type, already in the shared report shape.
    Report(SondeReport),
}

impl SondeFrame {
    /// The normalized xng message for this frame.
    pub fn to_message(&self, frequency_hz: u64, level_dbfs: f32, source: Provenance) -> Message {
        match self {
            SondeFrame::Rs41(d) => to_message(d, frequency_hz, level_dbfs, source),
            SondeFrame::Report(r) => r.to_message(frequency_hz, level_dbfs, source),
        }
    }
}

/// Sample rate the non-RS41 decoders run at (10 samples per M10 symbol).
pub const OTHER_RATE: f64 = 96_000.0;
/// One-sided passband for the non-RS41 decoders: M10/M20 at 9.6 kBd need
/// more than RS41's 7 kHz.
pub const OTHER_PASSBAND_HZ: f64 = 12_000.0;

/// The non-RS41 decoders, all fed from one shared FM discriminator.
struct OtherTypes {
    /// Own channel filter when the capture is wide enough, else the RS41
    /// channel is reused.
    ddc: Option<Ddc>,
    iq: Vec<Complex<f32>>,
    disc: fsk::Discriminator,
    freq: Vec<f32>,
    /// Frequency before DC removal (MTS01).
    raw_freq: Vec<f32>,
    soft: Vec<f32>,
    dfm_slicer: fsk::SymbolSlicer,
    dfm: dfm::DfmDecoder,
    /// M10 (9615 bd) and M20 / newer M10 (9600 bd).
    m10_slicers: [fsk::SymbolSlicer; 2],
    m10: [m10::M10Decoder; 2],
    /// Recent M10/M20 frames, so a frame both rates found is reported once.
    recent_m10: std::collections::VecDeque<Vec<u8>>,
    imet: imet::ImetDecoder,
    imet54_slicer: fsk::SymbolSlicer,
    imet54: imet54::Imet54Decoder,
    lms6_slicer: fsk::SymbolSlicer,
    lms6: lms6::Lms6Decoder,
    mrz_slicer: fsk::SymbolSlicer,
    mrz: mrz::MrzDecoder,
    mts01: mts01::Mts01Decoder,
}

impl OtherTypes {
    fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        let (ddc, rate) = if input_rate >= OTHER_RATE - 1e-6 {
            let ddc = Ddc::new(input_rate, OTHER_RATE, freq_offset_hz, OTHER_PASSBAND_HZ)?;
            (Some(ddc), OTHER_RATE)
        } else {
            (None, CHANNEL_RATE)
        };
        Ok(Self {
            ddc,
            iq: Vec::new(),
            disc: fsk::Discriminator::new(),
            freq: Vec::new(),
            raw_freq: Vec::new(),
            soft: Vec::new(),
            dfm_slicer: fsk::SymbolSlicer::new(rate, dfm::BAUD),
            dfm: dfm::DfmDecoder::new(),
            m10_slicers: [
                fsk::SymbolSlicer::new(rate, m10::BAUD_M10),
                fsk::SymbolSlicer::new(rate, m10::BAUD_M20),
            ],
            m10: [m10::M10Decoder::new(), m10::M10Decoder::new()],
            recent_m10: Default::default(),
            imet: imet::ImetDecoder::new(rate),
            imet54_slicer: fsk::SymbolSlicer::new(rate, imet54::BAUD),
            imet54: imet54::Imet54Decoder::new(),
            lms6_slicer: fsk::SymbolSlicer::new(rate, lms6::BAUD),
            lms6: lms6::Lms6Decoder::new(),
            mrz_slicer: fsk::SymbolSlicer::new(rate, mrz::BAUD),
            mrz: mrz::MrzDecoder::new(),
            mts01: mts01::Mts01Decoder::new(rate),
        })
    }

    /// `input` is the capture as given; `channel` the RS41 channel, used
    /// when this decoder has no filter of its own.
    fn process(
        &mut self,
        input: &[Complex<f32>],
        channel: &[Complex<f32>],
        out: &mut Vec<SondeFrame>,
    ) {
        let iq = match &mut self.ddc {
            Some(ddc) => {
                self.iq.clear();
                ddc.process(input, &mut self.iq);
                &self.iq
            }
            None => channel,
        };
        self.disc
            .process_with_raw(iq, &mut self.freq, &mut self.raw_freq);
        for i in 0..2 {
            self.soft.clear();
            self.m10_slicers[i].process(&self.freq, &mut self.soft);
            for f in self.m10[i].process(&self.soft) {
                // Both rates can lock on one frame: report it once.
                if self.recent_m10.contains(&f) {
                    continue;
                }
                if let Some(r) = m10::decode(&f) {
                    out.push(SondeFrame::Report(r));
                }
                if self.recent_m10.len() == 8 {
                    self.recent_m10.pop_front();
                }
                self.recent_m10.push_back(f);
            }
        }
        out.extend(
            self.imet
                .process(&self.freq)
                .into_iter()
                .map(SondeFrame::Report),
        );
        self.soft.clear();
        self.imet54_slicer.process(&self.freq, &mut self.soft);
        out.extend(
            self.imet54
                .process(&self.soft)
                .into_iter()
                .map(SondeFrame::Report),
        );
        self.soft.clear();
        self.lms6_slicer.process(&self.freq, &mut self.soft);
        out.extend(
            self.lms6
                .process(&self.soft)
                .into_iter()
                .map(SondeFrame::Report),
        );
        self.soft.clear();
        self.mrz_slicer.process(&self.freq, &mut self.soft);
        out.extend(
            self.mrz
                .process(&self.soft)
                .into_iter()
                .map(SondeFrame::Report),
        );
        out.extend(
            self.mts01
                .process(&self.freq, &self.raw_freq)
                .into_iter()
                .map(SondeFrame::Report),
        );
        self.soft.clear();
        self.dfm_slicer.process(&self.freq, &mut self.soft);
        out.extend(
            self.dfm
                .process(&self.soft)
                .into_iter()
                .map(SondeFrame::Report),
        );
    }
}

impl SondeChannelDecoder {
    /// `input_rate` is any capture rate ≥ [`CHANNEL_RATE`]; a non-integer
    /// multiple is resampled by the DDC. `freq_offset_hz` is the sonde channel
    /// center relative to the capture center (e.g. a 404.0 MHz sonde in a
    /// capture centered elsewhere in the ~400–406 MHz sonde band).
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
            demod: demod::GfskDemod::new(),
            framer: framer::Framer::new(),
            channel_buf: Vec::new(),
            bit_buf: Vec::new(),
            frame_buf: Vec::new(),
            others: OtherTypes::new(input_rate, freq_offset_hz)?,
        })
    }

    /// Feed wideband IQ; returns every RS41 frame whose STATUS sub-block
    /// decodes (after de-whitening + RS correction).
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<Decoded> {
        self.process_frames(input)
            .into_iter()
            .filter_map(|f| match f {
                SondeFrame::Rs41(d) => Some(d),
                SondeFrame::Report(_) => None,
            })
            .collect()
    }

    /// Feed wideband IQ; returns the frames of every sonde type heard
    /// (RS41, DFM, ...). Every type's decoder runs on the channel at once,
    /// so the channel needs no type setting.
    pub fn process_frames(&mut self, input: &[Complex<f32>]) -> Vec<SondeFrame> {
        let channel: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                self.channel_buf.clear();
                ddc.process(input, &mut self.channel_buf);
                &self.channel_buf
            }
            None => input,
        };

        self.bit_buf.clear();
        self.demod.process(channel, &mut self.bit_buf);

        self.frame_buf.clear();
        self.framer.process(&self.bit_buf, &mut self.frame_buf);

        let mut out = Vec::new();
        self.others.process(input, channel, &mut out);
        for on_air in self.frame_buf.drain(..) {
            // The framer yields the on-air *whitened* frame (header
            // `10 B6 CA 11 …`). `decode_on_air` expects the header already
            // de-whitened, so de-whiten the 8 header bytes here, then hand the
            // header-de-whitened / body-whitened buffer to the decode core.
            let mut buf = on_air;
            whitening::xor_mask(&mut buf[..whitening::HEADER.len()], 0);
            if let Ok(d) = decode_on_air(&buf) {
                out.push(SondeFrame::Rs41(d));
            }
        }
        out
    }

    /// Smoothed channel power level in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        self.demod.level_dbfs()
    }
}

/// Convert a decoded RS41 frame into the normalized message model.
///
/// Emits [`MessageBody::Sonde`] with `kind = "rs41"` and `details` = the
/// decoded [`Rs41Frame`] as JSON. `decode.crc_ok` is the STATUS sub-block CRC
/// (always true here, since a frame only reaches this point when STATUS
/// decodes); `fec_corrected` carries the RS byte-correction count. `raw` is
/// the de-whitened, RS-corrected wire frame.
pub fn to_message(d: &Decoded, frequency_hz: u64, level_dbfs: f32, source: Provenance) -> Message {
    let fec = d.rs.total_corrected();
    Message {
        mode: Mode::Sonde,
        timestamp: Utc::now(),
        frequency_hz,
        signal: SignalQuality {
            rssi_db: Some(level_dbfs),
            ..Default::default()
        },
        decode: DecodeQuality {
            crc_ok: d.frame.crc.status,
            fec_corrected: Some(fec as u32),
            errors: None,
        },
        body: MessageBody::Sonde {
            kind: "rs41".to_string(),
            details: serde_json::to_value(&d.frame).unwrap_or(serde_json::Value::Null),
        },
        raw: Some(d.wire_bytes.clone()),
        source,
    }
}
