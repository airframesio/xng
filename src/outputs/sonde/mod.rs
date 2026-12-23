//! Radiosonde station features: flight tracking with history on disk,
//! launch/burst/landing events, landing predictions, Skew-T soundings and
//! exports (served by the dashboard under `/api/sondes`), and uploads to
//! SondeHub and APRS-IS.
//!
//! ```toml
//! [outputs.sonde]
//! callsign = "KE7ABC"            # shared by SondeHub and APRS unless they set their own
//! position = [47.6, -122.3, 120] # lat, lon, alt m (default: the session's receiver-pos)
//! antenna = "1/4 wave ground plane"
//! history-days = 365             # 0 keeps flights forever
//! gps-orbits = "auto"            # RS92 positions: "auto", "off", or a RINEX/SEM file or URL
//!
//! [outputs.sonde.sondehub]       # off unless present
//! contact-email = "me@example.com"
//!
//! [outputs.sonde.aprs]           # off unless present
//! callsign = "KE7ABC-11"
//!
//! [outputs.sonde.udp]            # Horus UDP for Chasemapper ([`udp`])
//! [outputs.sonde.rotator]        # rotctld ([`rotator`])
//! # [outputs.sonde.email]        # alerts; needs server, from and to ([`email`])
//! ```

pub mod aprs;
pub mod email;
pub mod export;
pub mod frame;
pub mod gps_nav;
pub mod predict;
pub mod rotator;
pub mod sondehub;
pub mod tracker;
pub mod udp;
pub mod web;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use chrono::Utc;
use serde::Deserialize;
use tokio::sync::broadcast;
use xng_types::Message;

use frame::SondeFrame;
use tracker::{Tracker, TrackerConfig};

/// `[outputs.sonde]`.
#[derive(Deserialize, Debug, Default, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SondeOutputs {
    /// Station callsign for SondeHub and APRS.
    pub callsign: Option<String>,
    /// Station position `[lat, lon]` or `[lat, lon, alt_m]`.
    pub position: Option<Vec<f64>>,
    pub antenna: Option<String>,
    pub radio: Option<String>,
    /// Keep flights on disk (default on).
    pub history: Option<bool>,
    /// Where (default `<state dir>/sondes`).
    pub history_dir: Option<PathBuf>,
    /// Days of flights to keep (default 365, 0 = forever).
    pub history_days: Option<u32>,
    /// Ground altitude for landing predictions (default the station's).
    pub ground_alt_m: Option<f64>,
    /// GPS orbits for RS92 positions ([`gps_nav`]; default `"auto"`).
    pub gps_orbits: Option<String>,
    pub sondehub: Option<SondeHubToml>,
    pub aprs: Option<AprsToml>,
    /// Horus UDP payload summaries (Chasemapper, OziMux).
    pub udp: Option<udp::UdpToml>,
    /// Antenna rotator through rotctld.
    pub rotator: Option<rotator::RotatorToml>,
    /// Email alerts.
    pub email: Option<email::EmailToml>,
}

/// `[outputs.sonde.sondehub]`: SondeHub uploads (off unless present).
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SondeHubToml {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Uploader callsign (default `[outputs.sonde] callsign`).
    pub callsign: Option<String>,
    /// Lets SondeHub admins reach you about a fault.
    pub contact_email: Option<String>,
    /// Show the station on the SondeHub map (default on).
    #[serde(default = "yes")]
    pub share_position: bool,
    /// Seconds between telemetry uploads (default 15).
    pub upload_interval_s: Option<u64>,
    /// Seconds between station position uploads (default 6 h).
    pub station_interval_s: Option<u64>,
    /// Fetch SondeHub landing predictions for sondes in the air (default on).
    #[serde(default = "yes")]
    pub predictions: bool,
    /// Mark uploads as tests (SondeHub doesn't store them).
    #[serde(default)]
    pub dev: bool,
    /// API base URL (default `https://api.v2.sondehub.org`).
    pub url: Option<String>,
}

