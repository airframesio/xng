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
//!    frame's calibration sub-frame), GPS raw measurements, XDATA
//!    ([`xdata`]) and the encrypted blocks of the RS41-SGM.
//! 4. **Per-sonde state** ([`session`]): the 51-fragment calibration table
//!    ([`calib`]) turns raw PTU counts into temperature, humidity and
//!    pressure ([`ptu`]); the flight tracker ([`track`]) adds a smoothed
//!    ascent rate, flight phase and burst detection.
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

pub mod calib;
pub mod cf06;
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
pub mod meisei;
pub mod modulate;
pub mod mrz;
pub mod mts01;
pub mod narrow;
pub mod ptu;
pub mod report;
pub mod rs;
pub mod rs92;
pub mod scanner;
pub mod session;
pub mod soft;
pub mod softdec;
pub mod softfec;
pub mod srs;
pub mod track;
pub mod types;
pub mod whitening;
pub mod wxr;
pub mod xdata;

use chrono::Utc;
use num_complex::Complex;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

pub use calib::CalibrationTable;
pub use frame::{
    decode_frame, ecef_to_geodetic, CrcStatus, DecodeError, GpsPos, GpsTime, Ptu, Rs41Frame,
    StatusInfo,
};
pub use report::{GpsFix, SondeReport};
pub use rs::{Rs41Rs, RsResult};
pub use session::Rs41Session;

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
/// [`CHANNEL_RATE`]) → [`soft::Rs41SoftDemod`] (carrier estimate, per-tone
/// matched filters, soft sync correlation → soft bits per frame) →
/// [`softdec::SoftDecoder`] (de-whiten, Reed-Solomon with erasure retries
/// and hints from earlier frames, sub-block parse).
pub struct SondeChannelDecoder {
    ddc: Option<Ddc>,
    demod: soft::Rs41SoftDemod,
    decoder: softdec::SoftDecoder,
    channel_buf: Vec<Complex<f32>>,
    frame_buf: Vec<soft::SoftFrame>,
    others: OtherTypes,
    /// 1680 MHz channel: only the L-band types run.
    lband: Option<LBand>,
    session: Rs41Session,
    started: std::time::Instant,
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

/// One type's tone detector and symbol slicer.
struct Tones {
    det: narrow::ToneDetector,
    slicer: fsk::SymbolSlicer,
}

impl Tones {
    fn new(rate: f64, dev_hz: f64, baud: f64) -> Self {
        Self {
            det: narrow::ToneDetector::new(rate, dev_hz, baud),
            slicer: fsk::SymbolSlicer::new(rate, baud),
        }
    }

    /// As [`symbols`](Self::symbols), sampling the correlator at its peak.
    fn symbols_peak(&mut self, iq: &[Complex<f32>], scratch: &mut Vec<f32>, soft: &mut Vec<f32>) {
        scratch.clear();
        self.det.process(iq, scratch);
        soft.clear();
        self.slicer.process_peak(scratch, soft);
    }

