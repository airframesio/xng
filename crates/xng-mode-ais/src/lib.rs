//! Native AIS (ITU-R M.1371) decode core.
//!
//! Pipeline per channel: wideband IQ → [`xng_dsp::Ddc`] → 48 kHz channel IQ
//! → three demods, deduplicated by content:
//! [`localphase::LocalPhaseDemod`] (the main path: local carrier phase per
//! bit, every timing phase × a carrier-offset grid),
//! [`demod::GmskDemod`] (frequency discriminator, for strong bursts beyond
//! the grid) and [`coherent::CoherentDemod`] (MLSE for the weakest bursts)
//! → [`frame::HdlcDeframer`] (flag hunt, destuffing, FCS) →
//! [`frame::AisFrame`] → NMEA AIVDM → [`xng_types::Message`].
//!
//! See PROVENANCE.md for the clean-room sourcing of every protocol fact.

pub mod coherent;
pub mod demod;
pub mod fields;
pub mod frame;
pub mod localphase;
pub mod modulate;
pub mod nmea;
pub mod reassembly;

use chrono::Utc;
use num_complex::Complex;
use xng_dsp::Ddc;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// Internal demod sample rate: 5 samples per bit at 9600 bd.
pub const CHANNEL_RATE: f64 = 48_000.0;
/// One-sided channel passband (GMSK BT=0.4 at 9600 bd in a 25 kHz channel).
pub const CHANNEL_PASSBAND_HZ: f64 = 8_000.0;

/// AIS channel designator by frequency. Channel A is 161.975 MHz (AIS 1,
/// marine ch 87B), channel B is 162.025 MHz (AIS 2, ch 88B). Channels C
/// (156.775 MHz, ch 75) and D (156.825 MHz, ch 76) are the long-range
/// channels that class A ships use for message 27 to satellites (ITU-R
/// M.1371 annex 4); they are labelled `'C'`/`'D'` the way AIS-catcher labels
/// them. A small ±12.5 kHz tolerance absorbs tuner rounding; anything else
/// returns `'?'`
/// rather than a silently wrong `'A'` (the AIVDM channel field stays a single
/// valid ASCII char, so `(channel,total,seq)` fragment keying is unaffected).
pub fn channel_letter(frequency_hz: u64) -> char {
    const TOL_HZ: i64 = 12_500;
    let near = |center: u64| (frequency_hz as i64 - center as i64).abs() <= TOL_HZ;
    if near(161_975_000) {
        'A'
    } else if near(162_025_000) {
        'B'
    } else if near(156_775_000) {
        'C'
    } else if near(156_825_000) {
        'D'
    } else {
        '?'
    }
}

/// Build an own-ship **AIVDO** Type 1 position sentence for the receiver's own
/// MMSI + location (AIS-5c) — lets a connected chart plotter show the station.
/// Round-trips through the field decoder (see tests).
pub fn own_ship_position(mmsi: u32, lat: f64, lon: f64) -> String {
    nmea::aivdo_sentence(&fields::encode_position_report(mmsi, lat, lon))
}

/// Decodes one AIS channel out of a wideband capture.
pub struct AisChannelDecoder {
    ddc: Option<Ddc>,
    coherent: coherent::CoherentDemod,
    /// Recently emitted frames (bits, channel-sample time) so the
    /// streaming and coherent paths don't double-report one burst —
    /// the coherent path buffers a whole burst and can emit a chunk
    /// or two later.
    recent: Vec<(Vec<u8>, u64)>,
    channel_samples: u64,
    demod: demod::GmskDemod,
    local: localphase::LocalPhaseDemod,
    found: Vec<(frame::AisFrame, u64, u64)>,
    deframer: frame::HdlcDeframer,
    nmea: nmea::SentenceBuilder,
    channel_buf: Vec<Complex<f32>>,
    bit_buf: Vec<u8>,
    channel: char,
}

