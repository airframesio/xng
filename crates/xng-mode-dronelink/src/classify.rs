//! Link classifier: groups bursts into emitters and names the link family.
//!
//! Every `interval_s` the bursts of the last `window_s` are split in two:
//!
//! * **Wide bursts** (at least 4 MHz, or filling the capture) are grouped by
//!   centre and width. A group whose bursts correlate at the 15 kHz OFDM
//!   symbol length inside a drone band is a DJI OcuSync-type link; 802.11
//!   symbol lengths are Wi-Fi and are counted, not reported.
//! * **Narrow bursts** are grouped by length and width. A group is a control
//!   link when its bursts keep a strict packet clock: the start times, folded
//!   by a known packet period (searched over ±100 ppm of clock error), land
//!   in one place. The period, airtime, width and band pick the family from
//!   [`RC_LINKS`]. Bluetooth keeps a clock too (625 µs slots) and is
//!   recognised by it and rejected.
//!
//! A link is reported once it has been seen in `confirm` evaluations in a
//! row, then on every evaluation while it lasts.

use crate::features::BurstFeatures;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};

/// Link family slugs (shared with the RF fingerprinting mode).
pub mod family {
    pub const DJI_OCUSYNC: &str = "dji-ocusync";
    pub const DJI_LIGHTBRIDGE: &str = "dji-lightbridge";
    /// A drone link built on Wi-Fi that ordinary Wi-Fi traffic cannot be
    /// mistaken for (5 MHz channels).
    pub const WIFI: &str = "wifi";
    /// Yuneec's hopping control link on IEEE 802.15.4 channels.
    pub const YUNEEC: &str = "yuneec";
    pub const ELRS: &str = "elrs";
    pub const CROSSFIRE: &str = "crossfire";
    pub const FRSKY: &str = "frsky";
    pub const FLYSKY: &str = "flysky";
    pub const SPEKTRUM: &str = "spektrum";
    pub const OFDM_VIDEO: &str = "ofdm-video";
    /// A hopping control link whose family is not known.
    pub const FHSS_CONTROL: &str = "fhss-control";
    /// A hopping LoRa-style (chirp) control link of unknown family.
    pub const LORA_CONTROL: &str = "lora-control";
}

/// Bands drone links use. `video` marks the bands with wideband video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Band {
    pub name: &'static str,
    pub lo_hz: u64,
    pub hi_hz: u64,
    pub sub_ghz: bool,
    pub video: bool,
}

pub const BANDS: [Band; 7] = [
    Band { name: "433", lo_hz: 430_000_000, hi_hz: 440_000_000, sub_ghz: true, video: false },
    Band { name: "868", lo_hz: 860_000_000, hi_hz: 870_000_000, sub_ghz: true, video: false },
    Band { name: "915", lo_hz: 902_000_000, hi_hz: 928_000_000, sub_ghz: true, video: false },
    Band { name: "1g2", lo_hz: 1_080_000_000, hi_hz: 1_360_000_000, sub_ghz: false, video: true },
    Band { name: "2g4", lo_hz: 2_400_000_000, hi_hz: 2_483_500_000, sub_ghz: false, video: true },
    Band { name: "5g2", lo_hz: 5_150_000_000, hi_hz: 5_350_000_000, sub_ghz: false, video: true },
    Band { name: "5g8", lo_hz: 5_645_000_000, hi_hz: 5_950_000_000, sub_ghz: false, video: true },
];

/// The drone band a frequency is in.
pub fn band_of(freq_hz: f64) -> Option<Band> {
    BANDS.iter().copied().find(|b| freq_hz >= b.lo_hz as f64 && freq_hz <= b.hi_hz as f64)
}

/// One row of the control-link table: what a family's packets look like on
/// air. Airtimes are ExpressLRS's published TX durations; rows without one
/// are matched on period, width and band alone and score lower.
#[derive(Debug, Clone, Copy)]
pub struct RcLink {
    pub family: &'static str,
    pub variant: &'static str,
    pub modulation: &'static str,
    pub sub_ghz: bool,
    pub period_s: f64,
    pub airtime_s: Option<f64>,
    pub bw_lo_hz: f64,
    pub bw_hi_hz: f64,
    /// Bursts per period (Spektrum sends each frame twice).
    pub per_period: u8,
}

const fn rc(
    family: &'static str,
    variant: &'static str,
    modulation: &'static str,
    sub_ghz: bool,
    period_us: f64,
    airtime_us: f64,
    bw_lo_hz: f64,
    bw_hi_hz: f64,
) -> RcLink {
    RcLink {
        family,
        variant,
        modulation,
        sub_ghz,
        period_s: period_us * 1e-6,
        airtime_s: if airtime_us > 0.0 { Some(airtime_us * 1e-6) } else { None },
        bw_lo_hz,
        bw_hi_hz,
        per_period: 1,
    }
}

/// Share of a link's packet slots that must hold a burst (ExpressLRS at its
/// densest telemetry ratio leaves every second slot to the receiver).
const MIN_SLOT_FILL: f64 = 0.4;

