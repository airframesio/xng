//! Native HFDL decode core (see PROVENANCE.md and docs/notes/HFDL.md).

pub mod ac_cache;
pub mod demod;
pub mod fec;
pub mod modulate;
pub mod options;
pub mod pdu;
pub mod stats;
pub mod systable;

use chrono::Utc;
use num_complex::Complex;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// Internal channel rate (≈6.67 samples/symbol at 1800 sym/s).
pub const CHANNEL_RATE: f64 = 12_000.0;
/// One-sided passband (2.8 kHz USB channel; signal ±~1.3 kHz around the
/// subcarrier after DDC).
pub const CHANNEL_PASSBAND_HZ: f64 = 1_500.0;
/// Channel-selectivity lowpass applied after the DDC (and on the direct
/// 12 kS/s path).
pub const SELECT_CUTOFF_HZ: f64 = 1_700.0;
pub const SELECT_TAPS: usize = 51;
/// Audio subcarrier offset from the SSB carrier (channel) frequency.
pub const SUBCARRIER_OFFSET_HZ: f64 = 1_440.0;

pub struct HfdlChannelDecoder {
    ddc: Option<Ddc>,
    /// Channel-selectivity lowpass (both paths). Without it a 12 kS/s
    /// input, direct or from the DDC (whose decimation filter only
    /// guards against aliasing), feeds the demod up to +-6 kHz of noise
    /// and neighbouring channels. The LMS equalizer downstream absorbs
    /// the filter's static in-band ISI.
    selectivity: Option<xng_dsp::Fir>,
    select_buf: Vec<Complex<f32>>,
    demod: demod::HfdlDemod,
    parser: pdu::PduParser,
    channel_buf: Vec<Complex<f32>>,
    /// The channel's frequency, to name its counters; 0 when not told.
    channel_hz: u32,
    /// Channel-rate samples since the noise floor was last reported.
    since_noise_report: u64,
}

/// How often the noise floor gauge is reported (dumphfdl's default).
const NOISE_REPORT_S: f64 = 30.0;

impl HfdlChannelDecoder {
    /// `freq_offset_hz` is the SSB carrier (channel) frequency relative
    /// to the capture center; the +1440 Hz subcarrier shift is applied
    /// here.
    pub fn new(input_rate: f64, freq_offset_hz: f64) -> Result<Self, String> {
        let sub = freq_offset_hz + SUBCARRIER_OFFSET_HZ;
        let ddc = if (input_rate - CHANNEL_RATE).abs() < 1e-6 && sub.abs() < 1e-6 {
            None
        } else {
            Some(Ddc::new(input_rate, CHANNEL_RATE, sub, CHANNEL_PASSBAND_HZ)?)
        };
        // Channel selectivity on both paths. The DDC's decimation filter
        // only guards against aliasing at 12 kS/s (stopband from ~10.5 kHz
        // at the input rate), so without this the demod sees noise and the
        // neighbouring HFDL channels out to +-6 kHz: on the 21931 kHz
        // capture that cost the preamble correlator half its peak and
        // lost an 11 dB logon request dumphfdl decodes.
        // 51 Blackman-Harris taps cut at 1.7 kHz: flat over the signal,
        // down well before the 21934 kHz neighbour (swept 31-101 taps,
        // 1.5-2.8 kHz on the off-air capture with added noise).
        let selectivity = Some(xng_dsp::Fir::new(xng_dsp::lowpass_taps(
            SELECT_CUTOFF_HZ / CHANNEL_RATE,
            SELECT_TAPS,
        )));
        Ok(Self {
            ddc,
            selectivity,
            select_buf: Vec::new(),
            demod: demod::HfdlDemod::new(CHANNEL_RATE),
            parser: pdu::PduParser::new(),
            channel_buf: Vec::new(),
            channel_hz: 0,
            since_noise_report: 0,
        })
    }