impl AisChannelDecoder {
    /// `input_rate` is any capture rate ≥ the 48 kHz channel rate; a
    /// non-integer multiple (e.g. an Airspy's 2.5 MS/s) is resampled by the
    /// DDC (an integer multiple like 2.4 MS/s skips the resampler).
    /// `freq_offset_hz` is the channel center relative to the capture
    /// center; `frequency_hz` the absolute channel frequency (for the
    /// NMEA channel designator).
    pub fn new(input_rate: f64, freq_offset_hz: f64, frequency_hz: u64) -> Result<Self, String> {
        let ddc = if (input_rate - CHANNEL_RATE).abs() < 1e-6 && freq_offset_hz.abs() < 1e-6 {
            None
        } else {
            Some(Ddc::new(input_rate, CHANNEL_RATE, freq_offset_hz, CHANNEL_PASSBAND_HZ)?)
        };
        Ok(Self {
            ddc,
            coherent: coherent::CoherentDemod::new(CHANNEL_RATE),
            recent: Vec::new(),
            channel_samples: 0,
            demod: demod::GmskDemod::new(),
            local: localphase::LocalPhaseDemod::default(),
            found: Vec::new(),
            deframer: frame::HdlcDeframer::new(),
            nmea: nmea::SentenceBuilder::new(),
            channel_buf: Vec::new(),
            bit_buf: Vec::new(),
            channel: channel_letter(frequency_hz),
        })
    }

    /// Max effort: anchor down to the deep-weak detection floor
    /// (~3× hunt CPU; see coherent.rs).
    pub fn set_max_effort(&mut self, max: bool) {
        self.coherent.set_max_effort(max);
    }

    /// Feed wideband IQ; returns decoded frames with their NMEA sentences.
    pub fn process(&mut self, input: &[Complex<f32>]) -> Vec<(frame::AisFrame, Vec<String>)> {
        let channel: &[Complex<f32>] = match &mut self.ddc {
            Some(ddc) => {
                self.channel_buf.clear();
                ddc.process(input, &mut self.channel_buf);
                &self.channel_buf
            }
            None => input,
        };
        self.channel_samples += channel.len() as u64;
        let now = self.channel_samples;
        // One AIS slot is 256 bits ≈ 1280 channel samples; expire dedup
        // entries after a generous four slots.
        self.recent.retain(|(_, t)| now - t < 5_200);

        let mut out = Vec::new();
        // Main path: the local-phase demod (every timing phase × a short
        // carrier-offset grid). It also runs the channel squelch the
        // other two paths work behind. The discriminator path still
        // runs while the squelch is open: it is nearly free and its DC
        // tracker follows strong bursts with offsets beyond the grid (an
        // uncalibrated dongle).
        self.found.clear();
        self.local.process(channel, &mut self.found);
        self.bit_buf.clear();
        self.demod
            .process_gated(channel, self.local.open_runs(), &mut self.bit_buf);
        for &bit in &self.bit_buf {
            if let Some(f) = self.deframer.push_bit(bit) {
                self.found.push((f, now, now));
            }
        }
        for (f, start, end) in self.found.drain(..) {
            if !self.recent.iter().any(|(m, _)| *m == f.message_bits) {
                if start < end {
                    // The local demod counts samples from the same stream.
                    self.coherent
                        .mark_decoded(start, end, &f.wire_bytes, f.mmsi);
                }
                self.recent.push((f.message_bits.clone(), now));
                let sentences = self.nmea.encode(&f.message_bits, self.channel);
                out.push((f, sentences));
            }
        }
        // Coherent weak-signal path: independently hunted bursts run
        // through a fresh HDLC deframer (a synthetic opening flag re-arms
        // it, since the coherent decoder starts right after the flag).
        for bits in self.coherent.process(channel, self.local.activity()) {
            let mut df = frame::HdlcDeframer::new();
            for &b in &[0u8, 1, 1, 1, 1, 1, 1, 0] {
                df.push_bit(b);
            }
            for &b in &bits {
                if let Some(f) = df.push_bit(b) {
                    if !self.recent.iter().any(|(m, _)| *m == f.message_bits) {
                        self.recent.push((f.message_bits.clone(), now));
                        let sentences = self.nmea.encode(&f.message_bits, self.channel);
                        out.push((f, sentences));
                    }
                    break;
                }
            }
        }
        out
    }