/// Known control links. See `docs/notes/DRONELINK.md` for the sources.
pub const RC_LINKS: [RcLink; 23] = [
    // ExpressLRS 2.4 GHz (SX128x; LoRa at 812.5 kHz, FLRC, FSK).
    rc(family::ELRS, "1000 Hz FLRC", "flrc", false, 1000.0, 388.8, 0.6e6, 2.4e6),
    rc(family::ELRS, "500 Hz FLRC", "flrc", false, 2000.0, 388.8, 0.6e6, 2.4e6),
    rc(family::ELRS, "1000 Hz FSK", "fsk", false, 1000.0, 658.0, 0.4e6, 2.6e6),
    rc(family::ELRS, "500 Hz LoRa", "lora", false, 2000.0, 1507.4, 0.45e6, 1.3e6),
    rc(family::ELRS, "333 Hz LoRa", "lora", false, 3003.0, 2374.4, 0.45e6, 1.3e6),
    rc(family::ELRS, "250 Hz LoRa", "lora", false, 4000.0, 3330.0, 0.45e6, 1.3e6),
    rc(family::ELRS, "150 Hz LoRa", "lora", false, 6666.0, 5891.9, 0.45e6, 1.3e6),
    rc(family::ELRS, "100 Hz LoRa", "lora", false, 10000.0, 7605.9, 0.45e6, 1.3e6),
    rc(family::ELRS, "50 Hz LoRa", "lora", false, 20000.0, 10798.0, 0.45e6, 1.3e6),
    // ExpressLRS 868/915 MHz (SX127x / LR1121; LoRa at 500 kHz).
    rc(family::ELRS, "200 Hz LoRa", "lora", true, 5000.0, 4640.0, 0.25e6, 0.8e6),
    rc(family::ELRS, "100 Hz LoRa full", "lora", true, 10000.0, 6690.0, 0.25e6, 0.8e6),
    rc(family::ELRS, "100 Hz LoRa", "lora", true, 10000.0, 9280.0, 0.25e6, 0.8e6),
    rc(family::ELRS, "50 Hz LoRa", "lora", true, 20000.0, 19580.0, 0.25e6, 0.8e6),
    rc(family::ELRS, "25 Hz LoRa", "lora", true, 40000.0, 30980.0, 0.25e6, 0.8e6),
    // TBS Crossfire 868/915 MHz: 150 Hz FSK and 50 Hz LoRa.
    rc(family::CROSSFIRE, "150 Hz FSK", "fsk", true, 6666.7, 0.0, 0.05e6, 0.8e6),
    rc(family::CROSSFIRE, "50 Hz LoRa", "lora", true, 20000.0, 0.0, 0.1e6, 0.8e6),
    // FrSky ACCST D8/D16 (CC2500 GFSK), 9 ms frames.
    rc(family::FRSKY, "ACCST 9 ms", "gfsk", false, 9000.0, 0.0, 0.12e6, 0.7e6),
    // FlySky AFHDS 2A (A7105 GFSK), 3.85 ms frames.
    rc(family::FLYSKY, "AFHDS 2A 3.85 ms", "gfsk", false, 3850.0, 0.0, 0.2e6, 1.1e6),
    // Spektrum DSMX (CYRF6936 DSSS): each frame sent twice, 11 or 22 ms.
    RcLink { per_period: 2, ..rc(family::SPEKTRUM, "DSMX 11 ms", "dsss", false, 11000.0, 0.0, 0.5e6, 2.2e6) },
    RcLink { per_period: 2, ..rc(family::SPEKTRUM, "DSMX 22 ms", "dsss", false, 22000.0, 0.0, 0.5e6, 2.2e6) },
    // DJI OcuSync control uplink as measured off air (Mavic Pro, Tampere
    // recordings): two 0.5 ms, 1.1 MHz bursts per 10 ms, 4 and 6 ms apart.
    RcLink { per_period: 2, ..rc(family::DJI_OCUSYNC, "control uplink", "fhss", false, 10000.0, 510.0, 0.9e6, 1.6e6) },
    // DJI Lightbridge 2 control uplink as measured off air (Inspire 2,
    // Matrice 100 and 210, Tampere recordings): one 1.2 MHz burst of about
    // 3 ms per 14 ms frame.
    rc(family::DJI_LIGHTBRIDGE, "control uplink", "fhss", false, 14000.0, 0.0, 0.9e6, 1.6e6),
    // FlySky AFHDS (first generation), 1.46 ms frames.
    rc(family::FLYSKY, "AFHDS 1.46 ms", "gfsk", false, 1460.0, 0.0, 0.2e6, 1.1e6),
];

/// A detected link.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LinkReport {
    /// Stable id of the emitter: `<band>:<variant>`.
    pub id: String,
    pub family: String,
    /// 0..1: how well the link fits the family.
    pub confidence: f64,
    pub band: String,
    /// Centre of the link (of the hop set for a hopper), Hz.
    pub center_hz: u64,
    pub bandwidth_hz: f64,
    /// Typical burst length, ms.
    pub burst_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub period_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packet_rate_hz: Option<f64>,
    /// Distinct channels seen (1 for a fixed-frequency link).
    pub hops: u32,
    /// Spread of the channels seen, Hz.
    pub hop_span_hz: f64,
    /// Share of the time the link was on air.
    pub duty: f64,
    pub modulation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// OFDM subcarrier spacing, Hz, where a cyclic prefix was found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subcarrier_spacing_hz: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cp_corr: Option<f64>,
    pub snr_db: f64,
    pub power_db: f64,
    /// Bursts behind this report.
    pub bursts: u32,
    /// Stream time the link was first / last seen, s.
    pub first_seen_s: f64,
    pub last_seen_s: f64,
    /// The link's real width may be larger than the capture shows.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wider_than_capture: bool,
    /// Why it was given this family, in words.
    pub reason: String,
}

/// Periodic summary of the capture.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatusReport {
    pub interval_s: f64,
    pub bursts: u64,
    pub bursts_per_s: f64,
    /// Links currently confirmed.
    pub links: u32,
    /// Groups recognised and left out since the last status.
    pub rejected_wifi: u32,
    pub rejected_bluetooth: u32,
    pub rejected_analog_video: u32,
    pub unclassified: u32,
    pub noise_floor_db: f64,
    pub level_dbfs: f64,
}

/// Classifier settings.
#[derive(Debug, Clone, Copy)]
pub struct TrackerConfig {
    /// Bursts of this many seconds are analysed together.
    pub window_s: f64,
    /// Time between evaluations, s.
    pub interval_s: f64,
    /// Evaluations in a row before a link is reported.
    pub confirm: u32,
    /// Links below this confidence are not reported.
    pub min_confidence: f64,
    /// Time between status reports, s.
    pub status_interval_s: f64,
}

