//! RF drone fingerprinting: who is transmitting, judged from the signal
//! alone.
//!
//! The decoder takes the whole capture (2.4 GHz, 5.8 GHz or a sub-GHz
//! control band), finds every burst, measures it, groups bursts into
//! emitters and compares each emitter with enrolled make/model profiles. It
//! reads no payload: encrypted links are fingerprinted like any other.
//!
//! * [`segment`]: short-time spectrum burst segmenter.
//! * [`features`]: per-burst modulation class, bandwidth, chirp rate, OFDM
//!   symbol time, symbol rate, turn-on time.
//! * [`track`]: emitters: frame period, hop set, carrier raster.
//! * [`profiles`]: profile database, similarity score, link-family rules.
//! * [`modulate`]: synthetic emitters for loopback tests.
//!
//! No code from other drone-detection projects (see PROVENANCE.md).

pub mod features;
pub mod modulate;
pub mod profiles;
pub mod segment;
pub mod track;

use features::BurstFeatures;
use num_complex::Complex;
use profiles::{Match, ProfileDb};
use segment::Segmenter;
use serde::Serialize;
use track::Emitter;
use xng_types::{DecodeQuality, Message, MessageBody, Mode, Provenance, SignalQuality};

/// `protocol` of the shared drone body for these detections.
pub const PROTOCOL: &str = "rf_fingerprint";

/// Length of one observation window, s: emitters are reported once per
/// window.
pub const WINDOW_S: f64 = 1.0;
/// A window shorter than this at end of stream is not reported.
const MIN_WINDOW_S: f64 = 0.1;
/// Weakest emitter reported, dB.
const MIN_SNR_DB: f64 = 5.0;
/// Lowest profile score that names a make and model.
pub const MATCH_SCORE: f64 = 0.5;
/// Lowest sample rate the decoder accepts, Hz.
pub const MIN_SAMPLE_RATE: f64 = 2_000_000.0;
/// Nominal channel rate for provenance (the decoder uses the capture rate).
pub const CHANNEL_RATE: f64 = 20_000_000.0;

/// One emitter seen during one window.
#[derive(Debug, Clone, Serialize)]
pub struct Detection {
    /// Stable for one kind of emitter on one band: hash of what it is,
    /// not when it was seen.
    pub id: String,
    pub link_family: String,
    /// Profiles that fit, best first (empty: no enrolled profile fits).
    pub candidates: Vec<Match>,
    /// RF centre of the emitter's span, Hz.
    pub center_hz: f64,
    pub emitter: Emitter,
    /// Windows this emitter has been reported in, this one included.
    pub sightings: u32,
    /// Stream time of the first sighting, s.
    pub first_seen_s: f64,
    /// Stream time at the end of this window, s.
    pub window_end_s: f64,
}

impl Detection {
    pub fn best(&self) -> Option<&Match> {
        self.candidates.first().filter(|m| m.score >= MATCH_SCORE)
    }

    /// Confidence that this is the named thing: the profile score, or a
    /// fixed 0.4 for a family known from protocol facts only.
    pub fn confidence(&self) -> f64 {
        match self.best() {
            Some(m) => m.score,
            None if !profiles::is_clutter(&self.link_family) => 0.4,
            None => 0.1,
        }
    }

    /// "FrSky X14 (frsky)" / "elrs link" / "unknown emitter".
    pub fn description(&self) -> String {
        match self.best() {
            Some(m) if !m.make.is_empty() => format!("{} {} ({})", m.make, m.model, self.link_family),
            Some(m) => format!("{} ({})", m.name, self.link_family),
            None if self.link_family == "unknown" => "unknown emitter".to_string(),
            None => format!("{} link", self.link_family),
        }
    }
}

struct Seen {
    id: String,
    sightings: u32,
    /// End of the window last counted: two emitters of one profile in a
    /// window are one sighting.
    counted_s: f64,
    first_seen_s: f64,
}

/// Fingerprints every emitter in a capture.
pub struct DroneRfDecoder {
    fs: f64,
    center_hz: u64,
    seg: Segmenter,
    iq: Vec<Complex<f32>>,
    /// Absolute index of `iq[0]`.
    iq_start: u64,
    total: u64,
    window: Vec<BurstFeatures>,
    window_start_s: f64,
    db: ProfileDb,
    report_clutter: bool,
    seen: Vec<Seen>,
    power_acc: f64,
    power_n: u64,
    level_dbfs: f32,
    bursts_total: u64,
}