    /// Filtered IQ in; soft symbols out (`scratch` is scratch).
    fn symbols(&mut self, iq: &[Complex<f32>], scratch: &mut Vec<f32>, soft: &mut Vec<f32>) {
        scratch.clear();
        self.det.process(iq, scratch);
        soft.clear();
        self.slicer.process(scratch, soft);
    }
}

/// The non-RS41 decoders. M10/M20 (9.6 kBd, wide deviation) use the shared
/// discriminator over the whole channel. Every other type gets a filter as
/// narrow as its signal around the tracked carrier and a detector matched
/// to its tones ([`narrow`]): the 4800 Bd types share one filter, the
/// slower ones have their own.
struct OtherTypes {
    /// Own channel filter when the capture is wide enough, else the RS41
    /// channel is reused.
    ddc: Option<Ddc>,
    iq: Vec<Complex<f32>>,
    disc: fsk::Discriminator,
    freq: Vec<f32>,
    soft: Vec<f32>,
    /// M10 (9615 bd) and M20 / newer M10 (9600 bd).
    m10_slicers: [fsk::SymbolSlicer; 2],
    m10: [m10::M10Decoder; 2],
    /// M10/M20 again from tone detectors on the carrier-tracked channel:
    /// non-coherent detection keeps working below the discriminator's FM
    /// threshold.
    m10_tones: [Tones; 2],
    m10t: [m10::M10Decoder; 2],
    /// Recent M10/M20 frames, so a frame both rates found is reported once.
    recent_m10: std::collections::VecDeque<Vec<u8>>,
    /// Seconds of channel processed, and when recent clean (unrepaired)
    /// M10/M20 frames ended.
    m10_clock: f64,
    /// Sample rate of the M10/M20 path.
    m10_rate: f64,
    m10_clean_at: std::collections::VecDeque<f64>,
    /// Repaired frames waiting to see whether a path decodes the same
    /// frame cleanly: (end time, bytes, bits flipped).
    m10_pending: Vec<(f64, Vec<u8>, u32)>,
    /// Last M10/M20 report sent, with the channel time it was sent at.
    m10_last: Option<(f64, SondeReport)>,
    tracker: narrow::CarrierTracker,
    mixer: narrow::Mixer,
    mixed: Vec<Complex<f32>>,
    /// Mixed channel at about 48 kS/s, and the narrow streams from it.
    pre: narrow::Fir,
    narrow: Vec<Complex<f32>>,
    band: Vec<Complex<f32>>,
    slow: Vec<Complex<f32>>,
    c4800: narrow::Fir,
    imet54_tones: Tones,
    imet54: imet54::Imet54Decoder,
    lms6_tones: Tones,
    lms6: lms6::Lms6Decoder,
    mrz_tones: Tones,
    mrz: mrz::MrzDecoder,
    /// Meisei at both models' deviations (the RS-11G's tones are
    /// narrower), and the recent reports so a frame both find is sent once.
    meisei_tones: [Tones; 2],
    meisei: [meisei::MeiseiDecoder; 2],
    recent_meisei: std::collections::VecDeque<(&'static str, u32)>,
    rs92_tones: Tones,
    rs92: rs92::Rs92Decoder,
    dfm_fir: narrow::Fir,
    dfm_tones: Tones,
    dfm: dfm::DfmDecoder,
    mts01_fir: narrow::Fir,
    mts01_tones: narrow::ToneDetector,
    mts01: mts01::Mts01Decoder,
    imet_fir: narrow::Fir,
    imet_fm: narrow::FmDemod,
    imet: imet::ImetDecoder,
    /// SRS-C50/C34 audio FSK, from the whole channel's discriminator
    /// (its 4.8 kHz tone plus the deviation does not fit the narrow
    /// streams).
    srs: srs::SrsDecoder,
    /// Weathex WxR-301D (4800 Bd) and its PN9 variant (5000 Bd): about
    /// 64 kHz wide, and mostly at the low tone (frames are mostly zero
    /// bytes), so the band scanner may center on that tone rather than the
    /// carrier. They get a channel of their own, wide enough for either
    /// (only when the capture is).
    wide: Option<Ddc>,
    wide_iq: Vec<Complex<f32>>,
    wide_disc: fsk::RawDiscriminator,
    wide_freq: Vec<f32>,
    wxr: [wxr::WxrDecoder; 2],
    /// CF-06 600 bit/s (tones about ±3.7 kHz, idling on the low one): its
    /// own filter around the channel center, not the tracked carrier.
    cf06_fir: narrow::Fir,
    cf06_iq: Vec<Complex<f32>>,
    cf06: cf06::Cf06Decoder,
    /// CF-06AH and HT03G (2400 bit/s), from the whole channel.
    cn2400: cf06::cn2400::Cn2400Decoder,
}

/// One-sided cutoff of the CF-06 600 bit/s pre-filter: the tones plus a
/// few kHz of frequency error (the decoder then centers the signal and
/// filters it narrower).
const CF06_CUTOFF_HZ: f64 = 9_000.0;

/// Sample rate and one-sided passband of the WxR-301D channel: room for
/// the scanner centering on either tone, else (96 kS/s captures) just the
/// signal.
const WXR_RATE: f64 = 192_000.0;
const WXR_PASSBAND_HZ: f64 = 80_000.0;
const WXR_NARROW_PASSBAND_HZ: f64 = 40_000.0;

/// Narrow filter cutoffs (one-sided, Hz): about the deviation plus half
/// the symbol rate (Carson), with room for the carrier estimate. iMet-4's
/// was tuned on its sample recording.
const PRE_CUTOFF_HZ: f64 = 8_000.0;
const C4800_CUTOFF_HZ: f64 = 5_200.0;
const DFM_CUTOFF_HZ: f64 = 4_000.0;
const MTS01_CUTOFF_HZ: f64 = 1_700.0;
const IMET4_CUTOFF_HZ: f64 = 4_200.0;
/// Tone offsets from the carrier (half the shift), measured on the
/// radiosonde_auto_rx sample recordings. DFM's tones peak at 2.85 kHz, but
/// its shaped transitions pull a symbol's mean frequency in: correlating at
/// 2.2 kHz decodes about 1 dB weaker signals.
const DFM_DEV_HZ: f64 = 2_200.0;
const IMET54_DEV_HZ: f64 = 2_350.0;
const LMS6_DEV_HZ: f64 = 2_500.0;
const MRZ_DEV_HZ: f64 = 2_000.0;
const MTS01_DEV_HZ: f64 = 550.0;
const MEISEI_DEV_HZ: [f64; 2] = [3_600.0, 2_400.0];
/// M10/M20: modulation index about 1 at 9.6 kBd.
const M10_DEV_HZ: f64 = 4_800.0;
/// Frames ending closer than this are the same frame (they come once a
/// second).
const M10_SAME_FRAME_S: f64 = 0.3;
/// How long a repaired M10/M20 frame waits for a clean copy.
const M10_HOLD_S: f64 = 0.5;

/// Whether a repaired M10/M20 report fits the last one sent: same serial,
/// a clock that moved on by about the time between them, and a position a
/// balloon could have reached. With no earlier report it is not trusted.
fn m10_plausible(last: Option<&(f64, SondeReport)>, now: f64, r: &SondeReport) -> bool {
    let Some((then, prev)) = last else {
        return false;
    };
    let dt = (now - then).max(0.0);
    if dt > 120.0 || prev.serial != r.serial || prev.kind != r.kind {
        return false;
    }
    if let (Some(a), Some(b)) = (prev.datetime, r.datetime) {
        let gap = (b - a).num_milliseconds() as f64 / 1000.0;
        if (gap - dt).abs() > 3.0 {
            return false;
        }
    }
    match (&prev.gps_pos, &r.gps_pos) {
        (Some(a), Some(b)) => {
            let k = 111_320.0;
            let dy = (b.lat - a.lat) * k;
            // Shorter way round across the antimeridian.
            let dlon = (b.lon - a.lon + 540.0).rem_euclid(360.0) - 180.0;
            let dx = dlon * k * a.lat.to_radians().cos();
            let reach = 150.0 * dt + 200.0;
            (dx * dx + dy * dy).sqrt() < reach && (b.alt_m - a.alt_m).abs() < 60.0 * dt + 100.0
        }
        (None, None) => true,
        _ => false,
    }
}
const RS92_DEV_HZ: f64 = 2_400.0;

impl OtherTypes {
    fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        let (ddc, rate) = if input_rate >= OTHER_RATE - 1e-6 {
            let ddc = Ddc::new(input_rate, OTHER_RATE, freq_offset_hz, OTHER_PASSBAND_HZ)?;
            (Some(ddc), OTHER_RATE)
        } else {
            (None, CHANNEL_RATE)
        };
        let dec = |from: f64, to: f64| ((from / to).round() as usize).max(1);
        let pre = narrow::Fir::new(rate, PRE_CUTOFF_HZ, dec(rate, 48_000.0));
        let r48 = pre.rate();
        let c4800 = narrow::Fir::new(r48, C4800_CUTOFF_HZ, 1);
        let dfm_fir = narrow::Fir::new(r48, DFM_CUTOFF_HZ, dec(r48, 24_000.0));
        let mts01_fir = narrow::Fir::new(
            dfm_fir.rate(),
            MTS01_CUTOFF_HZ,
            dec(dfm_fir.rate(), 12_000.0),
        );
        let imet_fir = narrow::Fir::new(r48, IMET4_CUTOFF_HZ, dec(r48, 24_000.0));
        let wide = if input_rate >= WXR_RATE - 1e-6 {
            Some((WXR_RATE, WXR_PASSBAND_HZ))
        } else if input_rate >= OTHER_RATE - 1e-6 {
            Some((OTHER_RATE, WXR_NARROW_PASSBAND_HZ))
        } else {
            None
        };
        let wide_rate = wide.map_or(OTHER_RATE, |(r, _)| r);
        let cf06_fir = narrow::Fir::new(rate, CF06_CUTOFF_HZ, dec(rate, 24_000.0));
        Ok(Self {
            ddc,
            iq: Vec::new(),
            disc: fsk::Discriminator::new(),
            freq: Vec::new(),
            soft: Vec::new(),
            m10_slicers: [
                fsk::SymbolSlicer::new(rate, m10::BAUD_M10),
                fsk::SymbolSlicer::new(rate, m10::BAUD_M20),
            ],
            m10: [m10::M10Decoder::new(), m10::M10Decoder::new()],
            m10_tones: [
                Tones::new(rate, M10_DEV_HZ, m10::BAUD_M10),
                Tones::new(rate, M10_DEV_HZ, m10::BAUD_M20),
            ],
            m10t: [m10::M10Decoder::new(), m10::M10Decoder::new()],
            recent_m10: Default::default(),
            m10_clock: 0.0,
            m10_rate: rate,
            m10_clean_at: Default::default(),
            m10_pending: Vec::new(),
            m10_last: None,
            tracker: narrow::CarrierTracker::new(rate),
            mixer: narrow::Mixer::new(rate),
            mixed: Vec::new(),
            pre,
            narrow: Vec::new(),
            band: Vec::new(),
            slow: Vec::new(),
            imet54_tones: Tones::new(r48, IMET54_DEV_HZ, imet54::BAUD),
            imet54: imet54::Imet54Decoder::new(),
            lms6_tones: Tones::new(r48, LMS6_DEV_HZ, lms6::BAUD),
            lms6: lms6::Lms6Decoder::new(),
            mrz_tones: Tones::new(r48, MRZ_DEV_HZ, mrz::BAUD),
            mrz: mrz::MrzDecoder::new(),
            meisei_tones: MEISEI_DEV_HZ.map(|dev| Tones::new(r48, dev, meisei::BAUD)),
            meisei: [meisei::MeiseiDecoder::new(), meisei::MeiseiDecoder::new()],
            recent_meisei: Default::default(),
            rs92_tones: Tones::new(r48, RS92_DEV_HZ, rs92::BAUD),
            rs92: rs92::Rs92Decoder::new(),
            c4800,
            dfm_tones: Tones::new(dfm_fir.rate(), DFM_DEV_HZ, dfm::BAUD),
            dfm_fir,
            dfm: dfm::DfmDecoder::new(),
            mts01_tones: narrow::ToneDetector::new(mts01_fir.rate(), MTS01_DEV_HZ, mts01::BAUD),
            mts01: mts01::Mts01Decoder::new(mts01_fir.rate()),
            mts01_fir,
            imet_fm: narrow::FmDemod::new(imet_fir.rate()),
            imet: imet::ImetDecoder::new(imet_fir.rate()),
            imet_fir,
            srs: srs::SrsDecoder::new(rate),
            // Optional (WxR only): a rate its filter can't serve leaves the
            // other types running.
            wide: wide.and_then(|(r, pb)| Ddc::new(input_rate, r, freq_offset_hz, pb).ok()),
            wide_iq: Vec::new(),
            wide_disc: fsk::RawDiscriminator::default(),
            wide_freq: Vec::new(),
            wxr: [
                wxr::WxrDecoder::new(wide_rate, wxr::Variant::Plain),
                wxr::WxrDecoder::new(wide_rate, wxr::Variant::Pn9),
            ],
            cf06: cf06::Cf06Decoder::new(cf06_fir.rate()),
            cn2400: cf06::cn2400::Cn2400Decoder::new(rate),
            cf06_fir,
            cf06_iq: Vec::new(),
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
        self.disc.process(iq, &mut self.freq);
        let mut m10_frames: Vec<(f64, m10::M10Frame)> = Vec::new();
        let bauds = [m10::BAUD_M10, m10::BAUD_M20];
        // Frame times on the sample clock: this call's start plus symbols
        // into it, so a slicer settling on the other rate cannot drift.
        let clock0 = self.m10_clock;
        for i in 0..2 {
            self.soft.clear();
            self.m10_slicers[i].process(&self.freq, &mut self.soft);
            let s0 = self.m10[i].symbols_seen();
            for f in self.m10[i].process_frames(&self.soft) {
                m10_frames.push((clock0 + (f.end_symbol - s0) as f64 / bauds[i], f));
            }
        }
        out.extend(
            self.srs
                .process(&self.freq)
                .into_iter()
                .map(SondeFrame::Report),
        );

        if let Some(wide) = &mut self.wide {
            self.wide_iq.clear();
            wide.process(input, &mut self.wide_iq);
            // Raw discriminator: the WxR slicer centers it itself.
            self.wide_disc.process(&self.wide_iq, &mut self.wide_freq);
            for d in &mut self.wxr {
                out.extend(
                    d.process(&self.wide_freq)
                        .into_iter()
                        .map(SondeFrame::Report),
                );
            }
        }

        self.cf06_iq.clear();
        self.cf06_fir.process(iq, &mut self.cf06_iq);
        out.extend(
            self.cf06
                .process(&self.cf06_iq)
                .into_iter()
                .map(SondeFrame::Report),
        );

        out.extend(self.cn2400.process(iq).into_iter().map(SondeFrame::Report));

        // Narrow paths: mix the tracked carrier to 0 Hz once for all
        // (the M10/M20 tone paths too).
        self.mixed.clear();
        self.mixed.reserve(iq.len());
        for &x in iq {
            // Follow each new estimate at once (a search every 100 ms), so
            // a burst sonde (MTS01) is mixed down right from its first frame.
            if self.tracker.push(x) {
                self.mixer.set(self.tracker.carrier_hz());
            }
            self.mixed.push(self.mixer.mix(x));
        }
        for i in 0..2 {
            self.m10_tones[i].symbols(&self.mixed, &mut self.freq, &mut self.soft);
            let s0 = self.m10t[i].symbols_seen();
            for f in self.m10t[i].process_frames(&self.soft) {
                m10_frames.push((clock0 + (f.end_symbol - s0) as f64 / bauds[i], f));
            }
        }
        self.m10_clock += self.mixed.len() as f64 / self.m10_rate;
        let mut emit = Vec::new();
        for (t, f) in m10_frames {
            if f.repaired {
                // Hold it: a path that decodes this frame cleanly wins, and
                // a frame repaired two ways is kept once.
                if !self
                    .m10_pending
                    .iter()
                    .any(|(p, _, _)| (p - t).abs() < M10_SAME_FRAME_S)
                {
                    self.m10_pending.push((t, f.bytes, f.flips));
                }
            } else {
                self.m10_clean_at.push_back(t);
                emit.push((t, f.bytes, 0));
            }
        }
        let clock = self.m10_clock;
        let clean_at = &self.m10_clean_at;
        let mut keep = Vec::new();
        let mut repaired = Vec::new();
        for (t, bytes, flips) in self.m10_pending.drain(..) {
            if clean_at.iter().any(|c| (c - t).abs() < M10_SAME_FRAME_S) {
                continue;
            }
            if t + M10_HOLD_S > clock {
                keep.push((t, bytes, flips));
            } else {
                repaired.push((t, bytes, flips));
            }
        }
        self.m10_pending = keep;
        // Pruned only now: every clean copy of this call has suppressed
        // its repaired twin.
        while self.m10_clean_at.len() > 16 {
            self.m10_clean_at.pop_front();
        }
        self.emit_m10(emit, repaired, out);

        self.narrow.clear();
        self.pre.process(&self.mixed, &mut self.narrow);
        let narrow = &self.narrow;
        let report = |r: Vec<SondeReport>, out: &mut Vec<SondeFrame>| {
            out.extend(r.into_iter().map(SondeFrame::Report))
        };

        // 4800 Bd: iMet-54, LMS6, MRZ and RS92 (Manchester chips).
        self.band.clear();
        self.c4800.process(narrow, &mut self.band);
        self.imet54_tones
            .symbols(&self.band, &mut self.freq, &mut self.soft);
        report(self.imet54.process(&self.soft), out);
        self.lms6_tones
            .symbols(&self.band, &mut self.freq, &mut self.soft);
        report(self.lms6.process(&self.soft), out);
        self.mrz_tones
            .symbols(&self.band, &mut self.freq, &mut self.soft);
        report(self.mrz.process(&self.soft), out);
        self.rs92_tones
            .symbols(&self.band, &mut self.freq, &mut self.soft);
        report(self.rs92.process(&self.soft), out);
        let mut found: Vec<SondeReport> = Vec::new();
        for i in 0..2 {
            // Sampled at the correlator peak: biphase-S puts a tone change
            // in most chips, and an average over the neighbours blurs them.
            self.meisei_tones[i].symbols_peak(&self.band, &mut self.freq, &mut self.soft);
            for r in self.meisei[i].process(&self.soft) {
                // Both paths found it: keep the copy that needed fewer
                // corrections.
                match found
                    .iter_mut()
                    .find(|f| (f.kind, f.frame_num) == (r.kind, r.frame_num))
                {
                    Some(f) if r.fec_corrected < f.fec_corrected => *f = r,
                    Some(_) => {}
                    None => found.push(r),
                }
            }
        }
        for r in found {
            let key = (r.kind, r.frame_num.unwrap_or(0));
            if self.recent_meisei.contains(&key) {
                continue;
            }
            if self.recent_meisei.len() == 16 {
                self.recent_meisei.pop_front();
            }
            self.recent_meisei.push_back(key);
            out.push(SondeFrame::Report(r));
        }

        self.band.clear();
        self.dfm_fir.process(narrow, &mut self.band);
        self.dfm_tones
            .symbols_peak(&self.band, &mut self.freq, &mut self.soft);
        report(self.dfm.process(&self.soft), out);

        // MTS01 (1200 Bd) from the DFM band.
        self.slow.clear();
        self.mts01_fir.process(&self.band, &mut self.slow);
        self.freq.clear();
        self.mts01_tones.process(&self.slow, &mut self.freq);
        report(self.mts01.process(&self.freq), out);

        self.band.clear();
        self.imet_fir.process(narrow, &mut self.band);
        self.freq.clear();
        self.imet_fm.process(&self.band, &mut self.freq);
        report(self.imet.process(&self.freq), out);
    }
}

impl OtherTypes {
    /// Report M10/M20 frames: `clean` ones as they are, `repaired` ones
    /// only when they agree with the report before them.
    fn emit_m10(
        &mut self,
        mut emit: Vec<(f64, Vec<u8>, u32)>,
        repaired: Vec<(f64, Vec<u8>, u32)>,
        out: &mut Vec<SondeFrame>,
    ) {
        let n_clean = emit.len();
        emit.extend(repaired);
        // In the order received, so each repaired report is checked against
        // the report before it at its own time.
        let mut order: Vec<usize> = (0..emit.len()).collect();
        order.sort_by(|&a, &b| emit[a].0.total_cmp(&emit[b].0));
        let mut emit: Vec<Option<(f64, Vec<u8>, u32)>> = emit.into_iter().map(Some).collect();
        for i in order {
            let Some((t, f, flips)) = emit[i].take() else {
                continue;
            };
            // Several paths can lock on one frame: report it once.
            if self.recent_m10.contains(&f) {
                continue;
            }
            if let Some(mut r) = m10::decode(&f) {
                r.fec_corrected = flips;
                // A repaired frame must agree with the last report: a
                // wrong flip pair can satisfy a 16-bit checksum.
                if i >= n_clean && !m10_plausible(self.m10_last.as_ref(), t, &r) {
                    continue;
                }
                self.m10_last = Some((t, r.clone()));
                out.push(SondeFrame::Report(r));
            }
            if self.recent_m10.len() == 16 {
                self.recent_m10.pop_front();
            }
            self.recent_m10.push_back(f);
        }
    }