    /// Tell the decoder its channel frequency, so its link counters
    /// ([`stats`]) can be named for it.
    pub fn set_channel_hz(&mut self, hz: u64) {
        self.channel_hz = u32::try_from(hz).unwrap_or(0);
        self.parser.channel_hz = self.channel_hz;
    }

    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<pdu::HfdlEvent> {
        let channel: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                self.channel_buf.clear();
                ddc.process(input, &mut self.channel_buf);
                &self.channel_buf
            }
            None => input,
        };
        let channel: &[Complex<f32>] = match &mut self.selectivity {
            Some(fir) => {
                self.select_buf.clear();
                fir.process(channel, &mut self.select_buf);
                &self.select_buf
            }
            None => channel,
        };
        let mut out = Vec::new();
        let n_channel = channel.len() as u64;
        let bursts = self.demod.process(channel);
        if stats::enabled() && self.channel_hz != 0 {
            let d = std::mem::take(&mut self.demod.counts);
            for (n, name) in [
                (d.a2_found, "demod.preamble.A2_found"),
                (d.m1_found, "demod.preamble.M1_found"),
                (d.m1_not_found, "demod.preamble.errors.M1_not_found"),
            ] {
                for _ in 0..n {
                    stats::count(self.channel_hz, name);
                }
            }
            self.since_noise_report += n_channel;
            if self.since_noise_report as f64 >= NOISE_REPORT_S * CHANNEL_RATE {
                self.since_noise_report = 0;
                // In tenths of dB below full scale, positive: a StatsD gauge
                // takes whole numbers and reads a minus sign as "subtract".
                let nf = self.demod.level_dbfs();
                if nf <= 0.0 {
                    stats::gauge(self.channel_hz, "noise_floor", (nf * 10.0).round().abs() as u64);
                }
            }
        }
        for burst in bursts {
            for mut e in self.parser.parse(&burst.payload, burst.bps) {
                // Stamp every event from this burst with the demod-measured
                // quality figures (HFDL-5): Viterbi corrected-symbol count,
                // carrier frequency offset (Hz), and EVM-derived SNR (dB).
                e.fec_corrected = Some(burst.fec_corrected);
                e.freq_skew_hz = Some(burst.freq_skew_hz);
                e.snr_db = burst.snr_db;
                // Single or double slot, as dumphfdl's `slot` ("S"/"D").
                if let Some(d) = e.details.as_object_mut() {
                    let slot = if burst.double_slot { "D" } else { "S" };
                    d.insert("slot".into(), slot.into());
                }
                out.push(e);
            }
        }
        out
    }

    pub fn level_dbfs(&self) -> f32 {
        self.demod.level_dbfs()
    }
}

/// Record kinds that exist only when asked for (`options::ParseOptions`):
/// whole MPDUs and PDUs that failed their checks. They describe the link,
/// not a message, and are not for feeds that expect one record per message.
pub fn is_diagnostic_kind(kind: &str) -> bool {
    matches!(kind, "mpdu" | "pdu-error" | "lpdu-error")
}

/// Convert a decoded event into the normalized message model.
pub fn to_message(e: &pdu::HfdlEvent, frequency_hz: u64, level_dbfs: f32, source: Provenance) -> Message {
    let (body, crc_ok, errors) = match &e.acars {
        Some(b) => {
            // Keep the MPDU/LPDU addressing (`who`: direction, ground station,
            // aircraft id, cached ICAO) and the burst bit rate on the
            // transient link field: the ACARS core doesn't carry them, and the
            // dumphfdl `decoded:json` feed (outputs::dumphfdl_json) needs them.
            let mut core = b.core.clone();
            core.link = Some(e.details.clone());
            (MessageBody::Acars(core), b.crc_ok, Some(b.parity_errors))
        }
        None => (
            MessageBody::Hfdl { kind: e.kind.clone(), details: e.details.clone() },
            // A record for a PDU that failed its checks is not a verified frame.
            !matches!(e.kind.as_str(), "pdu-error" | "lpdu-error"),
            None,
        ),
    };
    Message {
        mode: Mode::Hfdl,
        timestamp: Utc::now(),
        frequency_hz,
        // HFDL-5: surface the demod-measured SNR and carrier frequency
        // offset (only set for burst-derived events; byte-built events
        // leave them None — never fabricated).
        signal: SignalQuality {
            rssi_db: Some(level_dbfs),
            snr_db: e.snr_db,
            freq_skew_hz: e.freq_skew_hz,
            ..Default::default()
        },
        decode: DecodeQuality { crc_ok, fec_corrected: e.fec_corrected, errors },
        body,
        raw: Some(e.raw.clone()),
        source,
    }
}