impl DroneRfDecoder {
    pub fn new(sample_rate: f64) -> Result<Self, String> {
        if !sample_rate.is_finite() || sample_rate < MIN_SAMPLE_RATE {
            return Err(format!(
                "drone-rf needs at least {} MS/s (got {:.3})",
                MIN_SAMPLE_RATE / 1e6,
                sample_rate / 1e6
            ));
        }
        Ok(Self {
            fs: sample_rate,
            center_hz: 0,
            seg: Segmenter::new(sample_rate),
            iq: Vec::new(),
            iq_start: 0,
            total: 0,
            window: Vec::new(),
            window_start_s: 0.0,
            db: ProfileDb::builtin(),
            report_clutter: false,
            seen: Vec::new(),
            power_acc: 0.0,
            power_n: 0,
            level_dbfs: -120.0,
            bursts_total: 0,
        })
    }

    /// RF centre of the capture, Hz: picks the band rules and gives
    /// detections their RF frequency.
    pub fn with_center(mut self, center_hz: u64) -> Self {
        self.center_hz = center_hz;
        self
    }

    /// Replace the profile database.
    pub fn with_profiles(mut self, db: ProfileDb) -> Self {
        self.db = db;
        self
    }

    /// Also report Wi-Fi, Bluetooth and unidentified emitters.
    pub fn report_clutter(mut self, on: bool) -> Self {
        self.report_clutter = on;
        self
    }

    pub fn profiles_mut(&mut self) -> &mut ProfileDb {
        &mut self.db
    }

    /// The rate the decoder runs at: the capture's own (no channelizer).
    pub fn sample_rate(&self) -> f64 {
        self.fs
    }

    pub fn level_dbfs(&self) -> f32 {
        self.level_dbfs
    }

    /// Bursts measured since the start.
    pub fn bursts_total(&self) -> u64 {
        self.bursts_total
    }

    pub fn process(&mut self, iq: &[Complex<f32>]) -> Vec<Detection> {
        self.process_with_bursts(iq, None)
    }

    /// As [`Self::process`], also handing out every measured burst.
    pub fn process_with_bursts(
        &mut self,
        iq: &[Complex<f32>],
        mut bursts_out: Option<&mut Vec<BurstFeatures>>,
    ) -> Vec<Detection> {
        let mut out = Vec::new();
        // Level: every 16th sample is plenty.
        for s in iq.iter().step_by(16) {
            self.power_acc += s.norm_sqr() as f64;
        }
        self.power_n += (iq.len() as u64).div_ceil(16);
        if self.power_n > 0 {
            self.level_dbfs = (10.0 * (self.power_acc / self.power_n as f64).max(1e-12).log10()) as f32;
        }
        if self.power_n as f64 > self.fs / 16.0 {
            self.power_acc = 0.0;
            self.power_n = 0;
        }
        // In pieces of a quarter second, so a caller handing over a long
        // slice does not make the kept IQ grow by all of it before a trim.
        let piece = ((0.25 * self.fs) as usize).max(1);
        for part in iq.chunks(piece) {
            self.iq.extend_from_slice(part);
            self.total += part.len() as u64;
            let bursts = self.seg.process(part);
            self.measure(&bursts, &mut bursts_out);
            self.trim();
            // A window is closed only once no later burst can start in it:
            // a burst still open at the window end is measured after it,
            // and belongs to the window it started in.
            let settled = self.seg.earliest_needed_sample().min(self.total);
            self.close_settled(settled, &mut out);
        }
        out
    }

    /// End of stream: measure what is still open and report the last
    /// window.
    pub fn finish(&mut self) -> Vec<Detection> {
        self.finish_with_bursts(None)
    }

    pub fn finish_with_bursts(&mut self, mut bursts_out: Option<&mut Vec<BurstFeatures>>) -> Vec<Detection> {
        let bursts = self.seg.finish();
        self.measure(&bursts, &mut bursts_out);
        let mut out = Vec::new();
        // Full windows that were waiting on open bursts, then the tail.
        self.close_settled(self.total, &mut out);
        let t = self.total as f64 / self.fs;
        if t - self.window_start_s >= MIN_WINDOW_S {
            self.close_window(t, &mut out);
        } else {
            self.window.clear();
        }
        out
    }

    /// Close every full window that ends at or before sample `settled`.
    fn close_settled(&mut self, settled: u64, out: &mut Vec<Detection>) {
        loop {
            let end_s = self.window_start_s + WINDOW_S;
            // Rounded up: at a fractional rate the sample just under the
            // boundary still starts inside this window.
            if ((end_s * self.fs).ceil() as u64) > settled {
                break;
            }
            self.close_window(end_s, out);
        }
    }