impl Default for TrackerConfig {
    fn default() -> Self {
        Self { window_s: 3.0, interval_s: 1.0, confirm: 2, min_confidence: 0.4, status_interval_s: 10.0 }
    }
}

/// What a group of bursts turned out to be.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Link(Box<LinkReport>),
    Wifi,
    Bluetooth,
    AnalogVideo,
    Unknown,
}

struct LinkState {
    first_seen_s: f64,
    last_eval: u64,
    hits: u32,
    family: String,
    wide: bool,
    center_hz: f64,
    bandwidth_hz: f64,
}

/// Rolling classifier over the bursts of one capture.
pub struct LinkTracker {
    center_hz: f64,
    rate: f64,
    hop_s: f64,
    cfg: TrackerConfig,
    bursts: VecDeque<BurstFeatures>,
    next_eval_s: f64,
    evals: u64,
    links: HashMap<String, LinkState>,
    status_start_s: f64,
    status_bursts: u64,
    rejected: [u32; 4],
}

impl LinkTracker {
    /// `center_hz` = capture centre, `rate` = capture rate, `hop_s` = the
    /// extractor's time resolution.
    pub fn new(center_hz: u64, rate: f64, hop_s: f64, cfg: TrackerConfig) -> Self {
        Self {
            center_hz: center_hz as f64,
            rate,
            hop_s,
            cfg,
            bursts: VecDeque::new(),
            next_eval_s: cfg.interval_s,
            evals: 0,
            links: HashMap::new(),
            status_start_s: 0.0,
            status_bursts: 0,
            rejected: [0; 4],
        }
    }

    pub fn push(&mut self, b: BurstFeatures) {
        self.status_bursts += 1;
        self.bursts.push_back(b);
    }

    /// Links confirmed at the last evaluation.
    pub fn confirmed(&self) -> u32 {
        self.links
            .values()
            .filter(|l| l.hits >= self.cfg.confirm && l.last_eval + 1 >= self.evals)
            .count() as u32
    }

    /// Run the evaluations due up to stream time `now_s`.
    pub fn advance(&mut self, now_s: f64, noise_floor_db: f32, level_dbfs: f32) -> (Vec<LinkReport>, Option<StatusReport>) {
        let mut out = Vec::new();
        while now_s >= self.next_eval_s {
            let t = self.next_eval_s;
            self.next_eval_s += self.cfg.interval_s;
            out.extend(self.evaluate(t));
        }
        let mut status = None;
        if now_s - self.status_start_s >= self.cfg.status_interval_s {
            let dt = now_s - self.status_start_s;
            status = Some(StatusReport {
                interval_s: dt,
                bursts: self.status_bursts,
                bursts_per_s: self.status_bursts as f64 / dt,
                links: self.confirmed(),
                rejected_wifi: self.rejected[0],
                rejected_bluetooth: self.rejected[1],
                rejected_analog_video: self.rejected[2],
                unclassified: self.rejected[3],
                noise_floor_db: (noise_floor_db as f64 * 10.0).round() / 10.0,
                level_dbfs: (level_dbfs as f64 * 10.0).round() / 10.0,
            });
            self.status_start_s = now_s;
            self.status_bursts = 0;
            self.rejected = [0; 4];
        }
        (out, status)
    }

    /// Evaluate at end of stream, whatever the clock says.
    ///
    /// A stream that ended before a link could be seen `confirm` times in a
    /// row (a recording of a second or so) is looked at again in `confirm`
    /// equal parts, so a link that is there throughout is still confirmed
    /// and one that shows in a single part is still not.
    pub fn flush(&mut self, now_s: f64) -> Vec<LinkReport> {
        let parts = self.cfg.confirm.max(1);
        if self.evals >= parts as u64 || now_s < 0.1 * parts as f64 || now_s > self.cfg.window_s {
            return self.evaluate(now_s);
        }
        self.links.clear();
        self.evals = 0;
        let mut out = Vec::new();
        for k in 1..=parts {
            out = self.evaluate(now_s * k as f64 / parts as f64);
        }
        // The evaluations overlap (each sees everything up to its time),
        // so a link confirmed here was found in the first part by itself.
        // It must also still be on air in the last part.
        let last_part_s = now_s * (parts - 1) as f64 / parts as f64;
        out.retain(|r| parts == 1 || r.last_seen_s >= last_part_s);
        out
    }