    /// End of stream: report frames the decoders were still reading.
    fn finish(&mut self, out: &mut Vec<SondeFrame>) {
        out.extend(self.rs92.finish().into_iter().map(SondeFrame::Report));
        // Repaired M10/M20 frames still held: no clean copy can come now.
        let clean_at = &self.m10_clean_at;
        let mut pending = std::mem::take(&mut self.m10_pending);
        pending.retain(|(t, _, _)| !clean_at.iter().any(|c| (c - t).abs() < M10_SAME_FRAME_S));
        self.emit_m10(Vec::new(), pending, out);
    }
}

/// Sample rate of the 1680 MHz path: LMS6-1680 tones sit about ±50 kHz
/// from the carrier.
pub const LBAND_RATE: f64 = 192_000.0;
/// One-sided passband of the 1680 MHz channel (tones about ±50 kHz).
pub const LBAND_PASSBAND_HZ: f64 = 90_000.0;
/// Smoothing of the 1680 MHz channel power (per channel sample).
const LBAND_LEVEL_ALPHA: f32 = 1e-3;
/// RS92-NGP: how far from the channel center its carrier is looked for
/// (the 1680 MHz sondes drift), the closest its tones can be, and the
/// filter around it. Its deviation is wider than the 400 MHz RS92's
/// (about ±10 kHz), so a discriminator after the filter reads it
/// whatever the exact deviation.
const NGP_SEARCH_HZ: f64 = 60_000.0;
const NGP_MIN_SPLIT_HZ: f64 = 6_000.0;
const NGP_CUTOFF_HZ: f64 = 18_000.0;
/// LMS6-1680 tone path: carrier search either side of the channel center,
/// the closest its tones come (their peaks are about 97 kHz apart), and
/// the tone offsets correlated (each tone wanders between about 42 and
/// 63 kHz from the carrier).
const L1680_SEARCH_HZ: f64 = 75_000.0;
const L1680_MIN_SPLIT_HZ: f64 = 40_000.0;
const L1680_DEVS_HZ: [f64; 9] = [
    39_000.0, 42_000.0, 45_000.0, 48_000.0, 51_000.0, 54_000.0, 57_000.0, 60_000.0, 63_000.0,
];

/// The 1680 MHz types: LMS6-1680 (a wide channel, FM discriminator and
/// symbol slicer, and a tone bank on the tracked carrier) and RS92-NGP (the tracked carrier mixed to 0 Hz,
/// filtered to its signal, then a discriminator).
struct LBand {
    ddc: Ddc,
    disc: fsk::Discriminator,
    slicer: fsk::SymbolSlicer,
    lms1680: lms6::l1680::L1680Decoder,
    /// LMS6-1680 again from a tone bank on the carrier-tracked channel:
    /// with tones 97 kHz apart the discriminator sees noise from the whole
    /// 180 kHz channel, the bank only from one symbol's bandwidth around
    /// each tone (3 dB less signal needed on the bench).
    l_tracker: narrow::CarrierTracker,
    l_mixer: narrow::Mixer,
    l_tones: narrow::ToneBank,
    l_slicer: fsk::SymbolSlicer,
    lms1680t: lms6::l1680::L1680Decoder,
    /// Frame numbers reported lately, so a frame both paths read is
    /// reported once.
    l_recent: std::collections::VecDeque<Option<u32>>,
    ngp_tracker: narrow::CarrierTracker,
    ngp_mixer: narrow::Mixer,
    ngp_fir: narrow::Fir,
    ngp_disc: fsk::Discriminator,
    ngp_slicer: fsk::SymbolSlicer,
    ngp: rs92::Rs92Decoder,
    iq: Vec<Complex<f32>>,
    mixed: Vec<Complex<f32>>,
    narrow: Vec<Complex<f32>>,
    freq: Vec<f32>,
    soft: Vec<f32>,
    /// Smoothed channel power (linear), for the RSSI.
    level: f32,
}

impl LBand {
    fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        if input_rate < LBAND_RATE {
            return Err(format!(
                "1680 MHz sondes need a capture of at least {} kS/s",
                LBAND_RATE / 1000.0
            ));
        }
        let ngp_fir = narrow::Fir::new(LBAND_RATE, NGP_CUTOFF_HZ, 4);
        let ngp_rate = ngp_fir.rate();
        Ok(Self {
            ddc: Ddc::new(input_rate, LBAND_RATE, freq_offset_hz, LBAND_PASSBAND_HZ)?,
            disc: fsk::Discriminator::new(),
            slicer: fsk::SymbolSlicer::new(LBAND_RATE, lms6::l1680::BAUD),
            lms1680: lms6::l1680::L1680Decoder::new(),
            l_tracker: narrow::CarrierTracker::with_search(
                LBAND_RATE,
                L1680_SEARCH_HZ,
                L1680_MIN_SPLIT_HZ,
            ),
            l_mixer: narrow::Mixer::new(LBAND_RATE),
            l_tones: narrow::ToneBank::new(LBAND_RATE, &L1680_DEVS_HZ, lms6::l1680::BAUD),
            l_slicer: fsk::SymbolSlicer::new(LBAND_RATE, lms6::l1680::BAUD),
            lms1680t: lms6::l1680::L1680Decoder::new(),
            l_recent: std::collections::VecDeque::new(),
            ngp_tracker: narrow::CarrierTracker::with_search(
                LBAND_RATE,
                NGP_SEARCH_HZ,
                NGP_MIN_SPLIT_HZ,
            ),
            ngp_mixer: narrow::Mixer::new(LBAND_RATE),
            ngp_fir,
            ngp_disc: fsk::Discriminator::new(),
            ngp_slicer: fsk::SymbolSlicer::new(ngp_rate, rs92::BAUD),
            ngp: rs92::Rs92Decoder::new_ngp(),
            iq: Vec::new(),
            mixed: Vec::new(),
            narrow: Vec::new(),
            freq: Vec::new(),
            soft: Vec::new(),
            level: 0.0,
        })
    }