/// `[outputs.sonde.aprs]`: APRS-IS uploads (off unless present).
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AprsToml {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Login and source callsign, usually with an SSID (default
    /// `[outputs.sonde] callsign`).
    pub callsign: Option<String>,
    /// APRS-IS passcode (default computed from the callsign).
    pub passcode: Option<u16>,
    /// `host:port` (default `rotate.aprs2.net:14580`).
    pub server: Option<String>,
    /// Seconds between objects for one sonde (default 30, at least 10).
    pub object_interval_s: Option<u64>,
    /// Beacon the station position (default on when a position is known).
    #[serde(default = "yes")]
    pub beacon: bool,
    /// Seconds between station beacons (default 30 min).
    pub beacon_interval_s: Option<u64>,
    /// Appended to each object.
    #[serde(default)]
    pub comment: String,
}

fn yes() -> bool {
    true
}

/// Resolved SondeHub settings.
#[derive(Debug, Clone)]
pub struct SondeHubSettings {
    pub callsign: String,
    pub position: Option<[f64; 3]>,
    pub share_position: bool,
    pub antenna: Option<String>,
    pub radio: Option<String>,
    pub contact_email: Option<String>,
    pub upload_interval: Duration,
    pub station_interval: Duration,
    pub predictions: bool,
    pub dev: bool,
    pub url: String,
}

/// Resolved APRS settings.
#[derive(Debug, Clone)]
pub struct AprsSettings {
    pub callsign: String,
    pub passcode: u16,
    pub server: String,
    pub object_interval: Duration,
    pub beacon: bool,
    pub beacon_interval: Duration,
    pub position: Option<[f64; 3]>,
    pub comment: String,
}

impl SondeOutputs {
    /// Anything that needs the sonde tracker running even without a sonde
    /// session (e.g. a station whose sonde sessions are added later).
    pub fn configured(&self) -> bool {
        self.sondehub.as_ref().is_some_and(|s| s.enabled)
            || self.aprs.as_ref().is_some_and(|a| a.enabled)
            || self.udp.as_ref().is_some_and(|u| u.enabled)
            || self.rotator.as_ref().is_some_and(|r| r.enabled)
            || self.email.as_ref().is_some_and(|e| e.enabled)
    }

    /// The station position, else the receiver position.
    pub fn station_position(&self, receiver: Option<(f64, f64)>) -> Option<[f64; 3]> {
        match self.position.as_deref() {
            Some([lat, lon]) => Some([*lat, *lon, 0.0]),
            Some([lat, lon, alt, ..]) => Some([*lat, *lon, *alt]),
            _ => receiver.map(|(lat, lon)| [lat, lon, 0.0]),
        }
    }

    /// Check the settings (run when the config is loaded).
    pub fn validate(&self) -> Result<(), String> {
        if let Some(p) = &self.position {
            if !(2..=3).contains(&p.len()) || !(-90.0..=90.0).contains(&p[0]) || !(-180.0..=180.0).contains(&p[1]) {
                return Err("position must be [lat, lon] or [lat, lon, alt]".into());
            }
        }
        self.sondehub_settings(None)?;
        self.aprs_settings(None)?;
        // The station may come from the receiver position later; check the rest.
        let any_station = Some([0.0, 0.0, 0.0]);
        if let Some(r) = &self.rotator {
            r.settings(self.station_position(None).or(any_station))?;
        }
        if let Some(e) = &self.email {
            e.settings(self.station_position(None).or(any_station))?;
        }
        Ok(())
    }

    pub fn sondehub_settings(&self, receiver: Option<(f64, f64)>) -> Result<Option<SondeHubSettings>, String> {
        let Some(s) = self.sondehub.as_ref().filter(|s| s.enabled) else { return Ok(None) };
        let callsign = s.callsign.clone().or_else(|| self.callsign.clone()).unwrap_or_default().trim().to_string();
        if callsign.is_empty() || callsign.eq_ignore_ascii_case("N0CALL") || callsign.len() > 64 {
            return Err("[outputs.sonde.sondehub] needs a callsign (or [outputs.sonde] callsign)".into());
        }
        Ok(Some(SondeHubSettings {
            callsign,
            position: self.station_position(receiver),
            share_position: s.share_position,
            antenna: self.antenna.clone(),
            radio: self.radio.clone(),
            contact_email: s.contact_email.clone().filter(|e| !e.trim().is_empty()),
            upload_interval: Duration::from_secs(s.upload_interval_s.unwrap_or(15).clamp(5, 300)),
            station_interval: Duration::from_secs(s.station_interval_s.unwrap_or(6 * 3600).clamp(600, 86_400)),
            predictions: s.predictions,
            dev: s.dev,
            url: s.url.clone().unwrap_or_else(|| sondehub::DEFAULT_URL.into()),
        }))
    }

    pub fn aprs_settings(&self, receiver: Option<(f64, f64)>) -> Result<Option<AprsSettings>, String> {
        let Some(a) = self.aprs.as_ref().filter(|a| a.enabled) else { return Ok(None) };
        let callsign = a.callsign.clone().or_else(|| self.callsign.clone()).unwrap_or_default().trim().to_ascii_uppercase();
        if !aprs::usable_callsign(&callsign) {
            return Err(format!("[outputs.sonde.aprs] needs an amateur radio callsign (got \"{callsign}\")"));
        }
        Ok(Some(AprsSettings {
            passcode: a.passcode.unwrap_or_else(|| aprs::passcode(&callsign)),
            callsign,
            server: a.server.clone().unwrap_or_else(|| aprs::DEFAULT_SERVER.into()),
            object_interval: Duration::from_secs(a.object_interval_s.unwrap_or(30).max(10)),
            beacon: a.beacon,
            beacon_interval: Duration::from_secs(a.beacon_interval_s.unwrap_or(1800).max(600)),
            position: self.station_position(receiver),
            comment: a.comment.clone(),
        }))
    }

    fn tracker_config(&self, receiver: Option<(f64, f64)>) -> TrackerConfig {
        TrackerConfig {
            history_dir: self.history.unwrap_or(true).then(|| {
                self.history_dir.clone().unwrap_or_else(|| crate::outputs::station_uuid::state_dir().join("sondes"))
            }),
            history_days: self.history_days.unwrap_or(365),
            station: self.station_position(receiver),
            ground_alt: self.ground_alt_m,
        }
    }
}

static TRACKER: OnceLock<Mutex<Tracker>> = OnceLock::new();

/// The process's sonde tracker (memory-only until [`spawn`] configures it).
pub fn tracker_lock() -> MutexGuard<'static, Tracker> {
    TRACKER
        .get_or_init(|| Mutex::new(Tracker::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// A flight event, with what the alerting outputs need to describe it.
#[derive(Debug, Clone)]
pub struct Alert {
    pub serial: String,
    pub model: String,
    pub freq_mhz: f64,
    pub encrypted: bool,
    pub event: tracker::FlightEvent,
}

static ALERTS: OnceLock<broadcast::Sender<Alert>> = OnceLock::new();

/// Flight events as they happen (launch, burst, landing, ...).
pub fn alerts() -> &'static broadcast::Sender<Alert> {
    ALERTS.get_or_init(|| broadcast::channel(256).0)
}

fn raise(t: &Tracker, serial: &str, event: tracker::FlightEvent) {
    if let Some(fl) = t.current_flight(serial) {
        let _ = alerts().send(Alert {
            serial: fl.serial.clone(),
            model: fl.model.clone(),
            freq_mhz: fl.freq_mhz,
            encrypted: fl.encrypted,
            event,
        });
    }
}

/// Feed the tracker from the bus, saving flights to disk.
async fn run_tracker(mut rx: broadcast::Receiver<Arc<Message>>) {
    let mut save = tokio::time::interval(Duration::from_secs(30));
    save.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut pruned_on = None;
    let mut closed = false;
    loop {
        tokio::select! {
            m = rx.recv(), if !closed => match m {
                Ok(m) => {
                    if let Some(f) = SondeFrame::from_message(&m) {
                        let mut t = tracker_lock();
                        let (_, events) = t.push(&f);
                        for e in events {
                            raise(&t, &f.serial, e);
                        }
                    }
                    continue;
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("sonde tracker: lagged, {n} message(s) skipped");
                    continue;
                }
                // Save once more, then end.
                Err(broadcast::error::RecvError::Closed) => closed = true,
            },
            _ = save.tick() => {}
        }
        let now = Utc::now();
        let (dir, days, flights) = {
            let mut t = tracker_lock();
            for (serial, e) in t.tick(now) {
                tracing::info!("sonde {serial}: {} at {:.0} m", e.kind, e.alt);
                raise(&t, &serial, e);
            }
            let flights: Vec<_> = t.take_dirty().into_iter().map(|f| {
                let s = t.summary_of(&f, now);
                (f, s)
            }).collect();
            (t.history_dir().map(|p| p.to_path_buf()), t.history_days(), flights)
        };
        if let Some(dir) = dir {
            let today = now.date_naive();
            let prune = pruned_on != Some(today);
            pruned_on = Some(today);
            let res = tokio::task::spawn_blocking(move || {
                for (f, s) in &flights {
                    if let Err(e) = tracker::write_flight(&dir, f, s) {
                        tracing::warn!("sonde history: saving {}: {e}", f.id);
                    }
                }
                if prune {
                    let n = tracker::prune(&dir, days, now);
                    if n > 0 {
                        tracing::info!("sonde history: removed {n} day(s) older than {days} days");
                    }
                }
            })
            .await;
            if let Err(e) = res {
                tracing::warn!("sonde history: {e}");
            }
        }
        tracker_lock().evict(now);
        if closed {
            break;
        }
    }
}

/// Start the sonde tracker and uploaders. `sonde_session` says whether any
/// session decodes sondes; `receiver` is the first session's receiver-pos.
pub fn spawn(
    bus: &crate::bus::MessageBus,
    cfg: &SondeOutputs,
    sonde_session: bool,
    receiver: Option<(f64, f64)>,
    tasks: &mut Vec<tokio::task::JoinHandle<Result<(), std::io::Error>>>,
) {
    if !sonde_session && !cfg.configured() {
        return;
    }
    let tcfg = cfg.tracker_config(receiver);
    if let Some(d) = &tcfg.history_dir {
        tracing::info!("sonde history in {}", d.display());
    }
    // A second spawn (another front end in the same process) keeps the first tracker.
    let _ = TRACKER.set(Mutex::new(Tracker::new(tcfg)));
    let rx = bus.subscribe();
    tasks.push(tokio::spawn(async move {
        run_tracker(rx).await;
        Ok(())
    }));
    if sonde_session {
        let setting = cfg.gps_orbits.clone().unwrap_or_else(|| "auto".into());
        let rx = bus.subscribe();
        tasks.push(tokio::spawn(async move {
            gps_nav::run(setting, rx).await;
            Ok(())
        }));
    }
    match cfg.sondehub_settings(receiver) {
        Ok(Some(s)) => {
            let rx = bus.subscribe();
            tasks.push(tokio::spawn(async move {
                sondehub::run(rx, s).await;
                Ok(())
            }));
        }
        Ok(None) => {}
        Err(e) => tracing::error!("sondehub: {e}"),
    }
    match cfg.aprs_settings(receiver) {
        Ok(Some(s)) => {
            let rx = bus.subscribe();
            tasks.push(tokio::spawn(async move {
                aprs::run(rx, s).await;
                Ok(())
            }));
        }
        Ok(None) => {}
        Err(e) => tracing::error!("aprs: {e}"),
    }
    if let Some(u) = cfg.udp.as_ref().filter(|u| u.enabled) {
        let rx = bus.subscribe();
        let targets = u.targets();
        let station = u.station.clone().or_else(|| cfg.callsign.clone()).unwrap_or_else(|| "xng".into());
        tasks.push(tokio::spawn(async move {
            udp::run(rx, targets, station).await;
            Ok(())
        }));
    }
    let station = cfg.station_position(receiver);
    if let Some(r) = &cfg.rotator {
        match r.settings(station) {
            Ok(Some(s)) => {
                let rx = bus.subscribe();
                tasks.push(tokio::spawn(async move {
                    rotator::run(rx, s).await;
                    Ok(())
                }));
            }
            Ok(None) => {}
            Err(e) => tracing::error!("rotator: {e}"),
        }
    }
    if let Some(e) = &cfg.email {
        match e.settings(station) {
            Ok(Some(s)) => {
                let alerts = alerts().subscribe();
                let rx = bus.subscribe();
                tasks.push(tokio::spawn(async move {
                    email::run(s, alerts, rx).await;
                    Ok(())
                }));
            }
            Ok(None) => {}
            Err(e) => tracing::error!("sonde email: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_parses_and_validates() {
        let c: SondeOutputs = toml::from_str(
            r#"
            callsign = "KE7ABC"
            position = [47.6, -122.3, 120]
            [sondehub]
            contact-email = "me@example.com"
            [aprs]
            callsign = "ke7abc-11"
            "#,
        )
        .unwrap();
        c.validate().unwrap();
        let s = c.sondehub_settings(None).unwrap().unwrap();
        assert_eq!(s.callsign, "KE7ABC");
        assert_eq!(s.position, Some([47.6, -122.3, 120.0]));
        let a = c.aprs_settings(None).unwrap().unwrap();
        assert_eq!(a.callsign, "KE7ABC-11");
        assert_eq!(a.passcode, aprs::passcode("KE7ABC"));
        assert!(c.configured());

        let bad: SondeOutputs = toml::from_str("[aprs]\n").unwrap();
        assert!(bad.validate().is_err(), "APRS without a callsign");
        let none = SondeOutputs::default();
        assert!(!none.configured());
        assert_eq!(none.station_position(Some((1.0, 2.0))), Some([1.0, 2.0, 0.0]));
    }

    /// Synthetic flights for looking at the sonde page:
    /// `XNG_SONDE_DEMO=127.0.0.1:8099 cargo test --lib sonde_demo -- --ignored --nocapture`
    /// serves the dashboard there for `XNG_SONDE_DEMO_SECS` (default 600) seconds.
    #[test]
    #[ignore]
    fn sonde_demo() {
        use chrono::Duration as D;
        let Ok(addr) = std::env::var("XNG_SONDE_DEMO") else { return };
        let secs: u64 = std::env::var("XNG_SONDE_DEMO_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(600);
        let station = [47.45, -122.30, 120.0];
        let dir = std::env::temp_dir().join("xng-sonde-demo");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = TRACKER.set(Mutex::new(Tracker::new(TrackerConfig { station: Some(station), history_dir: Some(dir), history_days: 365, ..Default::default() })));
        // Standard atmosphere temperature, a dry layer aloft, and a jet stream.
        let temp = |a: f64| if a < 11_000.0 { 12.0 - 0.0065 * a } else if a < 20_000.0 { -59.5 } else { -59.5 + (a - 20_000.0) * 0.001 };
        let rh = |a: f64| if a < 2_500.0 { 85.0 - a * 0.008 } else if a < 4_000.0 { 30.0 } else if a < 7_000.0 { 75.0 } else { (60.0 - (a - 7_000.0) * 0.004).max(2.0) };
        let wind = |a: f64| {
            let jet = 32.0 * (-((a - 10_500.0) / 3_500.0).powi(2)).exp();
            (6.0 + jet, 2.0 - jet * 0.25)
        };
        let frame = |serial: &str, freq: f64, t: chrono::DateTime<Utc>, lat: f64, lon: f64, a: f64, vv: f64, u: f64, v: f64| {
            let tc = temp(a);
            let h = rh(a);
            SondeFrame {
                serial: serial.into(),
                kind: "rs41".into(),
                subtype: Some("RS41-SGP".into()),
                frame: Some(t.timestamp() as u64 % 100_000),
                time: t,
                rs41_clock: None,
                received: t,
                lat,
                lon,
                alt: a,
                vel_h: Some(u.hypot(v)),
                vel_v: Some(vv),
                heading: Some((u.atan2(v).to_degrees() + 360.0) % 360.0),
                sats: Some(10),
                batt: Some(2.9),
                temp: Some(tc),
                humidity: Some(h),
                pressure: Some(predict::pressure_hpa(a)),
                dewpoint: Some(frame::dewpoint_c(tc, h)),
                freq_mhz: freq,
                snr: Some(14.0 + (a / 3000.0).sin() * 4.0),
                rssi: None,
                encrypted: false,
                local_id: false,
                xdata: None,
            }
        };
        let earth = 6_371_000.0f64;
        // One step of a flight; returns the new position.
        let step = |lat: f64, lon: f64, a: f64| {
            let (u, v) = wind(a);
            (lat + (v / earth).to_degrees(), lon + (u / (earth * lat.to_radians().cos())).to_degrees(), u, v)
        };
        let fly = |serial: &str, freq: f64, start: chrono::DateTime<Utc>, until: chrono::DateTime<Utc>, burst: f64| {
            let (mut lat, mut lon, mut a) = (station[0] + 0.02, station[1] - 0.05, 30.0);
            let mut t = start;
            let mut up = true;
            let mut pad = 90;
            while t < until {
                let (la, lo, u, v) = step(lat, lon, a);
                let vv = if pad > 0 { pad -= 1; 0.0 } else if up { 5.2 } else { -(5.5 / predict::density_ratio(a).sqrt()) };
                if pad == 0 {
                    (lat, lon) = (la, lo);
                }
                a += vv;
                if a >= burst {
                    up = false;
                }
                if !up && a <= 40.0 {
                    a = 40.0;
                    for _ in 0..60 {
                        tracker_lock().push(&frame(serial, freq, t, lat, lon, a, 0.0, 0.0, 0.0));
                        t += D::seconds(1);
                    }
                    break;
                }
                tracker_lock().push(&frame(serial, freq, t, lat, lon, a, vv, u, v));
                t += D::seconds(1);
            }
            (lat, lon, a, up, t)
        };
        let now = Utc::now();
        // Yesterday's two flights, whole.
        fly("V2150771", 403.0, now - D::hours(34), now, 31_500.0);
        fly("V2150912", 403.0, now - D::hours(22), now, 29_000.0);
        // This morning's: on the way down, and a new one climbing (both live).
        fly("W1130407", 404.2, now - D::seconds(6_900), now, 30_800.0);
        fly("W1130522", 403.0, now - D::seconds(2_400), now, 32_000.0);
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let bus = crate::bus::MessageBus::new();
            let rx = bus.subscribe();
            let sessions = vec![serde_json::json!({"mode": "sonde", "sdr": "rtlsdr", "channels": [403.0, 404.2], "receiver_pos": [station[0], station[1]]})];
            tokio::spawn(crate::outputs::http::run(rx, addr.clone(), "KE7ABC".into(), sessions, Default::default(), None));
            println!("sonde demo on http://{addr}/sondes");
            tokio::time::sleep(Duration::from_secs(secs)).await;
            drop(bus);
        });
    }
}