    fn evaluate(&mut self, now_s: f64) -> Vec<LinkReport> {
        self.evals += 1;
        let from = now_s - self.cfg.window_s;
        while self.bursts.front().is_some_and(|b| b.t_start_s < from) {
            self.bursts.pop_front();
        }
        let window: Vec<&BurstFeatures> = self.bursts.iter().filter(|b| b.t_start_s <= now_s).collect();
        let span_s = (now_s - from.max(0.0)).max(1e-3);
        let mut verdicts = Vec::new();
        let (wide, narrow): (Vec<&BurstFeatures>, Vec<&BurstFeatures>) =
            window.into_iter().partition(|b| is_wide(b));
        for g in group(&wide, 0.3, 0.25, true) {
            verdicts.push(classify_wide(&g, self.center_hz, self.rate, span_s));
        }
        for g in group(&narrow, 0.45, 0.15, false) {
            verdicts.push(classify_narrow(&g, self.center_hz, self.rate, self.hop_s, span_s));
        }
        let mut out = Vec::new();
        // Ids that a group of this evaluation carries exactly: a drifting
        // neighbour must not take one of these over.
        let exact: Vec<String> = verdicts
            .iter()
            .filter_map(|v| match v {
                Verdict::Link(r) if self.links.contains_key(&r.id) => Some(r.id.clone()),
                _ => None,
            })
            .collect();
        for v in verdicts {
            match v {
                Verdict::Wifi => self.rejected[0] += 1,
                Verdict::Bluetooth => self.rejected[1] += 1,
                Verdict::AnalogVideo => self.rejected[2] += 1,
                Verdict::Unknown => self.rejected[3] += 1,
                Verdict::Link(mut r) => {
                    if r.confidence < self.cfg.min_confidence {
                        self.rejected[3] += 1;
                        continue;
                    }
                    let evals = self.evals;
                    // The id carries the measured width and centre. A
                    // carrier whose measured width moves by a megahertz
                    // between evaluations (seen off air on DJI video in
                    // flight) is still the same link: keep the id it had.
                    if is_wide_hz(r.bandwidth_hz) && !self.links.contains_key(&r.id) {
                        let (c, w) = (r.center_hz as f64, r.bandwidth_hz);
                        let same = self.links.iter().find(|(id, l)| {
                            l.last_eval != evals
                                && !exact.contains(id)
                                && l.last_eval + 2 >= evals
                                && l.family == r.family
                                && l.wide
                                && (l.center_hz - c).abs() < 0.25 * l.bandwidth_hz.max(w)
                                && (l.bandwidth_hz / w).ln().abs() < 0.3
                        });
                        if let Some((id, _)) = same {
                            r.id = id.clone();
                        }
                    }
                    let st = self.links.entry(r.id.clone()).or_insert(LinkState {
                        first_seen_s: r.first_seen_s,
                        last_eval: 0,
                        hits: 0,
                        family: r.family.clone(),
                        wide: is_wide_hz(r.bandwidth_hz),
                        center_hz: r.center_hz as f64,
                        bandwidth_hz: r.bandwidth_hz,
                    });
                    st.center_hz = r.center_hz as f64;
                    st.bandwidth_hz = r.bandwidth_hz;
                    if st.last_eval == evals {
                        continue; // two groups of one evaluation gave the same id
                    }
                    st.hits = if st.last_eval + 1 == evals { st.hits + 1 } else { 1 };
                    st.last_eval = evals;
                    if st.hits == 1 {
                        st.first_seen_s = r.first_seen_s;
                    }
                    r.first_seen_s = st.first_seen_s;
                    if st.hits >= self.cfg.confirm {
                        out.push(*r);
                    }
                }
            }
        }
        let evals = self.evals;
        self.links.retain(|_, l| l.last_eval + 30 >= evals);
        out
    }
}

fn is_wide_hz(bandwidth_hz: f64) -> bool {
    bandwidth_hz >= 4_000_000.0
}

fn is_wide(b: &BurstFeatures) -> bool {
    b.bandwidth_hz >= 4_000_000.0 || (b.clipped_low && b.clipped_high)
}

/// Greedy grouping by bandwidth and (narrow) length or (wide) centre.
fn group<'a>(bursts: &[&'a BurstFeatures], bw_tol: f64, key_tol: f64, by_center: bool) -> Vec<Vec<&'a BurstFeatures>> {
    struct G<'a> {
        bw: f64,
        key: f64,
        members: Vec<&'a BurstFeatures>,
    }
    let mut groups: Vec<G> = Vec::new();
    for b in bursts {
        let key = if by_center { b.center_offset_hz } else { b.duration_s };
        let found = groups.iter().position(|g| {
            let bw_ok = (b.bandwidth_hz / g.bw).ln().abs() < bw_tol;
            let key_ok = if by_center {
                (key - g.key).abs() < key_tol * g.bw.max(b.bandwidth_hz)
            } else {
                (key / g.key).ln().abs() < key_tol || (key - g.key).abs() < 100e-6
            };
            bw_ok && key_ok
        });
        match found {
            Some(i) => {
                let g = &mut groups[i];
                let n = g.members.len() as f64;
                g.bw = (g.bw.ln() * n + b.bandwidth_hz.ln()) / (n + 1.0);
                g.bw = g.bw.exp();
                g.key = (g.key * n + key) / (n + 1.0);
                g.members.push(b);
            }
            None if groups.len() < 256 => groups.push(G { bw: b.bandwidth_hz, key, members: vec![b] }),
            None => {}
        }
    }
    groups.into_iter().map(|g| g.members).collect()
}

