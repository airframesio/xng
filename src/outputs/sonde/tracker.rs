//! Radiosonde flights heard by this station: the track of each flight, its
//! launch, burst and landing, landing predictions, and a history kept on
//! disk so flights survive restarts and can be looked at (and exported)
//! later.
//!
//! History layout: `<dir>/<YYYY-MM-DD>/<id>.json.gz` (the whole flight)
//! and `<id>.summary.json` next to it (what the flight list shows), where
//! the date is the day the flight was first heard (UTC) and `id` is
//! `<serial>-<YYYYMMDDHHMM>`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::frame::SondeFrame;
use super::predict::{self, Prediction, PredictInput};

/// A frame for a serial whose flight was last heard longer ago than this
/// starts a new flight (the same sonde relaunched, or a reused serial).
const NEW_FLIGHT_GAP_H: i64 = 6;
/// A flight is "active" (live on the dashboard) while heard this recently.
const ACTIVE_S: i64 = 120;
/// A descending sonde not heard for this long gets a `signal_lost` event.
const LOST_S: i64 = 600;
/// Flights stay in memory (with their whole track) this long after last heard.
const KEEP_IN_MEMORY_H: i64 = 6;
/// Most track points kept per flight (RS41 sends one a second; a flight is
/// two to three hours).
const MAX_POINTS: usize = 40_000;
/// The local prediction is recomputed at most this often per flight.
const PREDICT_EVERY_S: i64 = 15;
/// Climb rate (m/s, 20 s mean) that counts as climbing / falling.
const CLIMBING_MS: f64 = 1.0;
const FALLING_MS: f64 = -3.0;
/// A flight first heard below this altitude (above ground) had its launch heard.
const LAUNCH_HEARD_BELOW_M: f64 = 2_500.0;

/// One point of a flight's track.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TrackPoint {
    pub t: DateTime<Utc>,
    pub lat: f64,
    pub lon: f64,
    pub alt: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vel_v: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vel_h: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub humidity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dewpoint: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snr: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batt: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sats: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<u64>,
}