    fn process(&mut self, input: &[Complex<f32>]) -> Vec<SondeFrame> {
        self.iq.clear();
        self.ddc.process(input, &mut self.iq);
        for x in &self.iq {
            self.level += LBAND_LEVEL_ALPHA * (x.norm_sqr() - self.level);
        }
        self.disc.process(&self.iq, &mut self.freq);
        self.soft.clear();
        self.slicer.process(&self.freq, &mut self.soft);
        let mut reports = self.lms1680.process(&self.soft);

        self.mixed.clear();
        for &x in &self.iq {
            self.l_tracker.push(x);
            self.l_mixer.set(self.l_tracker.carrier_hz());
            self.mixed.push(self.l_mixer.mix(x));
        }
        self.freq.clear();
        self.l_tones.process(&self.mixed, &mut self.freq);
        self.soft.clear();
        self.l_slicer.process_peak(&self.freq, &mut self.soft);
        reports.extend(self.lms1680t.process(&self.soft));
        let mut out = Vec::new();
        for r in reports {
            if r.frame_num.is_some() && self.l_recent.contains(&r.frame_num) {
                continue;
            }
            if self.l_recent.len() == 16 {
                self.l_recent.pop_front();
            }
            self.l_recent.push_back(r.frame_num);
            out.push(SondeFrame::Report(r));
        }

        self.mixed.clear();
        // The estimate applies from the next sample on, whatever the
        // chunk size, so a long first chunk is not mixed blind.
        for &x in &self.iq {
            self.ngp_tracker.push(x);
            self.ngp_mixer.set(self.ngp_tracker.carrier_hz());
            self.mixed.push(self.ngp_mixer.mix(x));
        }
        self.narrow.clear();
        self.ngp_fir.process(&self.mixed, &mut self.narrow);
        self.ngp_disc.process(&self.narrow, &mut self.freq);
        self.soft.clear();
        self.ngp_slicer.process(&self.freq, &mut self.soft);
        out.extend(self.ngp.process(&self.soft).into_iter().map(SondeFrame::Report));
        out
    }