    fn measure(&mut self, bursts: &[segment::Burst], bursts_out: &mut Option<&mut Vec<BurstFeatures>>) {
        for b in bursts {
            if let Some(f) = features::analyse(b, &self.iq, self.iq_start, self.fs) {
                self.bursts_total += 1;
                if let Some(o) = bursts_out.as_deref_mut() {
                    o.push(f.clone());
                }
                self.window.push(f);
            }
        }
    }

    fn trim(&mut self) {
        let pre = (features::PRE_ROLL_S * self.fs) as u64 + 1;
        let keep_from = self.seg.earliest_needed_sample().saturating_sub(pre);
        if keep_from > self.iq_start {
            let drop = ((keep_from - self.iq_start) as usize).min(self.iq.len());
            // Trim in large steps: draining on every call would copy the
            // buffer each time.
            if drop as f64 > 0.01 * self.fs {
                self.iq.drain(..drop);
                self.iq_start += drop as u64;
            }
        }
    }

    fn close_window(&mut self, now_s: f64, out: &mut Vec<Detection>) {
        let span = now_s - self.window_start_s;
        // Bursts are booked by start time; later ones wait for their window.
        let (bursts, later): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.window).into_iter().partition(|b| b.t_start_s < now_s);
        self.window = later;
        self.window_start_s = now_s;
        for e in track::emitters(&bursts, span) {
            if e.snr_db < MIN_SNR_DB {
                continue;
            }
            let center_hz = self.center_hz as f64 + (e.span_hz.0 + e.span_hz.1) / 2.0;
            let family = profiles::link_family(&e, center_hz);
            let candidates: Vec<Match> = self.db.candidates(&e, 0.2).into_iter().take(5).collect();
            let named = candidates.first().map_or(false, |m| m.score >= MATCH_SCORE);
            // Wi-Fi and Bluetooth stay out unless asked for, whatever a
            // profile says; an unknown emitter gets through on a profile
            // match (user enrolment).
            let known_clutter = family == "wifi" || family == "bluetooth";
            if profiles::is_clutter(family) && (known_clutter || !named) && !self.report_clutter {
                continue;
            }
            let id = emitter_id(&e, self.center_hz, candidates.first().filter(|_| named));
            let (sightings, first_seen_s) = match self.seen.iter_mut().find(|s| s.id == id) {
                Some(s) => {
                    if s.counted_s < now_s {
                        s.sightings += 1;
                        s.counted_s = now_s;
                    }
                    (s.sightings, s.first_seen_s)
                }
                None => {
                    self.seen.push(Seen { id: id.clone(), sightings: 1, counted_s: now_s, first_seen_s: e.first_s });
                    (1, e.first_s)
                }
            };
            out.push(Detection {
                id,
                link_family: family.to_string(),
                candidates,
                center_hz,
                emitter: e,
                sightings,
                first_seen_s,
                window_end_s: now_s,
            });
        }
    }
}

/// `rf-` plus 8 hex digits of an FNV-1a hash over what the emitter is: the
/// band, and the matched profile or (unmatched) its coarse shape.
fn emitter_id(e: &Emitter, center_hz: u64, named: Option<&Match>) -> String {
    let key = match named {
        Some(m) => format!("{}|{}", center_hz / 100_000_000, m.name),
        None => format!(
            "{}|{}|{:.0}|{:.0}|{:.1}",
            center_hz / 100_000_000,
            e.modulation.as_str(),
            (e.bandwidth_hz.max(1.0)).log2() * 2.0,
            e.baud.or(e.ofdm_symbol_us).unwrap_or(0.0).max(1.0).log2() * 8.0,
            e.period_ms.unwrap_or(0.0).max(0.01).log2() * 4.0,
        ),
    };
    let mut h: u32 = 0x811c9dc5;
    for b in key.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("rf-{h:08x}")
}