impl From<&SondeFrame> for TrackPoint {
    fn from(f: &SondeFrame) -> Self {
        Self {
            t: f.time,
            lat: f.lat,
            lon: f.lon,
            alt: f.alt,
            vel_v: f.vel_v,
            vel_h: f.vel_h,
            heading: f.heading,
            temp: f.temp,
            humidity: f.humidity,
            pressure: f.pressure,
            dewpoint: f.dewpoint,
            snr: f.snr,
            batt: f.batt,
            sats: f.sats,
            frame: f.frame,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// Not moving vertically yet (often on the launch pad).
    #[default]
    Waiting,
    Ascent,
    Descent,
    Landed,
}

/// Something that happened during a flight.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlightEvent {
    /// `first_heard`, `launch`, `burst`, `landing`, `signal_lost`.
    pub kind: String,
    pub t: DateTime<Utc>,
    pub lat: f64,
    pub lon: f64,
    pub alt: f64,
}

impl FlightEvent {
    fn at(kind: &str, p: &TrackPoint) -> Self {
        Self { kind: kind.into(), t: p.t, lat: p.lat, lon: p.lon, alt: p.alt }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Flight {
    pub id: String,
    pub serial: String,
    pub kind: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    pub freq_mhz: f64,
    pub first_heard: DateTime<Utc>,
    pub last_heard: DateTime<Utc>,
    pub frames: u64,
    pub phase: Phase,
    pub max_alt: f64,
    #[serde(default)]
    pub events: Vec<FlightEvent>,
    #[serde(default)]
    pub encrypted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prediction: Option<Prediction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sondehub_prediction: Option<Prediction>,
    #[serde(default)]
    pub points: Vec<TrackPoint>,
    #[serde(skip)]
    dirty: bool,
    #[serde(skip)]
    predicted_at: Option<DateTime<Utc>>,
}

impl Flight {
    fn new(f: &SondeFrame) -> Self {
        Self {
            id: format!("{}-{}", sanitize(&f.serial), f.received.format("%Y%m%d%H%M")),
            serial: f.serial.clone(),
            kind: f.kind.clone(),
            model: f.model(),
            subtype: f.subtype.clone(),
            freq_mhz: f.freq_mhz,
            first_heard: f.received,
            last_heard: f.received,
            frames: 0,
            phase: Phase::Waiting,
            max_alt: f.alt,
            events: Vec::new(),
            encrypted: f.encrypted,
            prediction: None,
            sondehub_prediction: None,
            points: Vec::new(),
            dirty: true,
            predicted_at: None,
        }
    }

    pub fn event(&self, kind: &str) -> Option<&FlightEvent> {
        self.events.iter().find(|e| e.kind == kind)
    }

    pub fn is_active(&self, now: DateTime<Utc>) -> bool {
        (now - self.last_heard).num_seconds() <= ACTIVE_S
    }

    /// Ground altitude for predictions: where it launched when that was
    /// heard, else the configured / station altitude.
    fn ground_alt(&self, fallback: f64) -> f64 {
        self.event("launch").map(|e| e.alt).unwrap_or(fallback)
    }

    /// Add a frame; returns the events it raised.
    fn push(&mut self, f: &SondeFrame, ground_alt: f64) -> Vec<FlightEvent> {
        let mut raised = Vec::new();
        self.frames += 1;
        self.last_heard = self.last_heard.max(f.received);
        self.dirty = true;
        if self.subtype.is_none() && f.subtype.is_some() {
            self.subtype = f.subtype.clone();
            self.model = f.model();
        }
        let p = TrackPoint::from(f);
        // Copies of a frame (another channel, a retry) and late frames add nothing.
        if let Some(last) = self.points.last() {
            if p.t <= last.t {
                return raised;
            }
        }
        if self.points.is_empty() {
            raised.push(FlightEvent::at("first_heard", &p));
        }
        if self.points.len() >= MAX_POINTS {
            // Keep every other point of the older half.
            let half = self.points.len() / 2;
            let mut k = 0;
            self.points.retain(|_| {
                k += 1;
                k > half || k % 2 == 0
            });
        }
        self.points.push(p.clone());
        if p.alt > self.max_alt {
            self.max_alt = p.alt;
        }
        let rate = predict::recent_rate(&self.points, 20).or(p.vel_v);
        match (self.phase, rate) {
            (Phase::Waiting, Some(r)) if r > CLIMBING_MS && self.points.len() >= 5 => {
                self.phase = Phase::Ascent;
                let first = &self.points[0];
                if first.alt - ground_alt < LAUNCH_HEARD_BELOW_M {
                    // The climb started at the last point that wasn't climbing.
                    let start = self
                        .points
                        .iter()
                        .rev()
                        .find(|q| q.alt <= first.alt + 30.0)
                        .unwrap_or(first);
                    raised.push(FlightEvent::at("launch", start));
                }
            }
            (Phase::Waiting, Some(r)) if r < FALLING_MS && self.points.len() >= 5 => {
                // Heard first on the way down: the burst was before our time.
                self.phase = Phase::Descent;
            }
            (Phase::Ascent, Some(r)) if r < FALLING_MS && p.alt < self.max_alt - 200.0 => {
                self.phase = Phase::Descent;
                if let Some(top) = self.points.iter().max_by(|a, b| a.alt.total_cmp(&b.alt)) {
                    raised.push(FlightEvent::at("burst", top));
                }
            }
            (Phase::Descent, Some(r)) if r.abs() < 0.7 && self.points.len() >= 30 => {
                // Still for 30 s: on the ground.
                let last_t = p.t;
                let window: Vec<_> = self.points.iter().rev().take_while(|q| (last_t - q.t).num_seconds() <= 30).collect();
                let spread = window.iter().map(|q| q.alt).fold(f64::NEG_INFINITY, f64::max)
                    - window.iter().map(|q| q.alt).fold(f64::INFINITY, f64::min);
                if window.len() >= 10 && spread < 25.0 && (last_t - window[window.len() - 1].t).num_seconds() >= 20 {
                    self.phase = Phase::Landed;
                    raised.push(FlightEvent::at("landing", &p));
                    self.prediction = None;
                }
            }
            _ => {}
        }
        // Prediction.
        if matches!(self.phase, Phase::Ascent | Phase::Descent)
            && self.predicted_at.is_none_or(|t| (f.received - t).num_seconds() >= PREDICT_EVERY_S)
        {
            self.predicted_at = Some(f.received);
            self.prediction = predict::predict(&PredictInput {
                points: &self.points,
                descending: self.phase == Phase::Descent,
                ground_alt: self.ground_alt(ground_alt),
                burst_alt: predict::DEFAULT_BURST_M.max(self.max_alt + 500.0),
            });
        }
        self.events.extend(raised.iter().cloned());
        raised
    }

    /// The flight list entry: everything but the track.
    pub fn summary(&self, now: DateTime<Utc>, station: Option<[f64; 3]>) -> Value {
        let mut v = json!({
            "id": self.id,
            "serial": self.serial,
            "kind": self.kind,
            "model": self.model,
            "subtype": self.subtype,
            "freq_mhz": self.freq_mhz,
            "first_heard": self.first_heard,
            "last_heard": self.last_heard,
            "frames": self.frames,
            "phase": self.phase,
            "active": self.is_active(now),
            "max_alt": self.max_alt.round(),
            "encrypted": self.encrypted,
            "events": self.events,
            "prediction": self.prediction,
            "sondehub_prediction": self.sondehub_prediction,
            "last": self.points.last(),
            "points": self.points.len(),
        });
        if let (Some(s), Some(p)) = (station, self.points.last()) {
            v["look"] = look_angles(s, p);
        }
        if let Some(r) = predict::recent_rate(&self.points, 20) {
            v["climb_rate"] = json!((r * 10.0).round() / 10.0);
        }
        v
    }

    /// The flight with its track thinned to at most `max_points` points.
    pub fn detail(&self, now: DateTime<Utc>, station: Option<[f64; 3]>, max_points: usize) -> Value {
        let mut v = self.summary(now, station);
        v["points"] = json!(thin(&self.points, max_points));
        v
    }
}

/// Ground distance (m), bearing and elevation (degrees) from the station to
/// a point.
pub fn look(station: [f64; 3], lat: f64, lon: f64, alt: f64) -> (f64, f64, f64) {
    let [slat, slon, salt] = station;
    let ground = predict::distance_m(slat, slon, lat, lon);
    let (e, n) = predict::offset_m(slat, slon, lat, lon);
    let bearing = (e.atan2(n).to_degrees() + 360.0) % 360.0;
    // Earth curvature drops the far end by d^2 / 2R.
    let drop = ground * ground / (2.0 * 6_371_000.0);
    let elevation = ((alt - salt - drop) / ground.max(1.0)).atan().to_degrees();
    (ground, bearing, elevation)
}

/// Distance, bearing and elevation from the station to a point.
fn look_angles(station: [f64; 3], p: &TrackPoint) -> Value {
    let (ground, bearing, elevation) = look(station, p.lat, p.lon, p.alt);
    json!({
        "distance_km": (ground / 100.0).round() / 10.0,
        "bearing": bearing.round(),
        "elevation": (elevation * 10.0).round() / 10.0,
    })
}

/// Every n-th point so at most `max` remain, always keeping the last one
/// and the highest one (the burst).
pub fn thin(points: &[TrackPoint], max: usize) -> Vec<TrackPoint> {
    if max == 0 || points.len() <= max {
        return points.to_vec();
    }
    let step = points.len().div_ceil(max);
    let top = points.iter().enumerate().max_by(|a, b| a.1.alt.total_cmp(&b.1.alt)).map(|(i, _)| i);
    points
        .iter()
        .enumerate()
        .filter(|(i, _)| i % step == 0 || *i == points.len() - 1 || Some(*i) == top)
        .map(|(_, p)| p.clone())
        .collect()
}

fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

/// Tracker settings.
#[derive(Debug, Clone, Default)]
pub struct TrackerConfig {
    /// History directory; `None` keeps flights in memory only.
    pub history_dir: Option<PathBuf>,
    /// Days of history to keep on disk (0 = forever).
    pub history_days: u32,
    /// Station position `[lat, lon, alt]`.
    pub station: Option<[f64; 3]>,
    /// Ground altitude for predictions, else the station's.
    pub ground_alt: Option<f64>,
}

/// All flights: the recent ones in memory, older ones as summaries (their
/// tracks are read from disk on request).
#[derive(Default)]
pub struct Tracker {
    cfg: TrackerConfig,
    flights: HashMap<String, Flight>,
    /// Serial to the id of its current flight.
    current: HashMap<String, String>,
    /// Summaries of flights no longer in memory, newest first.
    history: Vec<Value>,
}

impl Tracker {
    pub fn new(cfg: TrackerConfig) -> Self {
        let mut t = Self { cfg, ..Default::default() };
        t.load_history();
        t
    }

    pub fn station(&self) -> Option<[f64; 3]> {
        self.cfg.station
    }

    fn ground_alt(&self) -> f64 {
        self.cfg.ground_alt.or(self.cfg.station.map(|s| s[2])).unwrap_or(0.0)
    }

    /// Add a frame; returns the flight id and the events it raised.
    pub fn push(&mut self, f: &SondeFrame) -> (String, Vec<FlightEvent>) {
        let ground = self.ground_alt();
        let id = match self.current.get(&f.serial).and_then(|id| self.flights.get(id)) {
            Some(fl) if (f.received - fl.last_heard).num_hours() < NEW_FLIGHT_GAP_H => fl.id.clone(),
            _ => {
                let fl = Flight::new(f);
                let id = fl.id.clone();
                self.current.insert(f.serial.clone(), id.clone());
                self.flights.insert(id.clone(), fl);
                id
            }
        };
        let fl = self.flights.get_mut(&id).expect("flight just looked up");
        let ev = fl.push(f, ground);
        for e in &ev {
            tracing::info!("sonde {}: {} at {:.0} m ({:.5}, {:.5})", fl.serial, e.kind, e.alt, e.lat, e.lon);
        }
        (id, ev)
    }

    /// The flight a serial is on now.
    pub fn current_flight(&self, serial: &str) -> Option<&Flight> {
        self.current.get(serial).and_then(|id| self.flights.get(id))
    }

    /// Flights in memory.
    pub fn flights(&self) -> impl Iterator<Item = &Flight> {
        self.flights.values()
    }

    /// Periodic housekeeping: `signal_lost` events, and flights quiet for
    /// hours leave memory (after being saved).
    pub fn tick(&mut self, now: DateTime<Utc>) -> Vec<(String, FlightEvent)> {
        let mut raised = Vec::new();
        for fl in self.flights.values_mut() {
            if fl.phase == Phase::Descent && (now - fl.last_heard).num_seconds() >= LOST_S && fl.event("signal_lost").is_none() {
                if let Some(p) = fl.points.last() {
                    let e = FlightEvent::at("signal_lost", p);
                    fl.events.push(e.clone());
                    fl.dirty = true;
                    raised.push((fl.serial.clone(), e));
                }
            }
        }
        raised
    }

    /// Flights with changes not yet written, cloned for writing outside the lock.
    pub fn take_dirty(&mut self) -> Vec<Flight> {
        if self.cfg.history_dir.is_none() {
            for fl in self.flights.values_mut() {
                fl.dirty = false;
            }
            return Vec::new();
        }
        self.flights
            .values_mut()
            .filter(|f| f.dirty)
            .map(|f| {
                f.dirty = false;
                f.clone()
            })
            .collect()
    }

    /// Move flights quiet for hours out of memory (call after saving).
    pub fn evict(&mut self, now: DateTime<Utc>) {
        let old: Vec<String> = self
            .flights
            .values()
            .filter(|f| !f.dirty && (now - f.last_heard).num_hours() >= KEEP_IN_MEMORY_H)
            .map(|f| f.id.clone())
            .collect();
        for id in old {
            if let Some(f) = self.flights.remove(&id) {
                if self.current.get(&f.serial) == Some(&id) {
                    self.current.remove(&f.serial);
                }
                self.history.retain(|h| h["id"] != id.as_str());
                self.history.insert(0, f.summary(now, self.cfg.station));
            }
        }
    }

    pub fn set_sondehub_prediction(&mut self, serial: &str, p: Option<Prediction>) {
        if let Some(fl) = self.current.get(serial).and_then(|id| self.flights.get_mut(id)) {
            if fl.phase != Phase::Landed && fl.sondehub_prediction != p {
                fl.sondehub_prediction = p;
                fl.dirty = true;
            }
        }
    }

    /// Serials heard in the last `secs` seconds that are still in the air.
    pub fn airborne_serials(&self, now: DateTime<Utc>, secs: i64) -> Vec<String> {
        self.flights
            .values()
            .filter(|f| f.phase != Phase::Landed && (now - f.last_heard).num_seconds() <= secs)
            .map(|f| f.serial.clone())
            .collect()
    }

    /// The flight list: in-memory flights then history, newest first,
    /// limited to the last `days` days (0 = all).
    pub fn list(&self, now: DateTime<Utc>, days: u32) -> Value {
        let cutoff = (days > 0).then(|| now - Duration::days(days as i64));
        let mut mem: Vec<&Flight> = self.flights.values().collect();
        mem.sort_by(|a, b| b.last_heard.cmp(&a.last_heard));
        let mut out: Vec<Value> = mem
            .into_iter()
            .filter(|f| cutoff.is_none_or(|c| f.last_heard >= c))
            .map(|f| f.summary(now, self.cfg.station))
            .collect();
        for h in &self.history {
            let heard = h["last_heard"].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok());
            if cutoff.is_some_and(|c| heard.is_some_and(|t| t < c)) {
                continue;
            }
            if out.iter().any(|o| o["id"] == h["id"]) {
                continue;
            }
            let mut h = h.clone();
            h["active"] = json!(false);
            out.push(h);
        }
        let active = out.iter().filter(|f| f["active"] == true).count();
        json!({
            "station": self.cfg.station,
            "history": self.cfg.history_dir.is_some(),
            "active": active,
            "flights": out,
        })
    }

    /// A flight by id or serial (the newest flight of that serial).
    pub fn find(&self, key: &str) -> Option<Flight> {
        if let Some(f) = self.flights.get(key) {
            return Some(f.clone());
        }
        if let Some(f) = self.current.get(key).and_then(|id| self.flights.get(id)) {
            return Some(f.clone());
        }
        let id = self
            .history
            .iter()
            .find(|h| h["id"] == key || h["serial"] == key)
            .and_then(|h| h["id"].as_str().map(str::to_string))?;
        self.load_flight(&id)
    }

    fn flight_path(dir: &Path, id: &str) -> Option<PathBuf> {
        // `<serial>-<YYYYMMDDHHMM>`: the date picks the day directory.
        let stamp = id.rsplit('-').next()?;
        let date = NaiveDate::parse_from_str(stamp.get(..8)?, "%Y%m%d").ok()?;
        Some(dir.join(date.format("%Y-%m-%d").to_string()).join(format!("{id}.json.gz")))
    }

    fn load_flight(&self, id: &str) -> Option<Flight> {
        let path = Self::flight_path(self.cfg.history_dir.as_ref()?, id)?;
        read_flight(&path).ok()
    }

    fn load_history(&mut self) {
        let Some(dir) = self.cfg.history_dir.clone() else { return };
        let Ok(days) = std::fs::read_dir(&dir) else { return };
        let mut summaries = Vec::new();
        for day in days.flatten() {
            let Ok(files) = std::fs::read_dir(day.path()) else { continue };
            for f in files.flatten() {
                let p = f.path();
                if p.to_string_lossy().ends_with(".summary.json") {
                    if let Ok(v) = std::fs::read(&p).map_err(|_| ()).and_then(|b| serde_json::from_slice::<Value>(&b).map_err(|_| ())) {
                        summaries.push(v);
                    }
                }
            }
        }
        summaries.sort_by(|a, b| b["last_heard"].as_str().cmp(&a["last_heard"].as_str()));
        if !summaries.is_empty() {
            tracing::info!("sonde history: {} flight(s) in {}", summaries.len(), dir.display());
        }
        self.history = summaries;
    }

    pub fn history_dir(&self) -> Option<&Path> {
        self.cfg.history_dir.as_deref()
    }

    pub fn history_days(&self) -> u32 {
        self.cfg.history_days
    }

    pub fn summary_of(&self, f: &Flight, now: DateTime<Utc>) -> Value {
        f.summary(now, self.cfg.station)
    }
}

/// Write a flight (gzip JSON) and its summary into the history directory.
pub fn write_flight(dir: &Path, f: &Flight, summary: &Value) -> std::io::Result<()> {
    let path = Tracker::flight_path(dir, &f.id).ok_or_else(|| std::io::Error::other("bad flight id"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("gz.tmp");
    {
        let file = std::fs::File::create(&tmp)?;
        let mut gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        serde_json::to_writer(&mut gz, f)?;
        gz.finish()?.flush()?;
    }
    std::fs::rename(&tmp, &path)?;
    let spath = path.with_file_name(format!("{}.summary.json", f.id));
    let stmp = spath.with_extension("tmp");
    std::fs::write(&stmp, serde_json::to_vec(summary)?)?;
    std::fs::rename(&stmp, &spath)
}

pub fn read_flight(path: &Path) -> std::io::Result<Flight> {
    let mut s = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(path)?).read_to_string(&mut s)?;
    Ok(serde_json::from_str(&s)?)
}

/// Delete day directories older than `days` (only `YYYY-MM-DD` directories
/// holding flight files, nothing else in `dir`).
pub fn prune(dir: &Path, days: u32, now: DateTime<Utc>) -> usize {
    if days == 0 {
        return 0;
    }
    let cutoff = (now - Duration::days(days as i64)).date_naive();
    let mut removed = 0;
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(date) = NaiveDate::parse_from_str(&name, "%Y-%m-%d") else { continue };
        if date >= cutoff {
            continue;
        }
        let only_flights = std::fs::read_dir(e.path())
            .map(|fs| {
                fs.flatten().all(|f| {
                    let n = f.file_name().to_string_lossy().to_string();
                    n.ends_with(".json.gz") || n.ends_with(".summary.json") || n.ends_with(".tmp")
                })
            })
            .unwrap_or(false);
        if only_flights && std::fs::remove_dir_all(e.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::super::frame::tests::msg;
    use super::*;

    /// A whole flight: 60 s on the pad, climb at 5 m/s to 3 km, fall at
    /// 10 m/s, 60 s on the ground.
    fn fly(t: &mut Tracker, serial: &str, t0: DateTime<Utc>) -> Vec<FlightEvent> {
        let mut ev = Vec::new();
        let mut alt = 400.0;
        let mut lon = 8.0;
        let mut s = 0;
        let step = |alt: f64, lon: f64, climb: f64, s: i64, t: &mut Tracker| {
            let m = msg(serial, t0 + Duration::seconds(s), 47.0, lon, alt, climb);
            t.push(&SondeFrame::from_message(&m).unwrap()).1
        };
        for _ in 0..60 {
            ev.extend(step(alt, lon, 0.0, s, t));
            s += 1;
        }
        while alt < 3_000.0 {
            alt += 5.0;
            lon += 0.0001;
            ev.extend(step(alt, lon, 5.0, s, t));
            s += 1;
        }
        while alt > 400.0 {
            alt = (alt - 10.0).max(400.0);
            lon += 0.0001;
            ev.extend(step(alt, lon, -10.0, s, t));
            s += 1;
        }
        for _ in 0..60 {
            ev.extend(step(alt, lon, 0.0, s, t));
            s += 1;
        }
        ev
    }

    #[test]
    fn launch_burst_and_landing_are_detected() {
        let mut t = Tracker::new(TrackerConfig { station: Some([47.0, 8.0, 400.0]), ..Default::default() });
        let t0 = Utc::now() - Duration::minutes(30);
        let ev = fly(&mut t, "S1", t0);
        let kinds: Vec<_> = ev.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, ["first_heard", "launch", "burst", "landing"]);
        let burst = ev.iter().find(|e| e.kind == "burst").unwrap();
        assert!((burst.alt - 3000.0).abs() < 1.0);
        let launch = ev.iter().find(|e| e.kind == "launch").unwrap();
        assert!((launch.alt - 400.0).abs() < 31.0);
        let f = t.find("S1").unwrap();
        assert_eq!(f.phase, Phase::Landed);
        assert!(f.prediction.is_none(), "no prediction once landed");
        let list = t.list(Utc::now(), 0);
        assert_eq!(list["flights"].as_array().unwrap().len(), 1);
        assert!(list["flights"][0]["look"]["distance_km"].as_f64().is_some());
    }

    #[test]
    fn descending_flight_gets_a_prediction_and_signal_lost() {
        let mut t = Tracker::new(TrackerConfig::default());
        let t0 = Utc::now() - Duration::minutes(20);
        // Heard first at 8 km on the way down.
        for s in 0..120 {
            let m = msg("S2", t0 + Duration::seconds(s), 47.0, 8.0 + s as f64 * 1e-4, 8_000.0 - s as f64 * 15.0, -15.0);
            t.push(&SondeFrame::from_message(&m).unwrap());
        }
        let f = t.find("S2").unwrap();
        assert_eq!(f.phase, Phase::Descent);
        assert!(f.event("launch").is_none() && f.event("burst").is_none());
        let p = f.prediction.unwrap();
        assert!(p.landing_lon > 8.012);
        let lost = t.tick(Utc::now());
        assert_eq!(lost.len(), 1);
        assert_eq!(lost[0].1.kind, "signal_lost");
    }

    #[test]
    fn history_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("xng-sonde-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = TrackerConfig { history_dir: Some(dir.clone()), history_days: 30, ..Default::default() };
        let mut t = Tracker::new(cfg.clone());
        let t0 = Utc::now() - Duration::hours(8);
        fly(&mut t, "S3", t0);
        let now = Utc::now();
        for f in t.take_dirty() {
            write_flight(&dir, &f, &t.summary_of(&f, now)).unwrap();
        }
        t.evict(now);
        assert!(t.flights.is_empty());
        assert_eq!(t.list(now, 0)["flights"].as_array().unwrap().len(), 1);
        let t2 = Tracker::new(cfg);
        let list = t2.list(now, 0);
        assert_eq!(list["flights"][0]["serial"], "S3");
        let f = t2.find("S3").unwrap();
        assert!(f.points.len() > 500);
        assert!(f.event("burst").is_some());
        // Nothing is old enough to prune; an old day directory is.
        assert_eq!(prune(&dir, 30, now), 0);
        std::fs::create_dir_all(dir.join("2001-01-01")).unwrap();
        std::fs::write(dir.join("2001-01-01/x.json.gz"), b"").unwrap();
        std::fs::create_dir_all(dir.join("2001-01-02")).unwrap();
        std::fs::write(dir.join("2001-01-02/notes.txt"), b"keep").unwrap();
        assert_eq!(prune(&dir, 30, now), 1);
        assert!(dir.join("2001-01-02/notes.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thinning_keeps_ends_and_top() {
        let t0 = Utc::now();
        let pts: Vec<_> = (0..1000)
            .map(|i| TrackPoint { t: t0 + Duration::seconds(i), alt: if i == 333 { 9e4 } else { i as f64 }, ..Default::default() })
            .collect();
        let th = thin(&pts, 100);
        assert!(th.len() <= 102);
        assert_eq!(th.last().unwrap().t, pts[999].t);
        assert!(th.iter().any(|p| p.alt == 9e4));
    }
}