fn median(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// Cyclic-prefix summary of a group: (symbol length, share of the tested
/// bursts that show it, their mean correlation).
fn cp_summary(g: &[&BurstFeatures]) -> Option<(f64, f32, f32)> {
    let tested: Vec<&&BurstFeatures> = g.iter().filter(|b| b.cp_lag_s > 0.0).collect();
    if tested.is_empty() {
        return None;
    }
    let mut by_lag: Vec<(f64, u32, f32)> = Vec::new();
    for b in &tested {
        if b.cp_corr - b.cp_ref > 0.012 && b.cp_corr > 2.5 * b.cp_ref {
            match by_lag.iter_mut().find(|e| (e.0 - b.cp_lag_s).abs() < 1e-9) {
                Some(e) => {
                    e.1 += 1;
                    e.2 += b.cp_corr;
                }
                None => by_lag.push((b.cp_lag_s, 1, b.cp_corr)),
            }
        }
    }
    let best = by_lag.into_iter().max_by_key(|e| e.1)?;
    Some((best.0, best.1 as f32 / tested.len() as f32, best.2 / best.1 as f32))
}

/// Common measurements of a group.
struct Stats {
    n: usize,
    bw: f64,
    dur: f64,
    center: f64,
    hops: u32,
    span: f64,
    duty: f32,
    snr: f32,
    power: f32,
    first: f64,
    last: f64,
    flatness: f32,
    sweep: f32,
    clipped: bool,
}

fn stats(g: &[&BurstFeatures], span_s: f64) -> Stats {
    let n = g.len();
    let mut bw: Vec<f64> = g.iter().map(|b| b.bandwidth_hz).collect();
    let mut dur: Vec<f64> = g.iter().map(|b| b.duration_s).collect();
    let mut snr: Vec<f64> = g.iter().map(|b| b.snr_db as f64).collect();
    let mut pw: Vec<f64> = g.iter().map(|b| b.power_db as f64).collect();
    let bw_m = median(&mut bw);
    let mut centers: Vec<f64> = g.iter().map(|b| b.center_offset_hz).collect();
    centers.sort_by(|a, b| a.total_cmp(b));
    let mut hops = 1u32;
    for w in centers.windows(2) {
        if w[1] - w[0] > bw_m / 3.0 {
            hops += 1;
        }
    }
    let on: f64 = g.iter().map(|b| b.duration_s).sum();
    let frames: f64 = g.iter().map(|b| b.duration_s).sum::<f64>().max(1e-9);
    let flat: f64 = g.iter().map(|b| b.flatness as f64 * b.duration_s).sum::<f64>() / frames;
    let sweep: f64 = g.iter().map(|b| b.sweep as f64).sum::<f64>() / n as f64;
    let first = g.iter().map(|b| b.t_start_s).fold(f64::INFINITY, f64::min);
    let last = g.iter().map(|b| b.t_start_s + b.duration_s).fold(0.0, f64::max);
    let lo = centers[0];
    let hi = centers[n - 1];
    Stats {
        n,
        bw: bw_m,
        dur: median(&mut dur),
        center: (lo + hi) / 2.0,
        hops,
        span: hi - lo,
        duty: (on / span_s).min(1.0) as f32,
        snr: median(&mut snr) as f32,
        power: median(&mut pw) as f32,
        first,
        last,
        flatness: flat as f32,
        sweep: sweep as f32,
        clipped: g.iter().filter(|b| b.clipped_low || b.clipped_high).count() * 2 > n,
    }
}

#[allow(clippy::too_many_arguments)]
fn report(
    s: &Stats,
    capture_hz: f64,
    band: Band,
    family: &str,
    confidence: f64,
    modulation: &str,
    variant: Option<String>,
    id_tail: String,
    reason: String,
) -> LinkReport {
    LinkReport {
        id: format!("{}:{}", band.name, id_tail),
        family: family.to_string(),
        confidence: (confidence.clamp(0.0, 0.95) * 100.0).round() / 100.0,
        band: band.name.to_string(),
        center_hz: (capture_hz + s.center).max(0.0).round() as u64,
        bandwidth_hz: (s.bw / 1000.0).round() * 1000.0,
        burst_ms: (s.dur * 1e6).round() / 1e3,
        period_ms: None,
        packet_rate_hz: None,
        hops: s.hops,
        hop_span_hz: (s.span / 1000.0).round() * 1000.0,
        duty: (s.duty as f64 * 1000.0).round() / 1000.0,
        modulation: modulation.to_string(),
        variant,
        subcarrier_spacing_hz: None,
        cp_corr: None,
        snr_db: (s.snr as f64 * 10.0).round() / 10.0,
        power_db: (s.power as f64 * 10.0).round() / 10.0,
        bursts: s.n as u32,
        first_seen_s: (s.first * 1e4).round() / 1e4,
        last_seen_s: (s.last * 1e4).round() / 1e4,
        wider_than_capture: s.clipped,
        reason,
    }
}

/// Classify a group of wide bursts sharing a centre and width.
pub fn classify_wide(g: &[&BurstFeatures], capture_hz: f64, rate: f64, span_s: f64) -> Verdict {
    let s = stats(g, span_s);
    let on_time: f64 = g.iter().map(|b| b.duration_s).sum();
    if s.n < 3 && on_time < 20e-3 {
        return Verdict::Unknown;
    }
    let Some(band) = band_of(capture_hz + s.center) else {
        return Verdict::Unknown;
    };
    let mhz = (s.bw / 1e6).round();
    // The id names the channel by the typical centre: one burst that ran
    // into a neighbour must not rename the link.
    let mut mids: Vec<f64> = g.iter().map(|b| b.center_offset_hz).collect();
    mids.sort_by(|a, b| a.total_cmp(b));
    let at = ((capture_hz + mids[mids.len() / 2]) / 1e6).round();
    let id_tail = if s.clipped { format!("wide@{at}") } else { format!("{mhz}mhz@{at}") };
    // DJI Lightbridge 2 video as measured off air: a 9.5 MHz burst of 10 ms
    // in every 14 ms frame.
    if !band.sub_ghz && (8.5e6..=10.5e6).contains(&s.bw) && (8.5e-3..=11.5e-3).contains(&s.dur) && s.n >= 6 {
        let mut starts: Vec<f64> = g.iter().map(|b| b.t_start_s).collect();
        starts.sort_by(|a, b| a.total_cmp(b));
        let (on_clock, _) = fold(&starts, 14e-3, 0.5e-3);
            if on_clock >= 0.8 {
            let mut r = report(
                &s,
                capture_hz,
                band,
                family::DJI_LIGHTBRIDGE,
                if s.n >= 20 { 0.8 } else { 0.7 },
                "ofdm",
                Some(format!("{mhz} MHz video")),
                id_tail,
                format!(
                    "{:.1} MHz bursts of {:.1} ms, {:.0}% of them on a 14 ms frame clock, in the {} band",
                    s.bw / 1e6,
                    s.dur * 1e3,
                    on_clock * 100.0,
                    band.name
                ),
            );
            r.period_ms = Some(14.0);
            return Verdict::Link(Box::new(r));
        }
    }
    if let Some((lag, share, corr)) = cp_summary(g) {
        if share >= 0.5 {
            let spacing = 1.0 / lag;
            // 802.11 in a 5 MHz channel (quarter rate: 78.125 kHz spacing in
            // about 4.1 MHz). Access points and phones do not use it at
            // 2.4 or 5 GHz; Wi-Fi based drone links do (seen off air on the
            // DJI Mavic Mini).
            if (spacing - 78_125.0).abs() < 100.0 && (3.6e6..=5.2e6).contains(&s.bw) && !s.clipped {
                let mut r = report(
                    &s,
                    capture_hz,
                    band,
                    family::WIFI,
                    if share >= 0.8 { 0.65 } else { 0.55 },
                    "ofdm",
                    Some("5 MHz channel".into()),
                    id_tail,
                    format!(
                        "Wi-Fi OFDM in a 5 MHz channel (78.125 kHz subcarrier spacing, cyclic prefix in {:.0}% of bursts), which ordinary Wi-Fi does not use in the {} band",
                        share * 100.0,
                        band.name
                    ),
                );
                r.subcarrier_spacing_hz = Some(78_125.0);
                r.cp_corr = Some((corr as f64 * 1000.0).round() / 1000.0);
                return Verdict::Link(Box::new(r));
            }
            if spacing > 70_000.0 {
                return Verdict::Wifi;
            }
            let mut r;
            if (spacing - 15_000.0).abs() < 1.0 {
                let standard = [10.0, 20.0, 40.0].iter().any(|w| (s.bw / 1e6 / w - 1.0).abs() < 0.15);
                let mut c = 0.6;
                if standard && !s.clipped {
                    c += 0.15;
                }
                if s.n >= 10 {
                    c += 0.1;
                }
                if share >= 0.8 {
                    c += 0.1;
                }
                r = report(
                    &s,
                    capture_hz,
                    band,
                    family::DJI_OCUSYNC,
                    c,
                    "ofdm",
                    Some(if s.clipped { "wider than the capture".into() } else { format!("{mhz} MHz") }),
                    id_tail,
                    format!(
                        "OFDM bursts with 15 kHz subcarrier spacing (cyclic prefix found in {:.0}% of bursts) in the {} band",
                        share * 100.0,
                        band.name
                    ),
                );
            } else if (spacing - 30_000.0).abs() < 1.0 && !band.sub_ghz {
                // Newer DJI aircraft (Mini 4 Pro, Mini 5 Pro, Mavic 3S in
                // the DRFF-R2 recordings) send their downlink with twice
                // the subcarrier spacing of the older OcuSync generations.
                // Written from those recordings, so the confidence stays
                // below the 15 kHz rule's.
                let mut c = 0.55;
                if s.n >= 10 {
                    c += 0.1;
                }
                if share >= 0.8 {
                    c += 0.1;
                }
                r = report(
                    &s,
                    capture_hz,
                    band,
                    family::DJI_OCUSYNC,
                    c,
                    "ofdm",
                    Some(if s.clipped { "30 kHz spacing, wider than the capture".into() } else { format!("{mhz} MHz, 30 kHz spacing") }),
                    id_tail,
                    format!(
                        "OFDM bursts with 30 kHz subcarrier spacing (cyclic prefix found in {:.0}% of bursts) in the {} band",
                        share * 100.0,
                        band.name
                    ),
                );
            } else {
                r = report(
                    &s,
                    capture_hz,
                    band,
                    family::OFDM_VIDEO,
                    0.5,
                    "ofdm",
                    None,
                    id_tail,
                    format!("OFDM bursts with {:.0} kHz subcarrier spacing in the {} band", spacing / 1e3, band.name),
                );
            }
            r.subcarrier_spacing_hz = Some(spacing.round());
            r.cp_corr = Some((corr as f64 * 1000.0).round() / 1000.0);
            return Verdict::Link(Box::new(r));
        }
    }
    let _ = rate;
    if s.duty >= 0.9 && s.flatness < 0.4 && s.bw < 25e6 {
        return Verdict::AnalogVideo;
    }
    if band.video && s.flatness >= 0.55 && s.duty >= 0.3 {
        let r = report(
            &s,
            capture_hz,
            band,
            family::OFDM_VIDEO,
            0.4,
            "wideband",
            None,
            id_tail,
            format!(
                "wide, noise-like signal on air {:.0}% of the time in the {} band, no known cyclic prefix",
                s.duty * 100.0,
                band.name
            ),
        );
        return Verdict::Link(Box::new(r));
    }
    Verdict::Unknown
}

/// Share of the start times that fall in the best (and second best) window
/// of ±`tol_s` when folded by `period_s`, searched over ±100 ppm.
pub fn fold(starts: &[f64], period_s: f64, tol_s: f64) -> (f32, f32) {
    let n = starts.len();
    if n < 2 {
        return (0.0, 0.0);
    }
    let t0 = starts[0];
    let mut best = (0usize, 0usize);
    let mut ph: Vec<f64> = Vec::with_capacity(2 * n);
    for step in -4i32..=4 {
        let p = period_s * (1.0 + step as f64 * 25e-6);
        ph.clear();
        ph.extend(starts.iter().map(|t| (t - t0).rem_euclid(p)));
        ph.sort_by(|a, b| a.total_cmp(b));
        for i in 0..n {
            let v = ph[i] + p;
            ph.push(v);
        }
        // Best window of width 2·tol, then the best that does not overlap it.
        let count = |skip: Option<(f64, f64)>| -> (usize, f64) {
            let mut top = (0usize, 0.0f64);
            let mut j = 0usize;
            for i in 0..n {
                if let Some((a, b)) = skip {
                    let x = ph[i];
                    let inside = |x: f64| (x >= a && x <= b) || (x + p >= a && x + p <= b) || (x - p >= a && x - p <= b);
                    if inside(x) {
                        continue;
                    }
                }
                if j < i {
                    j = i;
                }
                while j + 1 < 2 * n && j + 1 < i + n && ph[j + 1] - ph[i] <= 2.0 * tol_s {
                    j += 1;
                }
                let mut c = j - i + 1;
                if let Some((a, b)) = skip {
                    c = (i..=j)
                        .filter(|&k| {
                            let x = ph[k];
                            !((x >= a && x <= b) || (x - p >= a && x - p <= b))
                        })
                        .count();
                }
                if c > top.0 {
                    top = (c, ph[i]);
                }
            }
            top
        };
        let (c1, at) = count(None);
        let (c2, _) = count(Some((at, at + 2.0 * tol_s)));
        if c1 > best.0 || (c1 == best.0 && c2 > best.1) {
            best = (c1, c2);
        }
    }
    (best.0 as f32 / n as f32, best.1 as f32 / n as f32)
}

/// Classify a group of narrow bursts sharing a length and width.
pub fn classify_narrow(g: &[&BurstFeatures], capture_hz: f64, rate: f64, hop_s: f64, span_s: f64) -> Verdict {
    if g.len() < 8 {
        return Verdict::Unknown;
    }
    let s = stats(g, span_s);
    let Some(band) = band_of(capture_hz + s.center) else {
        return Verdict::Unknown;
    };
    let mut starts: Vec<f64> = g.iter().map(|b| b.t_start_s).collect();
    starts.sort_by(|a, b| a.total_cmp(b));
    let tol = (2.5 * hop_s).max(60e-6);

    // IEEE 802.15.4 bursts (2 MHz O-QPSK, about 2.5 MHz as seen here) that
    // move over the 5 MHz channel raster. A Zigbee or Thread network stays
    // on one channel; a link that hops over them is a control link, seen
    // off air on the Yuneec Typhoon H (Tampere recordings).
    if band.name == "2g4" && (1.8e6..=3.3e6).contains(&s.bw) && s.dur <= 3.0e-3 && g.len() >= 10 {
        let mut channels: Vec<i64> = Vec::new();
        let mut on_raster = 0usize;
        for b in g {
            let k = (capture_hz + b.center_offset_hz - 2_405e6) / 5e6;
            if (k - k.round()).abs() <= 0.1 && (0.0..=15.0).contains(&k.round()) {
                on_raster += 1;
                if !channels.contains(&(k.round() as i64)) {
                    channels.push(k.round() as i64);
                }
            }
        }
        let share = on_raster as f64 / g.len() as f64;
        if share >= 0.85 && channels.len() >= 4 {
            let r = report(
                &s,
                capture_hz,
                band,
                family::YUNEEC,
                if channels.len() >= 6 && s.n >= 20 { 0.65 } else { 0.55 },
                "oqpsk",
                Some("802.15.4 hopping control".into()),
                "yuneec:802154-hopping".into(),
                format!(
                    "{:.0}% of {} bursts ({:.1} MHz wide) on IEEE 802.15.4 channels, hopping over {} of them",
                    share * 100.0,
                    g.len(),
                    s.bw / 1e6,
                    channels.len()
                ),
            );
            return Verdict::Link(Box::new(r));
        }
    }

    // Bluetooth: 625 µs slots, bursts of at most five slots, 1 MHz wide.
    if !band.sub_ghz && s.dur <= 3.0e-3 && s.bw > 0.4e6 && s.bw < 2.6e6 {
        let (lattice, _) = fold(&starts, 625e-6, tol.min(80e-6));
        let on_rc_clock = RC_LINKS.iter().any(|l| {
            !l.sub_ghz && l.airtime_s.is_some_and(|a| airtime_fits(s.dur, a, hop_s)) && fold(&starts, l.period_s, tol.min(l.period_s / 6.0)).0 >= 0.8
        });
        if lattice >= 0.75 && !on_rc_clock {
            return Verdict::Bluetooth;
        }
    }

    // Known control links: band, width, airtime and packet clock.
    let mut best: Option<(f32, &RcLink, f32)> = None;
    for l in RC_LINKS.iter() {
        if l.sub_ghz != band.sub_ghz || s.bw < l.bw_lo_hz || s.bw > l.bw_hi_hz {
            continue;
        }
        if s.dur >= l.period_s {
            continue;
        }
        if let Some(a) = l.airtime_s {
            if !airtime_fits(s.dur, a, hop_s) {
                continue;
            }
        }
        let (f1, f2) = fold(&starts, l.period_s, tol.min(l.period_s / 6.0));
        let share = if l.per_period == 2 { if f2 >= 0.25 { f1 + f2 } else { 0.0 } } else { f1 };
        if share < 0.7 {
            continue;
        }
        // A control link sends in nearly every slot of its clock. A slower
        // hopper whose bursts happen to sit on a multiple of this clock
        // leaves most slots empty. Hops outside the capture are allowed for.
        let slots = (starts[starts.len() - 1] - starts[0]) / l.period_s * l.per_period as f64 + 1.0;
        let visible = (rate / (band.hi_hz - band.lo_hz) as f64).min(1.0);
        if (share as f64 * s.n as f64) < MIN_SLOT_FILL * visible * slots {
            continue;
        }
        // A link with period P also folds at P/2, P/3...: prefer the row
        // with a matching airtime, then the longest period.
        let score = share + if l.airtime_s.is_some() { 1.0 } else { 0.0 } + (l.period_s as f32) * 1e-3;
        if best.as_ref().is_none_or(|b| score > b.0) {
            best = Some((score, l, share));
        }
    }
    // The capture has to be wide enough to see hopping before its absence
    // counts against a link.
    let can_see_hops = rate >= 6.0 * s.bw.max(250_000.0);
    if let Some((_, l, share)) = best {
        let mut c: f64 = if l.airtime_s.is_some() { 0.6 } else { 0.45 };
        c += 0.2 * ((share as f64 - 0.7) / 0.3).clamp(0.0, 1.0);
        if s.hops >= 4 {
            c += 0.1;
        } else if can_see_hops && s.hops < 2 {
            c -= 0.2;
        }
        if s.n >= 30 {
            c += 0.05;
        }
        let rate_hz = 1.0 / l.period_s;
        let mut r = report(
            &s,
            capture_hz,
            band,
            l.family,
            c,
            l.modulation,
            Some(l.variant.to_string()),
            format!("{}:{}", l.family, l.variant.to_lowercase().replace(' ', "-")),
            match l.airtime_s {
                Some(a) => format!(
                    "{:.0}% of bursts on a {:.3} ms packet clock, {:.2} ms airtime (table {:.2} ms), {} channels seen",
                    share * 100.0,
                    l.period_s * 1e3,
                    s.dur * 1e3,
                    a * 1e3,
                    s.hops
                ),
                None => format!(
                    "{:.0}% of bursts on a {:.3} ms packet clock in the {} band, {} channels seen",
                    share * 100.0,
                    l.period_s * 1e3,
                    band.name,
                    s.hops
                ),
            },
        );
        r.period_ms = Some((l.period_s * 1e6).round() / 1e3);
        r.packet_rate_hz = Some((rate_hz * 10.0).round() / 10.0);
        return Verdict::Link(Box::new(r));
    }

    // OcuSync-type uplink: narrow hopping OFDM with 15 kHz spacing.
    if let Some((lag, share, corr)) = cp_summary(g) {
        if share >= 0.5 && (1.0 / lag - 15_000.0).abs() < 1.0 && !band.sub_ghz {
            let mut r = report(
                &s,
                capture_hz,
                band,
                family::DJI_OCUSYNC,
                if s.hops >= 3 { 0.6 } else { 0.5 },
                "ofdm",
                Some("narrow OFDM (control side)".into()),
                format!("{:.1}mhz-hopping", s.bw / 1e6),
                format!(
                    "narrow OFDM bursts with 15 kHz subcarrier spacing (cyclic prefix in {:.0}% of bursts), {} channels seen",
                    share * 100.0,
                    s.hops
                ),
            );
            r.subcarrier_spacing_hz = Some(15_000.0);
            r.cp_corr = Some((corr as f64 * 1000.0).round() / 1000.0);
            return Verdict::Link(Box::new(r));
        }
        if share >= 0.5 && 1.0 / lag > 70_000.0 {
            return Verdict::Wifi;
        }
    }

    // Unknown family: a hopper with constant bursts on some strict clock.
    if s.n >= 12 && s.hops >= 3 {
        let mut d: Vec<f64> = starts.windows(2).map(|w| w[1] - w[0]).filter(|d| *d > s.dur).collect();
        if d.len() >= 8 {
            d.sort_by(|a, b| a.total_cmp(b));
            let base = d[d.len() / 20];
            for m in 1..=4 {
                let p = refine_period(&starts, base / m as f64);
                if p <= s.dur || p < 0.5e-3 {
                    break;
                }
                let (f1, _) = fold(&starts, p, tol.min(p / 8.0));
                if f1 >= 0.8 {
                    let chirp = s.sweep >= 0.5;
                    let fam = if chirp { family::LORA_CONTROL } else { family::FHSS_CONTROL };
                    let mut r = report(
                        &s,
                        capture_hz,
                        band,
                        fam,
                        0.45 + if s.hops >= 6 { 0.1 } else { 0.0 },
                        if chirp { "lora" } else { "fhss" },
                        None,
                        format!("hopper:{:.0}hz", 1.0 / p),
                        format!(
                            "{} equal bursts hopping over {} channels on a {:.3} ms clock; no known family fits",
                            s.n,
                            s.hops,
                            p * 1e3
                        ),
                    );
                    r.period_ms = Some((p * 1e6).round() / 1e3);
                    r.packet_rate_hz = Some((10.0 / p).round() / 10.0);
                    return Verdict::Link(Box::new(r));
                }
            }
        }
    }
    Verdict::Unknown
}

/// Sharpen a rough packet period: the spacing of bursts further and
/// further apart, divided by the number of periods between them.
fn refine_period(starts: &[f64], rough_s: f64) -> f64 {
    let mut p = rough_s;
    let mut lag = 1usize;
    while lag < starts.len() {
        let mut est: Vec<f64> = starts
            .windows(lag + 1)
            .filter_map(|w| {
                let d = w[lag] - w[0];
                let k = (d / p).round();
                (k >= 1.0).then(|| d / k)
            })
            .collect();
        if est.is_empty() {
            break;
        }
        p = median(&mut est);
        lag *= 4;
    }
    p
}

/// A measured burst length fits a table airtime (10 %, or four hops).
fn airtime_fits(measured_s: f64, airtime_s: f64, hop_s: f64) -> bool {
    (measured_s - airtime_s).abs() <= (0.1 * airtime_s).max(4.0 * hop_s)
}

#[cfg(test)]
mod id_tests {
    use super::*;

    /// A carrier whose measured width creeps between evaluations keeps the
    /// id it was first given, and so is confirmed and stays one link.
    #[test]
    fn a_link_whose_measured_width_moves_keeps_its_id() {
        let mut t = LinkTracker::new(5_745_000_000, 100e6, 0.0, TrackerConfig::default());
        let mut ids = Vec::new();
        for k in 0..40u32 {
            let at = k as f64 * 0.1;
            let bw = 29.0e6 + 0.12e6 * k as f64;
            t.push(BurstFeatures {
                t_start_s: at,
                duration_s: 0.0999,
                center_offset_hz: 4.0e6 + 0.06e6 * k as f64,
                bandwidth_hz: bw,
                snr_db: 40.0,
                power_db: -20.0,
                flatness: 0.2,
                cp_lag_s: 1.0 / 30_000.0,
                cp_corr: 0.06,
                cp_ref: 0.02,
                ..Default::default()
            });
            if k % 10 == 9 {
                let (links, _) = t.advance(at + 0.1, -60.0, -20.0);
                ids.push(links.iter().map(|l| l.id.clone()).collect::<Vec<_>>());
            }
        }
        assert!(ids[0].is_empty(), "{ids:?}");
        assert_eq!(ids[1].len(), 1, "{ids:?}");
        assert_eq!(ids[1], ids[2], "{ids:?}");
        assert_eq!(ids[1], ids[3], "{ids:?}");
    }
}