    /// End of stream: an RS92-NGP frame still being read.
    fn finish(&mut self, out: &mut Vec<SondeFrame>) {
        out.extend(self.ngp.finish().into_iter().map(SondeFrame::Report));
    }
}

impl SondeChannelDecoder {
    /// A channel in the 1680 MHz sonde band (LMS6-1680). The capture must
    /// be at least [`LBAND_RATE`] wide.
    pub fn new_l_band(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        let lband = LBand::new(input_rate, freq_offset_hz)?;
        let mut d = Self::new(input_rate, freq_offset_hz)?;
        d.lband = Some(lband);
        Ok(d)
    }

    /// `input_rate` is any capture rate ≥ [`CHANNEL_RATE`]; a non-integer
    /// multiple is resampled by the DDC. `freq_offset_hz` is the sonde channel
    /// center relative to the capture center (e.g. a 404.0 MHz sonde in a
    /// capture centered elsewhere in the ~400–406 MHz sonde band).
    pub fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        Self::with_options(
            input_rate,
            freq_offset_hz,
            softdec::DecodeOptions::default(),
        )
    }

    /// [`Self::new`] with a choice of soft-decision stages (benchmarks).
    pub fn with_options(
        input_rate: f64,
        freq_offset_hz: f64,
        options: softdec::DecodeOptions,
    ) -> Result<Self, String> {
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
            demod: soft::Rs41SoftDemod::new(),
            decoder: softdec::SoftDecoder::with_options(options),
            channel_buf: Vec::new(),
            frame_buf: Vec::new(),
            others: OtherTypes::new(input_rate, freq_offset_hz)?,
            lband: None,
            session: Rs41Session::new(),
            started: std::time::Instant::now(),
        })
    }

    /// Feed wideband IQ; returns every RS41 frame whose STATUS sub-block
    /// decodes (after soft-decision Reed-Solomon correction), with the
    /// calibrated and derived fields filled from this channel's
    /// [`Rs41Session`]. Encrypted (RS41-SGM) sondes are returned once a minute.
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
        if let Some(l) = &mut self.lband {
            return l.process(input);
        }
        let channel: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                self.channel_buf.clear();
                ddc.process(input, &mut self.channel_buf);
                &self.channel_buf
            }
            None => input,
        };

        self.frame_buf.clear();
        self.demod.process(channel, &mut self.frame_buf);
        let mut out = Vec::new();
        self.others.process(input, channel, &mut out);
        for sf in self.frame_buf.drain(..) {
            if let Some(mut d) = self.decoder.decode(&sf) {
                let now = self.started.elapsed().as_secs_f64();
                if self.session.enrich(&mut d.frame, now) {
                    out.push(SondeFrame::Rs41(d));
                }
            }
        }
        out
    }

    /// End of stream: frames still being read when the input ended
    /// (their missing part erased), from the types that can report a
    /// partial frame.
    pub fn finish(&mut self) -> Vec<SondeFrame> {
        let mut out = Vec::new();
        match &mut self.lband {
            Some(lband) => lband.finish(&mut out),
            None => self.others.finish(&mut out),
        }
        out
    }

    /// Per-sonde state of this channel (calibration tables, encrypted
    /// serials).
    pub fn session(&self) -> &Rs41Session {
        &self.session
    }

    /// True when a sonde heard on this channel sends encrypted frames
    /// (RS41-SGM), so a band scanner can move on.
    pub fn encrypted(&self) -> bool {
        self.session.encrypted_serials().next().is_some()
    }

    /// Smoothed channel power level in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        match &self.lband {
            Some(l) => 10.0 * l.level.max(1e-12).log10(),
            None => self.demod.level_dbfs(),
        }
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