/// The JSON `details` of a detection, in the shared drone layout: `id`,
/// `description` and `link` at the top, scalars the panel lists, and the
/// full measurement under `rf`.
pub fn details(d: &Detection) -> serde_json::Value {
    let e = &d.emitter;
    let best = d.best();
    let round = |x: f64, p: f64| (x * p).round() / p;
    let mut v = serde_json::json!({
        "id": d.id,
        "description": d.description(),
        "transport": "rf_fingerprint",
        "link": { "family": d.link_family, "modulation": e.modulation.as_str() },
        "link_family": d.link_family,
        "confidence": round(d.confidence(), 100.0),
        "center_mhz": round(d.center_hz / 1e6, 1000.0),
        "bandwidth_khz": round(e.bandwidth_hz / 1e3, 10.0),
        "modulation": e.modulation.as_str(),
        "burst_ms": round(e.burst_ms, 1000.0),
        "hops": e.hops,
        "snr_db": round(e.snr_db, 10.0),
        "sightings": d.sightings,
        "rf": {
            "candidates": d.candidates,
            "emitter": e,
            "first_seen_s": round(d.first_seen_s, 1000.0),
            "window_end_s": round(d.window_end_s, 1000.0),
        },
    });
    let o = v.as_object_mut().expect("object");
    if let Some(m) = best {
        o.insert("make".into(), m.make.clone().into());
        o.insert("model".into(), m.model.clone().into());
        o.insert("profile".into(), m.name.clone().into());
        if let Some(p) = m.clock_ppm {
            o.insert("clock_ppm".into(), p.into());
        }
    }
    if let Some(p) = e.period_ms {
        o.insert("period_ms".into(), round(p, 10000.0).into());
    }
    if let Some(b) = e.baud {
        o.insert("baud".into(), round(b, 1.0).into());
    }
    if let Some(t) = e.ofdm_symbol_us {
        o.insert("ofdm_symbol_us".into(), round(t, 100.0).into());
    }
    if let Some(sf) = e.spreading_factor {
        o.insert("lora_sf".into(), round(sf, 10.0).into());
    }
    if let Some(off) = e.raster_offset_hz {
        o.insert("carrier_offset_khz".into(), round(off / 1e3, 100.0).into());
    }
    v
}

/// Everything in one capture taken as a single window: the emitters, best
/// first, and the bursts behind them. For enrolment and file analysis.
pub fn observe(iq: &[Complex<f32>], sample_rate: f64) -> (Vec<Emitter>, Vec<BurstFeatures>) {
    let mut seg = Segmenter::new(sample_rate);
    let mut bursts = Vec::new();
    // Feed in pieces so the working set stays small.
    let piece = (sample_rate * 0.02) as usize;
    let mut raw = Vec::new();
    for c in iq.chunks(piece.max(1)) {
        raw.extend(seg.process(c));
    }
    raw.extend(seg.finish());
    for b in &raw {
        if let Some(f) = features::analyse(b, iq, 0, sample_rate) {
            bursts.push(f);
        }
    }
    let span = iq.len() as f64 / sample_rate;
    let em: Vec<Emitter> = track::emitters(&bursts, span).into_iter().filter(|e| e.snr_db >= MIN_SNR_DB).collect();
    (em, bursts)
}

/// Build a profile from a capture of one known drone or controller: its
/// `max_emitters` most prominent emitters, Wi-Fi and Bluetooth left out.
#[allow(clippy::too_many_arguments)]
pub fn enroll(
    name: &str,
    variant: &str,
    make: &str,
    model: &str,
    source: &str,
    center_hz: u64,
    iq: &[Complex<f32>],
    sample_rate: f64,
    max_emitters: usize,
) -> profiles::Profile {
    let (mut em, _) = observe(iq, sample_rate);
    // Wi-Fi and Bluetooth near the device are not part of its fingerprint:
    // left in, any access point would count as evidence for it.
    em.retain(|e| {
        let rf = center_hz as f64 + (e.span_hz.0 + e.span_hz.1) / 2.0;
        !matches!(profiles::link_family(e, rf), "wifi" | "bluetooth")
    });
    // Keep what makes up a fair share of the capture's activity.
    let top = em.first().map_or(0.0, |e| e.bursts as f64 * e.snr_db);
    em.retain(|e| e.bursts as f64 * e.snr_db >= 0.15 * top);
    em.truncate(max_emitters);
    profiles::Profile {
        name: name.to_string(),
        variant: variant.to_string(),
        make: make.to_string(),
        model: model.to_string(),
        source: source.to_string(),
        center_hz,
        emitters: em,
    }
}

/// A detection as a normalized message: the shared drone body with
/// `protocol` = [`PROTOCOL`], `kind` = `emitter`. The message frequency is
/// the RF centre of the emitter's span.
pub fn to_message(d: &Detection, _level_dbfs: f32, source: Provenance) -> Message {
    Message {
        mode: Mode::DroneRf,
        timestamp: chrono::Utc::now(),
        frequency_hz: d.center_hz.max(0.0) as u64,
        signal: SignalQuality {
            rssi_db: Some(d.emitter.power_db as f32),
            snr_db: Some(d.emitter.snr_db as f32),
            // The capture level includes the signals; it is not a noise floor.
            noise_db: None,
            ..Default::default()
        },
        // The dashboard only takes messages marked good; a detection that
        // passed the emitter gates is one.
        decode: DecodeQuality { crc_ok: true, fec_corrected: None, errors: None },
        body: MessageBody::Drone { protocol: PROTOCOL.to_string(), kind: "emitter".to_string(), details: details(d) },
        raw: None,
        source,
    }
}