    /// Smoothed channel power level in dBFS.
    pub fn level_dbfs(&self) -> f32 {
        self.demod.level_dbfs()
    }
}

/// Convert a decoded frame into the normalized message model.
pub fn to_message(
    f: &frame::AisFrame,
    nmea: Vec<String>,
    frequency_hz: u64,
    level_dbfs: f32,
    source: Provenance,
) -> Message {
    Message {
        mode: Mode::Ais,
        timestamp: Utc::now(),
        frequency_hz,
        signal: SignalQuality { rssi_db: Some(level_dbfs), ..Default::default() },
        decode: DecodeQuality { crc_ok: true, fec_corrected: None, errors: None },
        body: MessageBody::Ais {
            nmea,
            msg_type: Some(f.msg_type),
            mmsi: Some(f.mmsi),
            details: ais_details(f),
        },
        raw: Some(f.wire_bytes.clone()),
        source,
    }
}

/// Field decode plus a `distress` tag for SART/MOB/EPIRB-AIS devices
/// (classified by MMSI prefix — see [`fields::distress_class`]).
fn ais_details(f: &frame::AisFrame) -> Option<serde_json::Value> {
    let mut details = fields::decode(f.msg_type, &f.message_bits);
    if let Some(device) = fields::distress_class(f.mmsi) {
        let d = details.get_or_insert_with(|| serde_json::json!({}));
        if let Some(obj) = d.as_object_mut() {
            obj.insert("distress".into(), serde_json::json!(device));
        }
    }
    details
}

#[cfg(test)]
mod tests {
    use super::{channel_letter, fields, nmea, own_ship_position};

    // AIS-5c: an own-ship AIVDO sentence round-trips through the (pyais-
    // oracle-validated) field decoder back to the encoded MMSI + position,
    // with the not-available kinematic fields correctly omitted.
    #[test]
    fn own_ship_aivdo_round_trips() {
        let s = own_ship_position(366_123_456, 37.5, -122.3);
        assert!(s.starts_with("!AIVDO,1,1,,,"), "{s}");
        assert!(s.contains('*'), "checksum present: {s}");
        let payload = s.split(',').nth(5).unwrap();
        let bits = nmea::payload_to_bits(payload);
        assert_eq!((0..6).fold(0u8, |v, i| (v << 1) | bits[i]), 1, "type 1");
        assert_eq!((8..38).fold(0u32, |v, i| (v << 1) | bits[i] as u32), 366_123_456, "mmsi");
        let f = fields::decode(1, &bits).unwrap();
        assert!((f["lat"].as_f64().unwrap() - 37.5).abs() < 1e-3, "lat {}", f["lat"]);
        assert!((f["lon"].as_f64().unwrap() - (-122.3)).abs() < 1e-3, "lon {}", f["lon"]);
        // Kinematics a fixed station can't supply are "not available" → omitted.
        assert!(f.get("sog_kt").is_none() && f.get("cog_deg").is_none(), "{f:?}");
    }

    #[test]
    fn channel_letter_labels_a_to_d_and_marks_unknown() {
        // The two canonical AIS frequencies.
        assert_eq!(channel_letter(161_975_000), 'A');
        assert_eq!(channel_letter(162_025_000), 'B');
        // The long-range (message 27) channels 75 and 76.
        assert_eq!(channel_letter(156_775_000), 'C');
        assert_eq!(channel_letter(156_825_000), 'D');
        assert_eq!(channel_letter(156_780_000), 'C');
        assert_eq!(channel_letter(156_820_000), 'D');
        // Channel 16 (voice/DSC area) between them is not AIS.
        assert_eq!(channel_letter(156_800_000), '?');
        // Tuner rounding within ±12.5 kHz still resolves.
        assert_eq!(channel_letter(161_980_000), 'A');
        assert_eq!(channel_letter(162_020_000), 'B');
        // Non-AIS / out-of-band frequencies are NOT silently labelled 'A'.
        assert_ne!(channel_letter(161_950_000), 'A'); // VDES ASM 1
        assert_ne!(channel_letter(157_000_000), 'A');
        assert_eq!(channel_letter(157_000_000), '?');
    }
}
