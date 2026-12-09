//! GPS orbits for sondes that send raw GPS measurements (Vaisala RS92),
//! which need them to compute a position.
//!
//! `gps-orbits` in `[outputs.sonde]`:
//! - `"auto"` (default): today's broadcast ephemerides from the BKG GNSS
//!   data center (RINEX 3, refreshed every hour), else the US Coast Guard
//!   SEM almanac (positions a few hundred meters off).
//! - `"off"`: no downloads (RS92 frames are reported without a position).
//! - a file path or an `http(s)` URL of a RINEX navigation file (`.gz` is
//!   unpacked) or a SEM almanac, read again every hour.
//!
//! `XNG_GPS_NAV=<file>` in the environment wins over all of these.
//! Orbits not refreshed for 2 days (an almanac: 21) are dropped.

use std::io::Read;
use std::time::Duration;

use chrono::{Datelike, Duration as ChronoDuration, Utc};
use xng_mode_sonde::rs92::{self, gps::NavData};

const REFRESH: Duration = Duration::from_secs(3600);
const RETRY: Duration = Duration::from_secs(600);
const SEM_URL: &str = "https://www.navcen.uscg.gov/sites/default/files/gps/almanac/current_sem.al3";

/// RINEX 3 daily broadcast files for a day, newest kind first.
fn bkg_urls(day: chrono::NaiveDate) -> Vec<String> {
    let (y, d) = (day.year(), day.ordinal());
    ["S", "R"]
        .iter()
        .map(|k| format!("https://igs.bkg.bund.de/root_ftp/IGS/BRDC/{y}/{d:03}/BRDC00WRD_{k}_{y}{d:03}0000_01D_MN.rnx.gz"))
        .collect()
}

/// Text of a file or URL, gunzipped when it is gzip.
fn fetch(agent: &ureq::Agent, src: &str) -> Result<String, String> {
    let mut bytes = Vec::new();
    if src.starts_with("http://") || src.starts_with("https://") {
        let r = agent
            .get(src)
            .set("User-Agent", &format!("xng-{}", env!("CARGO_PKG_VERSION")))
            .call()
            .map_err(|e| e.to_string())?;
        r.into_reader()
            .take(20 << 20)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
    } else {
        bytes = std::fs::read(src).map_err(|e| e.to_string())?;
    }
    if bytes.starts_with(&[0x1F, 0x8B]) {
        let mut s = String::new();
        flate2::read::GzDecoder::new(&bytes[..])
            .read_to_string(&mut s)
            .map_err(|e| e.to_string())?;
        return Ok(s);
    }
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

/// Orbits from RINEX or SEM text.
pub fn parse(text: &str) -> Option<NavData> {
    NavData::from_rinex(text).or_else(|| NavData::from_sem(text))
}

/// One attempt: the orbits and where they came from.
fn load(agent: &ureq::Agent, setting: &str) -> Result<(NavData, String), String> {
    let sources: Vec<String> = if setting == "auto" {
        let today = Utc::now().date_naive();
        let mut v = bkg_urls(today);
        v.extend(bkg_urls(today - ChronoDuration::days(1)));
        v.push(SEM_URL.to_string());
        v
    } else {
        vec![setting.to_string()]
    };
    let mut last = String::from("no source");
    for src in sources {
        match fetch(agent, &src).and_then(|t| {
            parse(&t).ok_or_else(|| "not RINEX navigation data or a SEM almanac".into())
        }) {
            Ok(nav) => return Ok((nav, src)),
            Err(e) => last = format!("{src}: {e}"),
        }
    }
    Err(last)
}

/// Orbits older than this with every refresh failing are dropped, so stale
/// data is never used as current (ephemerides are good for hours, an
/// almanac for a few weeks).
fn max_age(almanac: bool) -> Duration {
    Duration::from_secs(if almanac { 21 } else { 2 } * 86_400)
}

/// Wait until the message bus closes (the decoding sessions ended).
pub(crate) async fn bus_closed<T: Clone>(rx: &mut tokio::sync::broadcast::Receiver<T>) {
    use tokio::sync::broadcast::error::RecvError;
    loop {
        if let Err(RecvError::Closed) = rx.recv().await {
            return;
        }
    }
}

/// Keep the RS92 decoders' orbits fresh until `rx`'s bus closes.
pub async fn run<T: Clone>(setting: String, mut rx: tokio::sync::broadcast::Receiver<T>) {
    if setting == "off" || std::env::var_os("XNG_GPS_NAV").is_some() {
        return;
    }
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .build();
    // When the orbits in use were loaded, and whether they are an almanac.
    let mut loaded: Option<(std::time::Instant, bool)> = None;
    loop {
        let (a, s) = (agent.clone(), setting.clone());
        let res = tokio::select! {
            r = tokio::task::spawn_blocking(move || load(&a, &s)) => r,
            _ = bus_closed(&mut rx) => return,
        };
        let wait = match res {
            Ok(Ok((nav, src))) => {
                tracing::info!(
                    "sonde GPS orbits: {} {} from {src}",
                    nav.orbits.len(),
                    if nav.almanac {
                        "almanac entries"
                    } else {
                        "ephemerides"
                    }
                );
                let almanac = nav.almanac;
                rs92::set_nav_data(Some(nav));
                loaded = Some((std::time::Instant::now(), almanac));
                if almanac && setting == "auto" {
                    RETRY
                } else {
                    REFRESH
                }
            }
            Ok(Err(e)) => {
                tracing::warn!("sonde GPS orbits: {e}");
                RETRY
            }
            Err(e) => {
                tracing::warn!("sonde GPS orbits: {e}");
                RETRY
            }
        };
        if let Some((at, almanac)) = loaded {
            if at.elapsed() > max_age(almanac) {
                tracing::warn!(
                    "sonde GPS orbits expired; RS92 positions stop until a refresh works"
                );
                rs92::set_nav_data(None);
                loaded = None;
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = bus_closed(&mut rx) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bkg_daily_file_names() {
        let d = chrono::NaiveDate::from_ymd_opt(2026, 2, 3).unwrap();
        assert_eq!(
            bkg_urls(d)[1],
            "https://igs.bkg.bund.de/root_ftp/IGS/BRDC/2026/034/BRDC00WRD_R_20260340000_01D_MN.rnx.gz"
        );
    }

    #[test]
    fn reads_files_and_gzip() {
        let dir = std::env::temp_dir().join(format!("xng-gps-nav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sem = include_str!("../../../crates/xng-mode-sonde/tests/data/sem_week0843_rs92.txt");
        let p = dir.join("a.al3");
        std::fs::write(&p, sem).unwrap();
        let agent = ureq::agent();
        let (nav, _) = load(&agent, p.to_str().unwrap()).unwrap();
        assert!(nav.almanac);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gz, sem.as_bytes()).unwrap();
        let pz = dir.join("a.al3.gz");
        std::fs::write(&pz, gz.finish().unwrap()).unwrap();
        assert_eq!(
            load(&agent, pz.to_str().unwrap()).unwrap().0.orbits.len(),
            10
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
